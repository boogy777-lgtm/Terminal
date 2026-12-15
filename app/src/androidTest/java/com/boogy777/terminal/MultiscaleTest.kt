package com.boogy777.terminal

import androidx.test.ext.junit.runners.AndroidJUnit4
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.first
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.AnalyzeV2Exception
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.BiasV1
import uniffi.terminal_ffi.ObservationKindV1
import uniffi.terminal_ffi.ObservationV1
import uniffi.terminal_ffi.RangePositionV1
import uniffi.terminal_ffi.analyzeReviewedV1
import uniffi.terminal_ffi.analyzeV2
import java.time.LocalDate

// Round 5. Android + UniFFI 0.29.4. Repro on an emulator: gradlew connectedDebugAndroidTest
@RunWith(AndroidJUnit4::class)
class MultiscaleTest {
    @Test
    fun demoPublishesAllFortyFiveValuesThroughThePackagedRustLibrary() = runBlocking<Unit> {
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
        try {
            val market = withTimeout(30_000) {
                val repository = withContext(Dispatchers.Main.immediate) {
                    marketRepository(scope, true, instruments.first()).also { it.requestAll() }
                }
                repository.market.first { !it.loading }
            }
            assertEquals(listOf(9, 21, 50, 100, 200), periods)
            assertEquals(9, frames.size)
            assertTrue(market.demo)
            for (frame in frames.keys) {
                val quote = requireNotNull(market.study(frame)) { "Missing frame $frame" }
                assertNull(frame, quote.error)
                assertNotNull(frame, quote.usableBrief)
                assertTrue("$frame: ${quote.points.size} bars", quote.points.size in 200..600)
                val values = quote.points.last().ema
                assertEquals(frame, 5, values.size)
                assertTrue("$frame: $values", values.all { it != null && it.isFinite() && it > 0 })
            }
            assertSame(market.quotes[market.selected.ticker], market.study("d1"))
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun bridgePreservesLargeCountersNullWarmupAndIntradayBoundaries() {
        val first = BarV2("2026-03-05", 599, 10_000, 10_010, 10_000, 10_010, 9_007_199_254_740_993L)
        val next = BarV2("2026-03-05", 600, 10_010, 10_020, 10_010, 10_020, 12L)
        val frames = analyzeV2("m1", listOf(first, next), listOf(2, 200))
        val five = frames.single { it.timeframe == "m5" }.points
        assertEquals(2, five.size)
        assertEquals(595, five.first().bar.minute)
        assertEquals(first.volume, five.first().bar.volume)
        assertEquals(next, five.last().bar)
        assertNull(five.first().ema[0])
        assertEquals(10_015.0, requireNotNull(five.last().ema[0]), 1e-10)
        assertNull(five.last().ema[1])
    }

    @Test
    fun bridgeEnforcesNativeCalendarCadenceWithoutFillingGaps() {
        fun bars(vararg dates: String) = dates.map { BarV2(it, 0, 10_000, 10_000, 10_000, 10_000, 1) }

        val sameWeekAcrossNewYear = bars("2024-12-29", "2024-12-30", "2025-01-01")
        val sameLeapMonth = bars("2024-01-31", "2024-02-01", "2024-02-29")
        for ((source, history) in listOf(
            "w1" to sameWeekAcrossNewYear,
            "mo1" to sameLeapMonth,
            "d1" to bars("2024-02-28", "2024-02-29", "2024-02-29"),
        )) {
            val error = assertThrows(AnalyzeV2Exception.TimestampsNotAscending::class.java) {
                analyzeV2(source, history, listOf(1))
            }
            assertEquals(source, 2u, error.index)
        }

        for ((source, history) in listOf(
            "w1" to bars("2024-12-29", "2024-12-30", "2025-01-06", "2025-01-20"),
            "mo1" to bars("2024-01-31", "2024-02-29", "2024-04-30"),
            "d1" to sameWeekAcrossNewYear,
            "d1" to sameLeapMonth,
        )) {
            val series = analyzeV2(source, history, listOf(1)).single()
            assertEquals(source, series.timeframe)
            assertEquals(source, history, series.points.map { it.bar })
        }
    }

    @Test
    fun reviewedBridgeReferencesRetainedCandlesForBreaksAndCrossesInBothDirections() {
        val start = LocalDate.of(2024, 1, 1)
        val flat = List(620) { i ->
            BarV2(start.plusDays(i.toLong()).toString(), 0, 10_000, 10_100, 9_900, 10_000, 100)
        }
        val rise = BarV2(start.plusDays(620).toString(), 0, 10_000, 12_100, 9_900, 12_000, 300)
        val fall = BarV2(start.plusDays(621).toString(), 0, 12_000, 12_100, 7_900, 8_000, 440)
        val bars = flat + rise + fall
        val reviewed = analyzeReviewedV1("d1", bars, periods).single()
        val points = reviewed.points
        assertEquals(600, points.size)
        assertEquals(bars[22], points.first().bar)
        assertEquals(listOf(rise, fall), points.takeLast(2).map { it.bar })

        val brief = requireNotNull(reviewed.brief)
        assertEquals(BiasV1.DOWN, brief.bias)
        assertEquals(RangePositionV1.BELOW, brief.position)
        assertEquals(12_100L, brief.upper)
        assertEquals(9_900L, brief.lower)
        assertEquals(51.25, brief.upperMovePct, 1e-10)
        assertEquals(23.75, brief.lowerMovePct, 1e-10)

        val last = points.lastIndex
        val ema21 = periods.indexOf(21)
        assertEquals(
            listOf(
                ObservationV1(last, ObservationKindV1.CROSS_DOWN, requireNotNull(points[last].ema[ema21])),
                ObservationV1(last, ObservationKindV1.BREAK_LOW, 9_900.0),
                ObservationV1(last, ObservationKindV1.VOLUME, 4.0),
                ObservationV1(last - 1, ObservationKindV1.CROSS_UP, requireNotNull(points[last - 1].ema[ema21])),
                ObservationV1(last - 1, ObservationKindV1.BREAK_HIGH, 10_100.0),
                ObservationV1(last - 1, ObservationKindV1.VOLUME, 3.0),
            ),
            brief.events,
        )
        assertNull(analyzeReviewedV1("d1", flat.take(49), periods).single().brief)
    }
}
