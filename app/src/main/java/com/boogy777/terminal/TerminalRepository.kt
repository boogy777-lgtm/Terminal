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
import uniffi.terminal_ffi.LoadClassV1
import uniffi.terminal_ffi.OwnerFeedV1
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
private fun dispatchable(item: Instrument) =
    item.name.length <= 256 && item.isin.length <= 32 && validInstrument(item)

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
    private var nextDaily = 0
    // A worker stays unassigned until it has a permit, so the latest selection gets priority.
    private class DailyWork(var key: String? = null, var dispatched: Boolean = false)
    private val dailyJobs = mutableMapOf<Job, DailyWork>()
    private val studyJobs = mutableMapOf<SourceGroup, Job>()
    private var saveJob: Job? = null

    init { startDaily() }

    // Independent read-only namespace. Only the remote owner supplies its values.
    // A cold collection starts with a full read after each lifecycle restart.
    fun observeOwner(port: Int, token: String): Flow<OwnerView> {
        return flow {
            val client = OwnerClient(port, token)
            OwnerFeedV1().use { feed ->
                val reader = OwnerFeedReader()
                var lastGoodAt = TimeSource.Monotonic.markNow()
                suspend fun retry(status: OwnerStatus, delayMillis: Long) {
                    reader.reset()
                    val stale = reader.snapshot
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
                        client.fetch(feed, reader)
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
                    lastGoodAt = TimeSource.Monotonic.markNow()
                    emit(OwnerView(if (reader.resynced) OwnerStatus.RESYNCED else OwnerStatus.CONNECTED, publication))
                    delay(1_000)
                }
            }
        }.flowOn(Dispatchers.IO).conflate()
    }

    fun reload(demo: Boolean = state.value.demo) {
        val old = state.value
        val demand = studyGroups.filter { group -> group.frames.any { it in old.studies } }
        val jobs = dailyJobs.keys.toList() + detachStudies()
        dailyJobs.clear()
        nextDaily = 0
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
        val removedJobs = dailyJobs.filterValues { work ->
            watchlist.isEmpty() || work.key?.let { it !in quotes } == true
        }.keys.toList()
        dailyJobs.keys.removeAll(removedJobs)
        val studyJobsToCancel = if (retainedSelection == null) detachStudies() else emptyList()
        nextDaily = 0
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
        val waiting = dailyJobs.filterValues { !it.dispatched }.keys.toList()
        if (waiting.any { dailyJobs[it]?.key != null }) nextDaily = 0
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
        val key = state.value.selected.key
        val quote = state.value.quotes[key] ?: return
        val demo = state.value.demo
        val through = state.value.through
        if (quote.points.isEmpty() || quote.pending || quote.error != null) return
        saveJob?.cancel()
        saveJob = scope.launch {
            val stored = try {
                val savedAt = admitted(LoadClassV1.SAVE, key) {
                    cache.save(key, demo, through, quote)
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

    private fun dailyCandidate(): Instrument? {
        val market = state.value
        fun available(item: Instrument) =
            market.quotes[item.key]?.pending == true && dailyJobs.values.none { it.key == item.key }
        if (available(market.selected)) return market.selected
        while (nextDaily < market.watchlist.size) {
            val item = market.watchlist[nextDaily]
            if (available(item)) return item
            nextDaily++
        }
        return null
    }

    private data class DailyInput(
        val item: Instrument, val demo: Boolean, val through: LocalDate, val selected: Boolean, val prior: Quote,
    )

    private fun dailyInput(item: Instrument): DailyInput {
        val market = state.value
        return DailyInput(item, market.demo, market.through, item.key == market.selected.key, market.quotes.getValue(item.key))
    }

    private fun startDaily() {
        val group = SourceGroup.DAILY
        while (scope.isActive && dailyJobs.size < maxRequests && dailyCandidate() != null) {
            val job = scope.launch(start = CoroutineStart.LAZY) {
                val worker = checkNotNull(coroutineContext[Job])
                try {
                    while (worker in dailyJobs && dailyCandidate() != null) {
                        val selectedOnly = admission != null && dailyCandidate()?.key == state.value.selected.key
                        suspend fun runOne() = requests.withPermit {
                            coroutineContext.ensureActive()
                            val work = dailyJobs[worker] ?: return@withPermit
                            val item = dailyCandidate() ?: return@withPermit
                            // Selection may change while this worker waits for the pool.
                            if (selectedOnly && item.key != state.value.selected.key) return@withPermit
                            val key = item.key
                            work.key = key
                            val input = dailyInput(item)
                            var prior = input.prior
                            if (!dispatchable(item)) {
                                val latest = state.value
                                state.value = latest.copy(quotes = latest.quotes + (key to prior.copy(
                                    pending = false, brief = null, error = "Ошибка данных",
                                )))
                                work.key = null
                                return@withPermit
                            }
                            if (input.selected && prior.points.isEmpty()) {
                                val restored = try {
                                    recovery?.let { cache ->
                                        admitted(LoadClassV1.RESTORE, key) { cache.restore(key, input.demo, input.through) }
                                    }
                                } catch (e: CancellationException) {
                                    throw e
                                } catch (_: Exception) {
                                    Quote(storageError = "Не удалось восстановить историю")
                                }
                                coroutineContext.ensureActive()
                                if (dailyJobs[worker] !== work) return@withPermit
                                if (restored != null) {
                                    prior = restored
                                    val latest = state.value
                                    state.value = latest.copy(quotes = latest.quotes + (key to restored))
                                }
                            }
                            val daily = load(item, input.demo, input.through, input.selected, group, { prior }) {
                                withContext(scope.coroutineContext.minusKey(Job)) {
                                    coroutineContext.ensureActive()
                                    if (dailyJobs[worker] !== work) throw CancellationException()
                                    work.dispatched = true
                                }
                            }.getValue(group.source)
                            if (dailyJobs[worker] !== work) return@withPermit
                            val latest = state.value
                            state.value = latest.copy(quotes = latest.quotes + (key to daily))
                            if (worker !in dailyJobs) return@withPermit
                            if (key == state.value.selected.key) saveSelection()
                            work.key = null
                            work.dispatched = false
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
            dailyJobs[job] = DailyWork()
            job.start()
        }
    }

    private fun startStudies(groups: List<SourceGroup>) {
        for (group in groups) {
            val old = state.value
            if (group in studyJobs || group.frames.none { old.studies[it]?.pending == true }) continue
            val item = old.selected
            val demo = old.demo
            val through = old.through
            val previous = group.frames.associateWith { old.studies.getValue(it) }
            if (!dispatchable(item)) {
                state.value = old.copy(studies = old.studies + previous.mapValues { (_, quote) ->
                    quote.copy(pending = false, brief = null, error = "Ошибка данных")
                })
                continue
            }
            val job = scope.launch(start = CoroutineStart.LAZY) {
                val worker = coroutineContext[Job]
                try {
                    studySlots.withPermit {
                        requests.withPermit {
                            if (studyJobs[group] !== worker) return@launch
                            val updates = load(item, demo, through, true, group, { previous.getValue(it) })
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
        item: Instrument, demo: Boolean, through: LocalDate, selected: Boolean, group: SourceGroup,
        previous: (String) -> Quote, beforeFetch: suspend () -> Unit = {},
    ): Map<String, Quote> {
        currentCoroutineContext().ensureActive()
        fun unavailable(frame: String, message: String) =
            previous(frame).copy(pending = false, error = message, brief = null)
        fun failed(message: String) = group.frames.associateWith { unavailable(it, message) }
        val updates = try {
            val type = when {
                group != SourceGroup.DAILY -> LoadClassV1.STUDY
                selected -> LoadClassV1.SELECTED
                else -> LoadClassV1.BACKGROUND
            }
            val series = admitted(type, "${item.key}:${group.source}") {
                beforeFetch()
                fetch(item, demo, group.source, through)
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
