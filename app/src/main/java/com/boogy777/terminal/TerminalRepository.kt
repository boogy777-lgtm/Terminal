package com.boogy777.terminal

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import uniffi.terminal_ffi.RemoteSnapshotV1
import uniffi.terminal_ffi.LoadClassV1
import uniffi.terminal_ffi.ReviewedSeriesV1
import uniffi.terminal_ffi.SnapshotV1Exception
import java.io.IOException
import java.time.LocalDate
import kotlin.time.TimeSource

private enum class SourceGroup(val source: String, val frames: List<String>) {
    DAILY("d1", listOf("d1")),
    MONTHLY("mo1", listOf("mo1")),
    WEEKLY("w1", listOf("w1")),
    HOURLY("h1", listOf("h1", "h4", "h12")),
    MINUTE("m1", listOf("m5", "m15", "m30")),
}

private val studyGroups = SourceGroup.entries.filterNot { it == SourceGroup.DAILY }
private const val maxRequests = 3

internal enum class OwnerStatus { CONNECTING, CONNECTED, RESYNCED, OFFLINE, INCOMPATIBLE, DENIED, INVALID }
internal data class OwnerView(
    val status: OwnerStatus, val publication: OwnerPublication? = null, val staleSeconds: Long = 0,
) {
    val snapshot get() = publication?.snapshot
}

// Like viewModelScope, the supplied scope and callers are confined to Main.
internal class TerminalRepository(
    private val scope: CoroutineScope,
    demo: Boolean,
    selected: Instrument,
    private val completedDay: () -> LocalDate = { lastCompletedMoscowDay() },
    initialWatchlist: List<Instrument> = instruments,
    private val recovery: DailyRecovery? = null,
    private val admission: LoadAdmission? = null,
    private val fetch: suspend (Instrument, Boolean, String, LocalDate) -> List<ReviewedSeriesV1>,
) {
    // On-demand studies may be opened after midnight. Only a new snapshot advances the cutoff.
    private val state = MutableStateFlow(run {
        val watchlist = initialWatchlist.distinctBy { it.key }
        Market(
            demo, watchlist.firstOrNull { it.key == selected.key } ?: watchlist.firstOrNull() ?: selected,
            watchlist.associate { it.key to Quote() }, completedDay(), watchlist = watchlist,
        )
    })
    val market: StateFlow<Market> = state.asStateFlow()
    private val requests = Semaphore(maxRequests)
    // Reserve upstream capacity for selected data and explicitly requested studies.
    private val backgroundSlots = Semaphore(1)
    // Studies can share the pool, but cannot occupy the last daily slot.
    private val studySlots = Semaphore(maxRequests - 1)
    private val waitingDaily = state.value.watchlist.toMutableList()
    // A worker stays unassigned until it has a permit, so the latest selection gets priority.
    private val dailyJobs = mutableMapOf<Job, String?>()
    private val studyJobs = mutableMapOf<SourceGroup, Job>()
    private var saveJob: Job? = null

    init { startDaily() }

    // Independent read-only namespace. Only the remote owner supplies its values.
    // A cold collection starts with a full read after each lifecycle restart.
    fun observeOwner(port: Int, token: String): Flow<OwnerView> {
        val client = OwnerClient(port, token)
        return flow {
            var previous: RemoteSnapshotV1? = null
            var needsResync = false
            var lastGoodAt = TimeSource.Monotonic.markNow()
            suspend fun retry(status: OwnerStatus, delayMillis: Long) {
                needsResync = true
                val stale = previous
                // Pending alerts belong to the live publication, not to the retained snapshot.
                emit(OwnerView(
                    status, stale?.let { OwnerPublication(it, alerts = null) },
                    if (stale == null) 0 else lastGoodAt.elapsedNow().inWholeSeconds,
                ))
                delay(delayMillis)
            }
            emit(OwnerView(OwnerStatus.CONNECTING))
            while (true) {
                val publication = try {
                    client.fetch()
                } catch (_: AccessDenied) {
                    emit(OwnerView(OwnerStatus.DENIED))
                    return@flow
                } catch (_: InvalidPublication) {
                    emit(OwnerView(OwnerStatus.INVALID))
                    return@flow
                } catch (_: SnapshotV1Exception.UnsupportedVersion) {
                    retry(OwnerStatus.INCOMPATIBLE, 1_000)
                    continue
                } catch (_: SnapshotV1Exception) {
                    emit(OwnerView(OwnerStatus.INVALID))
                    return@flow
                } catch (_: IOException) {
                    retry(OwnerStatus.OFFLINE, 2_000)
                    continue
                }
                val next = publication.snapshot
                val old = previous
                val sameGeneration = old != null && old.binding == next.binding &&
                    old.configRevision == next.configRevision
                if (sameGeneration && old.seq == next.seq && old != next) {
                    emit(OwnerView(OwnerStatus.INVALID))
                    return@flow
                }
                val resync = needsResync || old != null && (!sameGeneration ||
                    next.seq != old.seq && (next.seq < old.seq || next.seq - old.seq != 1uL))
                previous = next
                lastGoodAt = TimeSource.Monotonic.markNow()
                needsResync = false
                emit(OwnerView(if (resync) OwnerStatus.RESYNCED else OwnerStatus.CONNECTED, publication))
                delay(1_000)
            }
        }.flowOn(Dispatchers.IO).conflate()
    }

    fun reload(demo: Boolean = state.value.demo) {
        val old = state.value
        val demand = studyGroups.filter { group -> group.frames.any { it in old.studies } }
        val jobs = dailyJobs.keys.toList() + detachStudies()
        dailyJobs.clear()
        waitingDaily.clear()
        waitingDaily.addAll(old.watchlist)
        val sameSource = demo == old.demo
        state.value = old.copy(
            demo = demo,
            through = completedDay(),
            quotes = old.quotes.mapValues { (_, quote) ->
                if (sameSource) {
                    // Once the source has supplied these points, the restore origin is only a diagnostic.
                    val origin = quote.restored.takeIf { quote.previous }
                    quote.copy(pending = true, brief = null, error = null, restored = origin)
                } else Quote()
            },
            studies = old.studies.mapValues { (_, quote) -> Quote(quote.points.takeIf { sameSource }.orEmpty()) },
        )
        jobs.forEach { it.cancel() }
        startDaily()
        startStudies(demand)
    }

    fun select(item: Instrument) {
        val old = state.value
        if (item.key == old.selected.key) return
        val member = old.watchlist.firstOrNull { it.key == item.key } ?: return
        val jobs = detachStudies()
        state.value = old.copy(selected = member, studies = emptyMap())
        saveSelection()
        jobs.forEach { it.cancel() }
        restartWaitingDaily()
    }

    fun replaceWatchlist(items: List<Instrument>) {
        val old = state.value
        val watchlist = items.distinctBy { it.key }
        if (watchlist == old.watchlist) return
        val quotes = watchlist.associate { it.key to (old.quotes[it.key] ?: Quote()) }
        val retainedSelection = watchlist.firstOrNull { it.key == old.selected.key && it.key in old.quotes }
        val removedJobs = dailyJobs.filterValues { key -> watchlist.isEmpty() || key != null && key !in quotes }.keys
        dailyJobs.keys.removeAll(removedJobs)
        val studyJobsToCancel = if (retainedSelection == null) detachStudies() else emptyList()
        val queued = waitingDaily.mapTo(hashSetOf()) { it.key }
        waitingDaily.clear()
        watchlist.filterTo(waitingDaily) { it.key in queued || it.key !in old.quotes }
        state.value = old.copy(
            watchlist = watchlist,
            quotes = quotes,
            selected = retainedSelection ?: watchlist.firstOrNull() ?: old.selected,
            studies = if (retainedSelection != null) old.studies else emptyMap(),
        )
        // Release permits only after publishing the new queue's matching snapshot.
        for (job in removedJobs + studyJobsToCancel) {
            job.cancel()
        }
        if (retainedSelection == null) restartWaitingDaily()
        if (retainedSelection == null) saveSelection()
        startDaily()
    }

    fun request(frame: String) {
        val group = studyGroups.firstOrNull { frame in it.frames } ?: return
        requestGroups(listOf(group))
    }

    fun requestAll() = requestGroups(studyGroups)

    private fun requestGroups(groups: List<SourceGroup>) {
        val old = state.value
        if (old.watchlist.isEmpty()) return
        // A group publishes all its placeholders together; their presence records explicit demand.
        val missing = groups.filterNot { group -> group.frames.any { it in old.studies } }
        if (missing.isEmpty()) return
        state.value = old.copy(studies = old.studies + missing.flatMap { it.frames }.associateWith { Quote() })
        startStudies(missing)
    }

    private fun detachStudies() = studyJobs.values.toList().also { studyJobs.clear() }

    private fun restartWaitingDaily() {
        if (admission == null) return
        val waiting = dailyJobs.filterValues { it == null }.keys.toList()
        waiting.forEach { dailyJobs.remove(it) }
        waiting.forEach { it.cancel() }
        startDaily()
    }

    private suspend fun <T> admitted(type: LoadClassV1, key: String, block: suspend () -> T): T {
        val loads = admission ?: return block()
        return loads.run(type, key, block)
    }

    // Persist only the selected binding; loading a large watchlist must not evict it.
    private fun saveSelection() {
        val cache = recovery ?: return
        val current = state.value
        val key = current.selected.key
        val quote = current.quotes[key] ?: return
        if (quote.points.isEmpty() || quote.pending || quote.error != null) return
        saveJob?.cancel()
        saveJob = scope.launch {
            val stored = try {
                val savedAt = admitted(LoadClassV1.SAVE, key) {
                    cache.save(key, current.demo, current.through, quote)
                }
                quote.copy(savedAt = savedAt, storageError = null)
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                quote.copy(savedAt = null, storageError = "Не удалось сохранить историю")
            }
            coroutineContext.ensureActive()
            val latest = state.value
            if (latest.quotes[key] === quote) {
                state.value = latest.copy(quotes = latest.quotes + (key to stored))
            }
        }
    }

    private fun startDaily() {
        val group = SourceGroup.DAILY
        while (scope.isActive && dailyJobs.size < maxRequests &&
            waitingDaily.size > dailyJobs.values.count { it == null }
        ) {
            val job = scope.launch(start = CoroutineStart.LAZY) {
                val worker = checkNotNull(coroutineContext[Job])
                try {
                    while (worker in dailyJobs && waitingDaily.isNotEmpty()) {
                        val selectedOnly = admission != null &&
                            waitingDaily.any { it.key == state.value.selected.key }
                        suspend fun runOne() = requests.withPermit {
                            coroutineContext.ensureActive()
                            if (worker !in dailyJobs || waitingDaily.isEmpty()) return@withPermit
                            val old = state.value
                            val index = waitingDaily.indexOfFirst { it.key == old.selected.key }
                            // Selection may change while this worker waits for the pool.
                            if (selectedOnly && index < 0) return@withPermit
                            val item = waitingDaily.removeAt(index.coerceAtLeast(0))
                            val key = item.key
                            dailyJobs[worker] = key
                            var prior = old.quotes.getValue(key)
                            if (item.key == old.selected.key && prior.points.isEmpty()) {
                                val restored = try {
                                    recovery?.let { cache ->
                                        admitted(LoadClassV1.RESTORE, key) { cache.restore(key, old.demo, old.through) }
                                    }
                                } catch (e: CancellationException) {
                                    throw e
                                } catch (_: Exception) {
                                    Quote(storageError = "Не удалось восстановить историю")
                                }
                                coroutineContext.ensureActive()
                                if (dailyJobs[worker] != key) return@withPermit
                                if (restored != null) {
                                    prior = restored
                                    val latest = state.value
                                    state.value = latest.copy(quotes = latest.quotes + (key to restored))
                                }
                            }
                            val daily = load(item, old, group) { prior }.getValue(group.source)
                            if (dailyJobs[worker] != key) return@withPermit
                            val latest = state.value
                            state.value = latest.copy(quotes = latest.quotes + (key to daily))
                            if (worker !in dailyJobs) return@withPermit
                            if (key == state.value.selected.key) saveSelection()
                            dailyJobs[worker] = null
                        }
                        if (admission != null && !selectedOnly) backgroundSlots.withPermit { runOne() }
                        else runOne()
                    }
                } finally {
                    if (worker in dailyJobs) {
                        dailyJobs.remove(worker)
                        startDaily()
                    }
                }
            }
            dailyJobs[job] = null
            job.start()
        }
    }

    private fun startStudies(groups: List<SourceGroup>) {
        for (group in groups) {
            val old = state.value
            if (group in studyJobs || group.frames.none { old.studies[it]?.pending == true }) continue
            val job = scope.launch(start = CoroutineStart.LAZY) {
                val worker = coroutineContext[Job]
                try {
                    studySlots.withPermit {
                        requests.withPermit {
                            if (studyJobs[group] !== worker) return@launch
                            val updates = load(old.selected, old, group) { old.studies.getValue(it) }
                            if (studyJobs[group] === worker) {
                                val latest = state.value
                                state.value = latest.copy(studies = latest.studies + updates)
                            }
                        }
                    }
                } finally {
                    if (studyJobs[group] === worker) studyJobs.remove(group)
                }
            }
            studyJobs[group] = job
            job.start()
        }
    }

    private suspend fun load(
        item: Instrument, snapshot: Market, group: SourceGroup, previous: (String) -> Quote,
    ): Map<String, Quote> {
        currentCoroutineContext().ensureActive()
        fun unavailable(frame: String, message: String) =
            previous(frame).copy(pending = false, error = message, brief = null)
        fun failed(message: String) = group.frames.associateWith { unavailable(it, message) }
        val updates = try {
            val type = when {
                group != SourceGroup.DAILY -> LoadClassV1.STUDY
                item.key == snapshot.selected.key -> LoadClassV1.SELECTED
                else -> LoadClassV1.BACKGROUND
            }
            val series = admitted(type, "${item.key}:${group.source}") {
                fetch(item, snapshot.demo, group.source, snapshot.through)
            }.associateBy { it.timeframe }
            group.frames.associateWith { frame ->
                val reviewed = series[frame]
                val prior = previous(frame)
                when {
                    reviewed == null || reviewed.points.isEmpty() -> unavailable(frame, "Нет свечей")
                    group == SourceGroup.DAILY &&
                        reviewed.points.last().bar.date < (prior.points.lastOrNull()?.bar?.date ?: "") ->
                        unavailable(frame, "Источник отстаёт от сохранённой истории")
                    else -> Quote(reviewed.points, pending = false, brief = reviewed.brief, restored = prior.restored)
                }
            }
        } catch (e: CancellationException) {
            throw e
        } catch (_: IOException) {
            failed("Нет связи с MOEX")
        } catch (_: Exception) {
            failed("Ошибка данных")
        }
        // A cancelled load can still return from a native or otherwise non-cooperative call.
        currentCoroutineContext().ensureActive()
        return updates
    }
}

internal fun marketRepository(
    scope: CoroutineScope, demo: Boolean, selected: Instrument, initialWatchlist: List<Instrument> = instruments,
    recovery: DailyRecovery? = null,
): TerminalRepository {
    val data = MarketData()
    return TerminalRepository(scope, demo, selected, initialWatchlist = initialWatchlist, recovery = recovery, admission = NativeLoads) { instrument, synthetic, source, through ->
        val bars = withContext(Dispatchers.IO) { data.load(instrument, synthetic, source, through) }
        if (bars.isEmpty()) emptyList() else ReviewBridge.review(source, bars, periods)
    }
}
