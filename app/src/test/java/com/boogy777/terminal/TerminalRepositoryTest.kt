package com.boogy777.terminal

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import org.junit.Assert.*
import org.junit.Test
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.BiasV1
import uniffi.terminal_ffi.BriefV1
import uniffi.terminal_ffi.LoadClassV1
import uniffi.terminal_ffi.ObservationKindV1
import uniffi.terminal_ffi.ObservationV1
import uniffi.terminal_ffi.PointV2
import uniffi.terminal_ffi.RangePositionV1
import uniffi.terminal_ffi.ReviewedSeriesV1
import java.io.IOException
import java.time.LocalDate

// Round 5, Windows/JDK 17, JUnit 4.13.2/coroutines 1.9.0.
// Repro: gradlew.bat testDebugUnitTest --tests "*TerminalRepositoryTest"
@OptIn(ExperimentalCoroutinesApi::class)
class TerminalRepositoryTest {
    private val item = instruments.first()
    private val point = PointV2(
        BarV2("2026-03-05", 0, 100, 110, 90, 105, 10),
        listOf(101.0, 100.0, 99.0, null, null),
        null,
    )
    private val brief = BriefV1(BiasV1.UP, 110, 90, RangePositionV1.INSIDE, emptyList(), 4.76, -14.29)
    private fun series(frame: String, data: PointV2 = point, brief: BriefV1? = this.brief) =
        ReviewedSeriesV1(frame, listOf(data), brief)

    @Test
    fun usableBriefRequiresFreshNonemptyPoints() {
        val ready = Quote(listOf(point), pending = false, brief = brief)
        assertEquals(brief, ready.usableBrief)
        assertNull(ready.copy(pending = true).usableBrief)
        assertNull(ready.copy(error = "Ошибка данных").usableBrief)
        assertNull(ready.copy(points = emptyList()).usableBrief)
    }

    @Test
    fun croppedChartKeepsAllObservationsOnTheirOriginalCandleOnlyWhileCurrent() {
        val points = listOf(570, 585, 600, 615).map { point.copy(bar = point.bar.copy(minute = it)) }
        val events = listOf(
            ObservationV1(2, ObservationKindV1.CROSS_UP, 103.0),
            ObservationV1(2, ObservationKindV1.VOLUME, 2.0),
            ObservationV1(0, ObservationKindV1.BREAK_LOW, 112.0),
        )
        val quote = Quote(points, pending = false, brief = brief.copy(events = events))
        val window = points.takeLast(2)
        assertEquals(events.take(2), quote.observationsAt(window.first()))
        assertTrue(quote.observationsAt(window.last()).isEmpty())
        assertTrue(quote.copy(pending = true).observationsAt(window.first()).isEmpty())
        assertTrue(quote.copy(error = "offline").observationsAt(window.first()).isEmpty())
    }

    @Test
    fun intradayLinkCannotCrossSourceBoardOrTimeframeEvenWithTheSameTickerAndTimestamp() {
        val future = item.copy(kind = InstrumentKind.FUTURE)
        val day = LocalDate.parse(point.bar.date)
        val quote = Quote(listOf(point), pending = false, brief = brief)
        val market = Market(true, item, mapOf(item.key to quote, future.key to quote), day,
            studies = mapOf("m15" to quote, "h1" to quote), watchlist = listOf(item, future))
        val link = CandleLink(true, item, "m15", point.bar.time)
        assertTrue(link.matches(market, "m15"))
        assertFalse(link.matches(market.copy(demo = false), "m15"))
        assertFalse(link.matches(market.copy(selected = future), "m15"))
        assertFalse(link.matches(market, "h1"))
    }

    @Test
    fun lateDemoResultCannotReplaceAnOfflineExchangeResponse() = runTest {
        val gate = CompletableDeferred<Unit>()
        var started = false
        val repository = TerminalRepository(this, true, item) { instrument, demo, source, _ ->
            if (!demo) throw IOException()
            if (instrument == item) {
                started = true
                withContext(NonCancellable) { gate.await() }
            }
            listOf(series(source))
        }
        try {
            runCurrent()
            assertTrue(started)
            repository.reload(false)
            runCurrent()
            assertEquals(Quote(pending = false, error = "Нет связи с MOEX"), repository.market.value.study("d1"))
        } finally {
            gate.complete(Unit)
        }
        advanceUntilIdle()
        val market = repository.market.value
        assertFalse(market.demo)
        assertFalse(market.loading)
        val offline = Quote(pending = false, error = "Нет связи с MOEX")
        assertTrue(market.quotes.values.all { it == offline })
    }

    @Test
    fun keepsOnlyPreviousSameSourceDataAndReplaysDemandOnReload() = runTest {
        var offline = false
        val studyCalls = mutableListOf<Boolean>()
        val repository = TerminalRepository(this, false, item) { _, demo, source, _ ->
            if (source == "w1") studyCalls += demo
            if (offline) throw IOException()
            listOf(series(source))
        }
        repository.request("w1")
        advanceUntilIdle()
        val ready = Quote(listOf(point), pending = false, brief = brief)
        assertEquals(ready, repository.market.value.study("d1"))
        assertEquals(ready, repository.market.value.study("w1"))
        assertEquals(brief, repository.market.value.study("w1")?.usableBrief)
        offline = true
        repository.reload()
        assertEquals(Quote(listOf(point)), repository.market.value.study("d1"))
        assertEquals(Quote(listOf(point)), repository.market.value.study("w1"))
        assertNull(repository.market.value.study("w1")?.usableBrief)
        advanceUntilIdle()
        val stale = Quote(listOf(point), pending = false, error = "Нет связи с MOEX")
        assertEquals(stale, repository.market.value.study("d1"))
        assertEquals(stale, repository.market.value.study("w1"))
        assertNull(repository.market.value.study("w1")?.usableBrief)
        offline = false
        repository.reload()
        advanceUntilIdle()
        assertEquals(brief, repository.market.value.study("w1")?.usableBrief)
        repository.reload(true)
        assertTrue(repository.market.value.quotes.values.all { it == Quote() })
        assertEquals(mapOf("w1" to Quote()), repository.market.value.studies)
        advanceUntilIdle()
        assertEquals(listOf(false, false, false, true), studyCalls)
    }

    @Test
    fun missingBarsOrWarmupCannotReuseThePreviousBrief() = runTest {
        var weekly = listOf(series("w1"))
        val repository = TerminalRepository(this, true, item) { _, _, source, _ ->
            if (source == "w1") weekly else listOf(series(source))
        }
        repository.request("w1")
        advanceUntilIdle()
        assertEquals(brief, repository.market.value.study("w1")?.usableBrief)

        weekly = emptyList()
        repository.reload()
        advanceUntilIdle()
        assertEquals(Quote(listOf(point), pending = false, error = "Нет свечей"), repository.market.value.study("w1"))

        val warmup = point.copy(ema = listOf(101.0, 100.0, null, null, null))
        weekly = listOf(series("w1", warmup, brief = null))
        repository.reload()
        advanceUntilIdle()
        val quote = requireNotNull(repository.market.value.study("w1"))
        assertEquals(Quote(listOf(warmup), pending = false), quote)
        assertNull(quote.usableBrief)
    }

    @Test
    fun studiesOpenedAfterMidnightKeepTheDailyCutoffUntilReload() = runTest {
        val first = LocalDate.of(2026, 12, 31)
        var day = first
        val requests = mutableMapOf<String, LocalDate>()
        val repository = TerminalRepository(this, false, item, { day }) { _, _, source, through ->
            requests[source] = through
            listOf(series(source))
        }
        advanceUntilIdle()
        day = first.plusDays(1)
        repository.select(instruments.last())
        repository.request("mo1")
        advanceUntilIdle()
        assertEquals(mapOf("d1" to first, "mo1" to first), requests)
        repository.reload()
        advanceUntilIdle()
        assertEquals(mapOf("d1" to day, "mo1" to day), requests)
    }

    @Test
    fun demandFansOutOneFetchPerSourceAndRequestAllLoadsOnlyMissingGroups() = runTest {
        val calls = mutableListOf<Pair<Instrument, String>>()
        val hourly = listOf(series("h12"), series("h1"), series("h4", point.copy(changePct = 1.0)))
        val repository = TerminalRepository(this, true, item) { instrument, _, source, _ ->
            calls += instrument to source
            when (source) {
                "h1" -> hourly
                "m1" -> listOf(series("m5"), ReviewedSeriesV1("m15", emptyList(), null), series("m30"))
                else -> listOf(series(source))
            }
        }
        repository.request("d1")
        advanceUntilIdle()
        assertEquals(instruments.map { it to "d1" }, calls)
        repository.request("h4")
        repository.request("h12")
        assertEquals(hourly.map { it.timeframe }.toSet(), repository.market.value.studies.keys)
        assertTrue(repository.market.value.studies.values.all { it.pending })
        advanceUntilIdle()
        assertEquals(
            hourly.associate { it.timeframe to Quote(it.points, pending = false, brief = it.brief) },
            repository.market.value.studies,
        )
        repository.requestAll()
        repository.request("m30")
        repository.requestAll()
        advanceUntilIdle()
        val expected = instruments.map { it to "d1" } + listOf("w1", "mo1", "h1", "m1").map { item to it }
        assertEquals(expected.associateWith { 1 }, calls.groupingBy { it }.eachCount())
        assertEquals(frames.keys - "d1", repository.market.value.studies.keys)
        assertEquals(Quote(pending = false, error = "Нет свечей"), repository.market.value.study("m15"))
        assertFalse(repository.market.value.loading)
    }

    @Test
    fun lateStudyCannotOverwriteNewTickerAndDailyQuotesAreKept() = runTest {
        val next = instruments[1]
        val gate = CompletableDeferred<Unit>()
        val fresh = point.copy(changePct = 2.0)
        val freshBrief = brief.copy(upper = 120)
        val freshQuote = Quote(listOf(fresh), pending = false, brief = freshBrief)
        val dailyCalls = mutableListOf<Instrument>()
        var oldStarted = false
        val repository = TerminalRepository(this, true, item) { instrument, _, source, _ ->
            if (source == "d1") {
                dailyCalls += instrument
                listOf(series(source, brief = if (instrument == next) freshBrief else brief))
            } else if (instrument == item) {
                oldStarted = true
                withContext(NonCancellable) { gate.await() }
                listOf(series(source))
            } else listOf(series(source, fresh, freshBrief))
        }
        try {
            repository.request("w1")
            runCurrent()
            assertTrue(oldStarted)
            val quotes = repository.market.value.quotes
            repository.select(next)
            assertSame(quotes, repository.market.value.quotes)
            assertTrue(repository.market.value.studies.isEmpty())
            assertEquals(freshBrief, repository.market.value.study("d1")?.usableBrief)
            repository.request("w1")
            assertEquals(Quote(), repository.market.value.study("w1"))
            runCurrent()
            assertEquals(freshQuote, repository.market.value.study("w1"))
        } finally {
            gate.complete(Unit)
        }
        advanceUntilIdle()
        assertEquals(next, repository.market.value.selected)
        assertEquals(freshQuote, repository.market.value.study("w1"))
        assertEquals(freshBrief, repository.market.value.study("w1")?.usableBrief)
        assertEquals(instruments, dailyCalls)
    }

    @Test
    fun selectedDailyIsFirstAndDailyProgressesWhileTwoStudiesWait() = runTest {
        val initial = instruments.last()
        val next = instruments[instruments.lastIndex - 1]
        val daily = mutableListOf<Instrument>()
        val releaseDaily = Channel<Unit>(Channel.UNLIMITED)
        val releaseStudies = CompletableDeferred<Unit>()
        var active = 0
        var peak = 0
        var studiesActive = 0
        val repository = TerminalRepository(this, true, initial) { instrument, _, source, _ ->
            peak = maxOf(peak, ++active)
            if (source == "d1") {
                daily += instrument
                releaseDaily.receive()
            } else {
                studiesActive++
                releaseStudies.await()
                studiesActive--
            }
            active--
            emptyList()
        }
        assertEquals(instruments.associate { it.key to Quote() }, repository.market.value.quotes)
        runCurrent()
        assertEquals(initial, daily.first())
        assertEquals(3, daily.size)
        repository.select(next)
        repository.requestAll()
        runCurrent()
        assertEquals(3, daily.size)
        repeat(3) { releaseDaily.trySend(Unit).getOrThrow() }
        runCurrent()
        assertEquals(next, daily[3])
        assertEquals(2, studiesActive)
        releaseDaily.trySend(Unit).getOrThrow()
        runCurrent()
        assertEquals(5, daily.size)
        assertEquals(2, studiesActive)
        repeat(instruments.size) { releaseDaily.trySend(Unit).getOrThrow() }
        releaseStudies.complete(Unit)
        advanceUntilIdle()
        assertEquals(3, peak)
        assertEquals(instruments.associateWith { 1 }, daily.groupingBy { it }.eachCount())
        assertFalse(repository.market.value.loading)
    }

    @Test
    fun replacingAndReorderingLoadsOnlyTheAddedDailyAtTheExistingCutoff() = runTest {
        val added = Instrument("NEW", "Новый инструмент")
        val first = LocalDate.of(2026, 12, 31)
        var day = first
        val calls = mutableListOf<Triple<String, String, LocalDate>>()
        val repository = TerminalRepository(this, true, item, { day }, listOf(item)) { instrument, _, source, through ->
            calls += Triple(instrument.key, source, through)
            listOf(series(source))
        }
        repository.request("w1")
        advanceUntilIdle()
        val before = repository.market.value
        calls.clear()
        day = first.plusDays(1)

        repository.replaceWatchlist(listOf(added, item, added.copy(name = "Дубликат")))
        val pending = repository.market.value
        assertEquals(listOf(added, item), pending.watchlist)
        assertEquals(item, pending.selected)
        assertEquals(before.quotes + (added.key to Quote()), pending.quotes)
        assertSame(before.quotes[item.key], pending.quotes[item.key])
        assertSame(before.studies, pending.studies)
        assertEquals(listOf(item), before.watchlist)
        assertEquals(setOf(item.key), before.quotes.keys)
        advanceUntilIdle()
        assertEquals(listOf(Triple(added.key, "d1", first)), calls)
        assertEquals(Quote(listOf(point), pending = false, brief = brief), repository.market.value.quotes[added.key])
        assertSame(before.studies, repository.market.value.studies)
    }

    @Test
    fun replacingAwayAndBackDiscardsTheLateDailyButKeepsRetainedWork() = runTest {
        val removed = Instrument("LATE", "Старое название")
        val queued = Instrument("QUEUED", "Не загружать")
        val readded = removed.copy(name = "Новое название")
        val late = CompletableDeferred<Unit>()
        val retained = CompletableDeferred<Unit>()
        val fresh = point.copy(changePct = 3.0)
        val calls = mutableListOf<Instrument>()
        var lateFinished = false
        val repository = TerminalRepository(this, true, item, initialWatchlist = listOf(item, removed, queued)) {
            instrument, _, source, _ ->
            calls += instrument
            when (instrument) {
                removed -> withContext(NonCancellable) {
                    late.await()
                    lateFinished = true
                    listOf(series(source))
                }
                readded -> listOf(series(source, fresh))
                else -> {
                    retained.await()
                    listOf(series(source))
                }
            }
        }
        val freshQuote = Quote(listOf(fresh), pending = false, brief = brief)
        try {
            repository.replaceWatchlist(listOf(item, removed))
            runCurrent()
            assertEquals(listOf(item, removed), calls)
            repository.replaceWatchlist(listOf(item))
            assertEquals(listOf(item), repository.market.value.watchlist)
            assertEquals(mapOf(item.key to Quote()), repository.market.value.quotes)

            repository.replaceWatchlist(listOf(readded, item))
            assertEquals(Quote(), repository.market.value.quotes[removed.key])
            runCurrent()
            assertEquals(freshQuote, repository.market.value.quotes[removed.key])
        } finally {
            late.complete(Unit)
            retained.complete(Unit)
        }
        advanceUntilIdle()
        assertTrue(lateFinished)
        assertEquals(listOf(item, removed, readded), calls)
        assertEquals(listOf(readded, item), repository.market.value.watchlist)
        assertEquals(freshQuote, repository.market.value.quotes[removed.key])
        assertEquals(Quote(listOf(point), pending = false, brief = brief), repository.market.value.quotes[item.key])
    }

    @Test
    fun restoresByKeyAndSeparatesStockAndFutureWithTheSameTicker() = runTest {
        val first = Instrument("SAME", "Акция")
        val selected = Instrument("SAME", "Фьючерс", InstrumentKind.FUTURE)
        val futurePoint = point.copy(changePct = 6.0)
        val restored = mutableListOf(first, item, first.copy(name = "Дубликат"), selected)
        val calls = mutableListOf<Instrument>()
        val repository = TerminalRepository(this, false, selected.copy(name = "Старое имя"), initialWatchlist = restored) {
            instrument, _, source, _ ->
            calls += instrument
            listOf(series(source, if (instrument == selected) futurePoint else point))
        }
        restored.clear()
        val expected = listOf(first, item, selected)
        assertEquals(expected, repository.market.value.watchlist)
        assertEquals(expected.associate { it.key to Quote() }, repository.market.value.quotes)
        assertEquals(selected, repository.market.value.selected)
        advanceUntilIdle()
        assertEquals(listOf(selected, first, item), calls)
        assertEquals(listOf(futurePoint), repository.market.value.study("d1")?.points)

        repository.select(instruments.last())
        assertEquals(selected, repository.market.value.selected)
        repository.select(first.copy(name = "Старое имя"))
        assertEquals(first, repository.market.value.selected)
        assertEquals(listOf(point), repository.market.value.study("d1")?.points)
        calls.clear()
        repository.reload(true)
        advanceUntilIdle()
        assertEquals(expected, repository.market.value.watchlist)
        assertEquals(expected, calls)

        val missing = TerminalRepository(this, false, selected, initialWatchlist = listOf(first, item)) {
            _, _, source, _ -> listOf(series(source))
        }
        assertEquals(first, missing.market.value.selected)
        assertEquals(listOf(first, item), missing.market.value.watchlist)
    }

    @Test
    fun replacingTheSelectionCancelsItsStudiesAndCanEmptyTheList() = runTest {
        val selected = Instrument("CHOSEN", "Выбранный")
        val other = instruments[1]
        val lateStudy = CompletableDeferred<Unit>()
        var studyStarted = false
        val repository = TerminalRepository(this, true, selected, initialWatchlist = listOf(item, selected, other)) {
            instrument, _, source, _ ->
            if (source == "w1" && instrument == selected) {
                studyStarted = true
                withContext(NonCancellable) { lateStudy.await() }
            }
            listOf(series(source))
        }
        try {
            repository.request("w1")
            runCurrent()
            assertTrue(studyStarted)
            val quotes = repository.market.value.quotes
            repository.replaceWatchlist(listOf(item, other))
            assertEquals(item, repository.market.value.selected)
            assertEquals(listOf(item, other), repository.market.value.watchlist)
            assertEquals(quotes - selected.key, repository.market.value.quotes)
            assertTrue(repository.market.value.studies.isEmpty())
            repository.replaceWatchlist(emptyList())
            assertEquals(item, repository.market.value.selected)
            assertTrue(repository.market.value.quotes.isEmpty())
            assertNull(repository.market.value.study("d1"))
        } finally {
            lateStudy.complete(Unit)
        }
        advanceUntilIdle()
        assertTrue(repository.market.value.watchlist.isEmpty())
        assertTrue(repository.market.value.studies.isEmpty())
        assertFalse(repository.market.value.loading)
    }

    @Test
    fun emptyWatchlistMakesNoRequestsAndTheFirstReplacementSelectsItsFirstMember() = runTest {
        val other = instruments[1]
        val calls = mutableListOf<Pair<Instrument, String>>()
        val repository = TerminalRepository(this, true, item, initialWatchlist = emptyList()) { instrument, _, source, _ ->
            calls += instrument to source
            listOf(series(source))
        }
        repository.requestAll()
        repository.reload(false)
        advanceUntilIdle()
        val empty = repository.market.value
        assertEquals(item, empty.selected)
        assertTrue(empty.watchlist.isEmpty())
        assertTrue(empty.quotes.isEmpty())
        assertTrue(empty.studies.isEmpty())
        assertFalse(empty.loading)
        assertTrue(calls.isEmpty())

        repository.replaceWatchlist(listOf(other, item))
        assertEquals(other, repository.market.value.selected)
        advanceUntilIdle()
        assertEquals(listOf(other to "d1", item to "d1"), calls)
    }

    @Test
    fun largeReorderPrioritizesSelectionWithoutDuplicatingPendingWork() = runTest {
        val list = (0 until 600).map { Instrument("T$it", "Instrument $it") }
        val calls = mutableListOf<String>()
        val release = Channel<Unit>(Channel.UNLIMITED)
        val repository = TerminalRepository(this, true, list.first(), initialWatchlist = list) { instrument, _, source, _ ->
            calls += instrument.key
            release.receive()
            listOf(series(source))
        }
        try {
            runCurrent()
            assertEquals(list.take(3).map { it.key }, calls)
            repository.replaceWatchlist(list.reversed())
            repository.select(list.last())
            release.send(Unit)
            runCurrent()
            assertEquals(list.last().key, calls[3])
        } finally {
            repeat(list.size) { release.trySend(Unit).getOrThrow() }
        }
        advanceUntilIdle()
        assertEquals(list.associate { it.key to 1 }, calls.groupingBy { it }.eachCount())
        assertTrue(repository.market.value.quotes.values.none { it.pending })
    }

    @Test
    fun selectingDuringAdmissionCancelsWaitingWorkAndNeverDuplicatesFetch() = runTest {
        val list = (0 until 5).map { Instrument("T$it", "Instrument $it") }
        val gate = CompletableDeferred<Unit>()
        val calls = mutableListOf<String>()
        var blocked = false
        var cancelled = false
        val admission = object : LoadAdmission {
            override suspend fun <T> run(type: LoadClassV1, key: String, block: suspend () -> T): T {
                if (type == LoadClassV1.BACKGROUND && !blocked) {
                    blocked = true
                    try {
                        gate.await()
                    } finally {
                        cancelled = !gate.isCompleted
                    }
                }
                return block()
            }
        }
        val repository = TerminalRepository(
            this, true, list.first(), initialWatchlist = list, admission = admission,
        ) { instrument, _, source, _ ->
            calls += instrument.key
            listOf(series(source))
        }
        try {
            runCurrent()
            assertTrue(blocked)
            repository.select(list.last())
            runCurrent()
            assertTrue(cancelled)
            assertEquals(list.last().key, calls[1])
        } finally {
            gate.complete(Unit)
        }
        advanceUntilIdle()
        assertEquals(list.associate { it.key to 1 }, calls.groupingBy { it }.eachCount())
        assertTrue(repository.market.value.quotes.values.none { it.pending })
    }

    @Test
    fun oversizedMetadataAndInvalidTickersNeverReachDailyOrStudyFetch() = runTest {
        val invalid = listOf(
            Instrument("X".repeat(17), "Ticker"),
            Instrument("NAME", "😀".repeat(129)),
            Instrument("ISIN", "Name", isin = "I".repeat(33)),
        )
        val valid = Instrument("VALID", "😀".repeat(128), isin = "I".repeat(32))
        val watchlist = invalid + valid
        val calls = mutableListOf<Pair<String, String>>()
        val repository = TerminalRepository(this, true, invalid.first(), initialWatchlist = watchlist) {
            instrument, _, source, _ ->
            calls += instrument.key to source
            listOf(series(source))
        }
        for (instrument in invalid) {
            repository.select(instrument)
            repository.request("w1")
            runCurrent()
            val daily = repository.market.value.quotes.getValue(instrument.key)
            val study = requireNotNull(repository.market.value.study("w1"))
            assertFalse(daily.pending)
            assertNotNull(daily.error)
            assertFalse(study.pending)
            assertNotNull(study.error)
        }
        repository.select(valid)
        repository.request("w1")
        advanceUntilIdle()
        assertEquals(watchlist, repository.market.value.watchlist)
        assertEquals(setOf(valid.key to "d1", valid.key to "w1"), calls.toSet())
        assertEquals(2, calls.size)
    }
}
