package com.boogy777.terminal

import java.time.LocalDate
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import org.junit.Assert.*
import org.junit.Test
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.PointV2
import uniffi.terminal_ffi.PositionPointV1
import uniffi.terminal_ffi.PositionRowV1
import uniffi.terminal_ffi.PositionSeriesV1
import uniffi.terminal_ffi.PositionSideV1

@OptIn(ExperimentalCoroutinesApi::class)
class PositionRepositoryTest {
    private val item = Instrument("SiZ6", "Dollar", InstrumentKind.FUTURE)
    private val through = LocalDate.parse("2026-03-20")

    private fun quote(vararg days: String) = Quote(
        days.map { PointV2(BarV2(it, 0, 100, 110, 90, 105, 10), emptyList(), null) },
        pending = false,
    )

    private fun market(quote: Quote = quote("2026-03-04", "2026-03-05", "2026-03-06")) =
        Market(false, item, mapOf(item.key to quote), through)

    private fun rows(family: String, day: LocalDate): List<PositionRowV1> {
        val time = day.toEpochDay() * 86_400
        return listOf(
            PositionRowV1(family, true, 1, 1, time, time, day.toString(), time, 2, 12, -10, 4, 3),
            PositionRowV1(family, false, 1, 1, time, time, day.toString(), time, -2, 8, -10, 2, 3),
        )
    }

    private fun series(family: String, rows: List<PositionRowV1>): PositionSeriesV1 {
        val row = rows.first()
        val side = PositionSideV1(12, 10, 4, 3, 2, null, null)
        return PositionSeriesV1(
            family, listOf(PositionPointV1(row.tradedAt, row.publishedAt, row.sessionDate!!, false, side, side)),
            0, false,
        )
    }

    @Test
    fun latestEligibleDayIsSharedAndReusedAcrossCollectorGaps() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val state = MutableStateFlow(market())
        val requests = mutableListOf<LocalDate>()
        var reviews = 0
        val repository = PositionRepository(
            backgroundScope, state,
            load = { family, day -> requests += day; rows(family, day) },
            review = { family, rows, _, delay, maxAge ->
                assertEquals(15 * 86_400L, delay)
                assertEquals(20 * 86_400L, maxAge)
                reviews++
                series(family, rows)
            },
            io = dispatcher, cpu = dispatcher,
        )
        val first = mutableListOf<PositionState>()
        val second = mutableListOf<PositionState>()
        val a = backgroundScope.launch { repository.observe(item, false).collect { first += it } }
        val b = backgroundScope.launch { repository.observe(item, false).collect { second += it } }
        runCurrent()
        assertEquals(listOf(LocalDate.parse("2026-03-05")), requests)
        assertEquals(1, reviews)
        assertTrue(first.last() is PositionState.Ready)
        assertEquals(first.last(), second.last())

        a.cancelAndJoin()
        b.cancelAndJoin()
        runCurrent()
        val afterRotation = mutableListOf<PositionState>()
        val c = backgroundScope.launch { repository.observe(item, false).collect { afterRotation += it } }
        runCurrent()
        assertTrue(afterRotation.last() is PositionState.Ready)
        assertEquals(1, reviews)
        repository.retry()
        runCurrent()
        assertEquals(2, reviews)
        c.cancelAndJoin()
        runCurrent()
        assertEquals(0, state.subscriptionCount.value)
        state.value = state.value.copy(through = through.plusDays(1))
        runCurrent()
        assertEquals(2, requests.size)
        state.value = market()
        advanceTimeBy(5_000)
        runCurrent()
        assertEquals(0, state.subscriptionCount.value)
        val reopened = backgroundScope.launch { repository.observe(item, false).collect {} }
        runCurrent()
        assertEquals(3, reviews)
        reopened.cancel()
    }

    @Test
    fun lateOldCutoffCannotPublishAfterCutoffSwitch() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val gate = CompletableDeferred<Unit>()
        val state = MutableStateFlow(market())
        val calls = mutableListOf<LocalDate>()
        val repository = PositionRepository(
            backgroundScope, state,
            load = { family, day ->
                calls += day
                if (day == LocalDate.parse("2026-03-05")) withContext(NonCancellable) { gate.await() }
                rows(family, day)
            },
            review = { family, rows, _, _, _ -> series(family, rows) },
            io = dispatcher, cpu = dispatcher,
        )
        val seen = mutableListOf<PositionState>()
        val job = backgroundScope.launch { repository.observe(item, false).collect { seen += it } }
        runCurrent()
        state.value = state.value.copy(through = through.plusDays(1))
        runCurrent()
        assertFalse(seen.any { it is PositionState.Ready })
        gate.complete(Unit)
        runCurrent()
        assertEquals(listOf(LocalDate.parse("2026-03-05"), LocalDate.parse("2026-03-06")), calls)
        val ready = seen.filterIsInstance<PositionState.Ready>()
        assertEquals(1, ready.size)
        assertEquals("2026-03-06", ready.single().series.points.single().sessionDate)
        job.cancel()
    }

    @Test
    fun pendingAndInconsistentDailyPricesNeverLoadPublicPositions() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val state = MutableStateFlow(market(Quote(points = quote("2026-03-05").points, pending = true)))
        var calls = 0
        val repository = PositionRepository(
            backgroundScope, state,
            load = { _, _ -> calls++; emptyList() },
            io = dispatcher, cpu = dispatcher,
        )
        val seen = mutableListOf<PositionState>()
        val job = backgroundScope.launch { repository.observe(item, false).collect { seen += it } }
        runCurrent()
        assertEquals(PositionState.Loading, seen.last())
        state.value = market(quote("2026-03-21"))
        runCurrent()
        assertTrue(seen.last() is PositionState.Unavailable)
        state.value = market(quote("2026-03-06"))
        runCurrent()
        assertTrue(seen.last() is PositionState.Unavailable)
        assertEquals(0, calls)
        job.cancel()
    }

    @Test
    fun demoUsesIndependentPairedFixtureAndModeSwitchHidesIt() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val state = MutableStateFlow(market(Quote()).copy(demo = true))
        var loads = 0
        var reviewedRows = emptyList<PositionRowV1>()
        val repository = PositionRepository(
            backgroundScope, state,
            load = { _, _ -> loads++; emptyList() },
            review = { family, rows, _, delay, maxAge ->
                assertEquals(0L, delay)
                assertEquals(5 * 86_400L, maxAge)
                reviewedRows = rows
                series(family, rows)
            },
            now = { through.plusDays(1).toEpochDay() * 86_400 },
            io = dispatcher, cpu = dispatcher,
        )
        val seen = mutableListOf<PositionState>()
        val job = backgroundScope.launch { repository.observe(item, true).collect { seen += it } }
        runCurrent()
        assertTrue((seen.last() as PositionState.Ready).demo)
        assertTrue(reviewedRows.size > 2)
        assertTrue(reviewedRows.groupBy { it.tradedAt }.values.all { it.size == 2 && it.sumOf { row -> row.net } == 0L })
        assertEquals(setOf(true, false), reviewedRows.map { it.physical }.toSet())
        assertTrue(reviewedRows.all { it.sessionDate == through.toString() })
        assertEquals(0, loads)
        state.value = state.value.copy(demo = false)
        runCurrent()
        assertEquals(PositionState.Loading, seen.last())
        job.cancel()
    }
}
