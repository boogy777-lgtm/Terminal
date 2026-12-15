package com.boogy777.terminal

import androidx.test.ext.junit.runners.AndroidJUnit4
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.BiasV1.MIXED
import uniffi.terminal_ffi.BriefV1
import uniffi.terminal_ffi.ObservationKindV1.*
import uniffi.terminal_ffi.ObservationV1
import uniffi.terminal_ffi.RangePositionV1.INSIDE
import uniffi.terminal_ffi.ReviewFacadeV1
import uniffi.terminal_ffi.ReviewSubscriptionV1
import uniffi.terminal_ffi.ReviewUpdateV1
import uniffi.terminal_ffi.parityFixtureV1

// Round 8, UniFFI 0.29.4 / AT-38 / AT-81: gradlew connectedDebugAndroidTest
@RunWith(AndroidJUnit4::class)
class SubscriptionTest {
    @Test
    fun packagedRustFixtureMatchesExactValuesAndTheRepositoryBridge() = runBlocking<Unit> {
        val expected = parityFixtureV1()
        val series = expected.single()
        assertEquals("d1", series.timeframe)
        assertEquals(260, series.points.size)
        assertEquals(
            BarV2("2024-01-01", 0, 1_010_000, 1_013_149, 1_008_900, 1_011_849, 198_006),
            series.points.first().bar,
        )
        val last = series.points.last()
        assertEquals(BarV2("2024-09-16", 0, 858_725, 868_390, 857_625, 867_090, 31_269), last.bar)
        assertEquals(
            listOf(
                4695632688084089845L, 4695622429900994089L, 4695646298120480239L,
                4695770589308397553L, 4696058231237553313L,
            ),
            last.ema.map { it?.toBits() },
        )
        assertEquals(4606949299927926088L, requireNotNull(last.changePct).toBits())
        assertEquals(
            BriefV1(
                MIXED, 870_057, 835_427, INSIDE,
                listOf(
                    ObservationV1(258, CROSS_UP, 857738.1901676767),
                    ObservationV1(256, CROSS_DOWN, 858303.1601028887),
                    ObservationV1(254, VOLUME, 1.5148800282187214),
                    ObservationV1(252, BREAK_HIGH, 865795.0),
                    ObservationV1(252, VOLUME, 1.9545735915468778),
                    ObservationV1(251, CROSS_UP, 856282.8156473031),
                    ObservationV1(250, CROSS_DOWN, 855694.3972120334),
                    ObservationV1(245, CROSS_UP, 854541.2046139518),
                    ObservationV1(242, VOLUME, 1.6176809087284991),
                    ObservationV1(241, BREAK_LOW, 843945.0),
                ),
                0.34217901255924993, -3.6516393915279846,
            ),
            series.brief,
        )
        val replay = withTimeout(5_000) {
            withContext(Dispatchers.Main.immediate) {
                ReviewBridge.review("d1", series.points.map { it.bar }, listOf(9, 21, 50, 100, 200))
            }
        }
        assertEquals(expected, replay)
    }

    @Test
    fun nativeStopAndWrapperCloseReleaseCapacityAndAreIdempotent() {
        ReviewFacadeV1().use { facade ->
            val limit = facade.limits().maxSubscriptions.toInt()
            val stopped = facade.subscribe()
            try {
                val job = stopped.submit(1uL, "d1", emptyList(), listOf(21, 50))
                stopped.cancel(job)
                stopped.cancel(job)
                assertEquals(ReviewUpdateV1.Cancelled, stopped.nextBatch(job, 1u).update)
                stopped.stop()
                stopped.stop()
                assertEquals(ReviewUpdateV1.Stopped, stopped.nextBatch(job, 1u).update)
            } finally {
                stopped.close()
                stopped.close()
            }

            val handles = mutableListOf<ReviewSubscriptionV1>()
            try {
                repeat(limit) { handles.add(facade.subscribe()) }
                handles.removeAt(handles.lastIndex).close() // Implicit Rust stop, no JNI stop call.
                handles.add(facade.subscribe())
            } finally {
                handles.forEach { it.close() }
            }
        }
    }
}
