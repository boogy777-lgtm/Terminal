package com.boogy777.terminal

import java.io.IOException
import java.time.Instant
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.terminal_ffi.BarV2

class MarketDataTest {
    private val from = LocalDate.parse("2025-12-01")
    private val till = LocalDate.parse("2025-12-07")
    private val window = from..till

    @Test
    fun normalizesAndOrdersMultipleMinutesPerDateAcrossShortPages() = runBlocking {
        val offsets = mutableListOf<Int>()
        val duplicate = row("2025-12-02", time = "10:02:00")
        val bars = loadMoexBars(CandleSource.M1, window) { start ->
            offsets += start
            when (start) {
                0 -> page(
                    duplicate,
                    row("2025-11-30"),
                    row("2025-12-01", time = "23:59:00", volume = "3000000001", close = "1.25015e2"),
                )
                3 -> page(duplicate)
                4 -> page(row("2025-12-02", time = "10:01:00"), row("2025-12-08"))
                6 -> page()
                else -> error("Unexpected offset $start")
            }
        }
        assertEquals(listOf(0, 3, 4, 6), offsets)
        assertEquals(listOf("2025-12-01" to 1439, "2025-12-02" to 601, "2025-12-02" to 602),
            bars.map { it.date to it.minute })
        assertEquals(BarV2("2025-12-01", 1439, 1_230_001L, 1_260_000L, 1_220_000L, 1_250_150L, 3_000_000_001L),
            bars.first())
    }

    @Test
    fun rejectsInvalidPrecisionAndConflictingDuplicates() {
        val invalid = listOf(
            row("2025-12-01", close = "125.12345"),
            row("2025-12-01", close = "125.123400000000000001"),
            row("2025-12-01", volume = "1.5"),
            row("2025-12-01", volume = "9223372036854775808"),
        )
        for (candle in invalid) {
            assertThrows(ArithmeticException::class.java) {
                runBlocking { loadMoexBars(CandleSource.D1, window) { page(candle) } }
            }
        }
        assertThrows(IllegalArgumentException::class.java) {
            runBlocking {
                loadMoexBars(CandleSource.M1, window) { start ->
                    page(row("2025-12-01", "10:01:00", close = if (start == 0) "125" else "124"))
                }
            }
        }
    }

    @Test
    fun checksNativeIntradayAlignmentWithoutRounding() {
        val bars = runBlocking {
            loadMoexBars(CandleSource.H1, window) { start ->
                if (start == 0) page(row("2025-12-01", "11:00:00"), row("2025-12-01", "10:00:00")) else page()
            }
        }
        assertEquals(listOf(600, 660), bars.map { it.minute })
        for ((source, time) in listOf(CandleSource.H1 to "10:01:00", CandleSource.M1 to "10:01:01")) {
            assertThrows(IllegalArgumentException::class.java) {
                runBlocking { loadMoexBars(source, window) { page(row("2025-12-01", time)) } }
            }
        }
    }

    @Test
    fun doesNotReturnPartialHistoryWhenPagingFailsOrNeverFinishes() {
        val requests = mutableListOf<Int>()
        val error = assertThrows(IOException::class.java) {
            runBlocking {
                loadMoexBars(CandleSource.M1, window) { start ->
                    if (start == 0) page(row("2025-12-01")) else throw IOException("second page failed")
                }
            }
        }
        assertEquals("second page failed", error.message)
        assertThrows(IOException::class.java) {
            runBlocking {
                loadMoexBars(CandleSource.M1, window) { start ->
                    requests += start
                    page(row("2025-12-01")) // Server ignores start.
                }
            }
        }
        assertEquals((0 until 40).toList(), requests)
    }

    @Test
    fun acceptsTheDistinctRowLimitOnlyWhenTheHistoryIsExhausted() {
        val formatter = DateTimeFormatter.ofPattern("uuuu-MM-dd HH:mm:ss")
        val first = from.atStartOfDay()
        val requests = mutableListOf<Int>()
        fun history(count: Int) = runBlocking {
            loadMoexBars(CandleSource.M1, from..from.plusDays(12)) { start ->
                requests += start
                val batch = (start until minOf(start + 500, count)).map { offset ->
                    val begin = first.plusMinutes(offset.toLong()).format(formatter)
                    row(begin.substringBefore(' '), begin.substringAfter(' '))
                }
                page(*batch.toTypedArray())
            }
        }
        assertEquals(16_384, history(16_384).size)
        assertEquals((0..16_000 step 500).toList() + 16_384, requests)
        assertThrows(IOException::class.java) { history(16_385) }
    }

    @Test
    fun cancellationIsNotConvertedToPartialData() = runBlocking {
        val requests = mutableListOf<Int>()
        val running = launch(start = CoroutineStart.UNDISPATCHED) {
            loadMoexBars(CandleSource.M1, window) { start ->
                requests += start
                currentCoroutineContext().cancel()
                page(row("2025-12-01"))
            }
            error("Cancelled load returned")
        }
        running.join()
        assertTrue(running.isCancelled)
        assertEquals(listOf(0), requests)
    }

    @Test
    fun cutsOffCurrentMoscowDayRegardlessOfUtcDate() {
        assertEquals(LocalDate.parse("2025-12-01"), lastCompletedMoscowDay(Instant.parse("2025-12-02T20:59:59Z")))
        assertEquals(LocalDate.parse("2025-12-02"), lastCompletedMoscowDay(Instant.parse("2025-12-02T21:00:00Z")))
    }

    @Test
    fun nativeIntervalsAndCompletedWindowsFollowMoscowCalendarBoundaries() {
        val before = lastCompletedMoscowDay(Instant.parse("2025-11-30T20:59:59Z"))
        val after = lastCompletedMoscowDay(Instant.parse("2025-11-30T21:00:00Z"))
        val december = LocalDate.parse("2025-12-01")
        assertEquals(december.minusDays(1), after)
        assertEquals(mapOf("d1" to 24, "w1" to 7, "mo1" to 31, "h1" to 60, "m1" to 1),
            CandleSource.entries.associate { it.key to CandleSource.fromKey(it.key).interval })
        assertThrows(IllegalArgumentException::class.java) { CandleSource.fromKey("h12") }
        assertEquals(after.minusDays(499)..after, CandleSource.D1.window(after))
        assertEquals(after.minusDays(184)..after, CandleSource.H1.window(after))
        assertEquals(after.minusDays(9)..after, CandleSource.M1.window(after))
        assertEquals(december.minusWeeks(521)..december.minusDays(8), CandleSource.W1.window(before))
        assertEquals(december.minusWeeks(520)..after, CandleSource.W1.window(after))
        assertEquals(LocalDate.parse("2025-10-31"), CandleSource.MO1.window(before).endInclusive)
        assertEquals(LocalDate.parse("2000-12-01")..after, CandleSource.MO1.window(after))
    }

    @Test
    fun completedCoarseRowsUseMidnightAndExcludeTheInProgressPeriod() = runBlocking {
        for ((source, date) in mapOf(CandleSource.D1 to "2025-12-02", CandleSource.W1 to "2025-11-24",
            CandleSource.MO1 to "2025-11-01")) {
            val excluded = if (source == CandleSource.D1) "2025-12-03" else "2025-12-01"
            val bars = loadMoexBars(source, source.window(LocalDate.parse("2025-12-02"))) { start ->
                if (start == 0) page(row(date, "10:00:00"), row(excluded)) else page()
            }
            assertEquals(listOf(date to 0), bars.map { it.date to it.minute })
        }
    }

    @Test
    fun dailyDemoIsStableAcrossWeekendAndRollsForwardWithoutRewritingHistory() = runBlocking {
        val instrument = instruments.first()
        val bars = demoBars(instrument, CandleSource.D1, till)
        assertEquals("SBER", instrument.ticker)
        assertEquals(360, bars.size)
        assertEquals(BarV2("2025-12-05", 0, 2_973_700L, 3_023_600L, 2_956_800L, 3_009_900L, 3_027_180L),
            bars.last())
        assertEquals(bars, demoBars(instrument, CandleSource.D1, till.minusDays(1)))
        assertEquals(bars.drop(1), demoBars(instrument, CandleSource.D1, till.plusDays(1)).dropLast(1))
        assertTrue(bars.zipWithNext().all { (left, right) -> left.date < right.date })
        assertTrue(bars.all { LocalDate.parse(it.date).dayOfWeek.value <= 5 && it.minute == 0 && valid(it) })
        assertTrue(bars.any { it.close > it.open } && bars.any { it.close < it.open })
    }

    @Test
    fun coarseDemoProvidesCompletedEmaWarmupWithoutRewritingPeriods() = runBlocking {
        val instrument = instruments.first()
        val weekly = demoBars(instrument, CandleSource.W1, till)
        val monthly = demoBars(instrument, CandleSource.MO1, till)
        assertEquals("2025-12-01", weekly.last().date)
        assertEquals("2025-11-01", monthly.last().date)
        for (bars in listOf(weekly, monthly)) {
            assertTrue(bars.size in 220..16_384)
            assertTrue(bars.all { it.minute == 0 && valid(it) })
        }
        assertTrue(weekly.zipWithNext().all { (left, right) ->
            LocalDate.parse(left.date).plusWeeks(1).toString() == right.date
        })
        assertTrue(monthly.zipWithNext().all { (left, right) ->
            LocalDate.parse(left.date).plusMonths(1).toString() == right.date
        })
        assertEquals(weekly.drop(1), demoBars(instrument, CandleSource.W1, till.plusWeeks(1)).dropLast(1))
        assertEquals(monthly.drop(1), demoBars(instrument, CandleSource.MO1, till.plusMonths(1)).dropLast(1))
    }

    @Test
    fun intradayDemoUsesClockAlignedBarsAndWarmsDerivedFrames() = runBlocking {
        val instrument = instruments.first()
        val daily = demoBars(instrument, CandleSource.D1, till).last()
        for ((source, step, bucket) in listOf(Triple(CandleSource.H1, 60, 720), Triple(CandleSource.M1, 1, 30))) {
            val bars = demoBars(instrument, source, till)
            assertTrue(bars.size in 220..16_384)
            assertEquals(daily.date, bars.last().date)
            val byDate = bars.groupBy { it.date }
            for ((date, day) in byDate) {
                assertTrue(LocalDate.parse(date).dayOfWeek.value <= 5)
                assertTrue(day.all { it.minute in 0..1439 && it.minute % step == 0 && valid(it) })
                assertTrue(day.zipWithNext().all { (left, right) ->
                    right.minute - left.minute == step && left.close == right.open
                })
            }
            assertEquals(daily.open, byDate.getValue(daily.date).first().open)
            assertEquals(daily.close, bars.last().close)
            assertTrue(byDate.getValue(daily.date).map { it.close }.distinct().size > 3)
            val completeBuckets = bars.groupingBy { it.date to (it.minute / bucket) }.eachCount().values
                .count { it == bucket / step }
            assertTrue(completeBuckets >= 220)
            val rolled = demoBars(instrument, source, till.plusDays(1))
            assertEquals(bars.filter { it.date >= rolled.first().date }, rolled.filter { it.date <= daily.date })
        }
    }

    private fun valid(bar: BarV2) = bar.volume > 0 && bar.low in 1L..minOf(bar.open, bar.close) &&
        bar.high >= maxOf(bar.open, bar.close)

    private fun row(date: String, time: String = "00:00:00", volume: String = "12", close: String = "125") =
        """[$volume,"$date $time",126,$close,122,123.0001]"""

    private fun page(vararg rows: String) =
        """{"candles":{"columns":["volume","begin","high","close","low","open"],"data":[${rows.joinToString()}]}}"""
}
