package com.boogy777.terminal

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.RemoteSnapshotV1
import uniffi.terminal_ffi.ReviewFacadeV1
import uniffi.terminal_ffi.ReviewJobV1
import uniffi.terminal_ffi.ReviewSubscriptionErrorV1
import uniffi.terminal_ffi.ReviewSubscriptionV1
import uniffi.terminal_ffi.ReviewUpdateV1
import uniffi.terminal_ffi.SnapshotBindingV1
import uniffi.terminal_ffi.SnapshotQualityV1
import uniffi.terminal_ffi.SnapshotReadingReasonV1
import uniffi.terminal_ffi.SnapshotReadingV1
import uniffi.terminal_ffi.SnapshotV1Exception
import uniffi.terminal_ffi.decodeSnapshotV1
import uniffi.terminal_ffi.encodeSnapshotV1
import uniffi.terminal_ffi.parityFixtureV1

// Round 8, UniFFI 0.29.4 / AT-35 / AT-41 / AT-81: gradlew connectedDebugAndroidTest
@RunWith(AndroidJUnit4::class)
class SnapshotTest {
    @Test
    fun capturedHeadlessSnapshotMatchesEmbeddedRustReplay() {
        val headless = capturedSnapshot()
        val embedded = parityFixtureV1().single()
        val latest = embedded.points.last()

        assertEquals(
            SnapshotBindingV1("demo", "main", "SBER", "fixture.daily.v1:1", embedded.timeframe),
            headless.binding,
        )
        assertEquals(1.toUShort(), headless.protocolVersion)
        assertEquals("1", headless.graphVersion)
        assertEquals(4.toUByte(), headless.priceScale)
        assertEquals(SnapshotQualityV1.DEMO, headless.quality)
        assertEquals(260uL, headless.seq)
        assertEquals(1uL, headless.configRevision)
        assertEquals(1_726_531_200L, headless.availableAt)

        assertEquals(latest.bar.date, headless.asOf)
        assertEquals(latest.bar.close, headless.close)
        assertEquals(listOf(9, 21, 50, 100, 200), headless.ema.map { it.period })
        assertEquals(latest.ema.map { it?.toBits() }, headless.ema.map { it.value?.toBits() })
        assertTrue(headless.ema.all { it.reason == null })
    }

    @Test
    fun nativeCodecRoundTripsIntegerBoundsAndRejectsUnsupportedWire() {
        val large = capturedSnapshot().copy(
            seq = ULong.MAX_VALUE,
            configRevision = 9_007_199_254_740_993uL,
            availableAt = Long.MIN_VALUE,
            close = Long.MAX_VALUE,
            quality = SnapshotQualityV1.RECONSTRUCTED,
            ema = listOf(
                SnapshotReadingV1(9, 99.25, null),
                SnapshotReadingV1(200, null, SnapshotReadingReasonV1.WARMUP),
            ),
        )
        val wire = encodeSnapshotV1(large)
        assertEquals(large, decodeSnapshotV1(wire))
        val inverse = large.copy(
            seq = large.configRevision,
            configRevision = ULong.MAX_VALUE,
            availableAt = Long.MAX_VALUE,
        )
        assertEquals(inverse, decodeSnapshotV1(encodeSnapshotV1(inverse)))

        val text = wire.decodeToString()
        assertTrue(text.contains("\"seq\":\"18446744073709551615\""))
        assertTrue(text.contains("\"config_revision\":\"9007199254740993\""))
        assertTrue(text.contains("\"available_at\":\"-9223372036854775808\""))
        assertTrue(text.contains("\"close\":\"9223372036854775807\""))
        assertTrue(text.contains("\"reason\":\"WARMUP\""))
        assertThrows(SnapshotV1Exception.UnsupportedVersion::class.java) {
            decodeSnapshotV1(text.replace("\"version\":1", "\"version\":2").encodeToByteArray())
        }
        for ((key, valid, overflow) in listOf(
            Triple("seq", "18446744073709551615", "18446744073709551616"),
            Triple("close", "9223372036854775807", "9223372036854775808"),
            Triple("available_at", "-9223372036854775808", "-9223372036854775809"),
        )) {
            val malformed = text.replace("\"$key\":\"$valid\"", "\"$key\":\"$overflow\"")
            val error = assertThrows(SnapshotV1Exception.Invalid::class.java) {
                decodeSnapshotV1(malformed.encodeToByteArray())
            }
            assertEquals("number", error.field)
        }
    }

    @Test
    fun slowConsumerAndOneHundredDisposalsLeaveNativeCapacityAvailable() = runBlocking<Unit> {
        val bars = parityFixtureV1().single().points.map { it.bar }
        val periods = listOf(9, 21, 50, 100, 200)
        ReviewFacadeV1().use { facade ->
            val limits = facade.limits()
            assertEquals(2u, limits.maxWorkers)
            assertEquals(8u, limits.maxQueuedJobs)
            assertEquals(16u, limits.maxSubscriptions)
            assertEquals(3u, limits.maxSeriesPerBatch)
            facade.subscribe().use { slow ->
                val old = slow.submit(0uL, "h1", bars, periods)
                var latest = old
                repeat(100) { index ->
                    latest = slow.submit((index + 1).toULong(), "h1", bars, periods)
                }
                val stale = slow.nextBatch(old, 1u)
                assertEquals(ReviewUpdateV1.Superseded, stale.update)
                assertEquals(latest, stale.job)
                val frames = listOf("h1", "h4", "h12")
                for ((index, frame) in frames.withIndex()) {
                    val batch = readBatch(slow, latest)
                    assertEquals(frame, batch.series.single().timeframe)
                    assertEquals(index < frames.lastIndex, batch.hasMore)
                }
                assertEquals(ReviewUpdateV1.Consumed, slow.nextBatch(latest, 1u).update)
            }
            repeat(100) { index ->
                facade.subscribe().use { subscription ->
                    if (index % 2 == 0) {
                        subscription.submit(index.toULong(), "h1", bars, periods)
                        subscription.stop()
                        subscription.stop()
                    }
                    // Idle handles exercise implicit stop without racing a worker's transient borrow.
                }
            }
            val handles = mutableListOf<ReviewSubscriptionV1>()
            try {
                repeat(limits.maxSubscriptions.toInt()) { handles.add(facade.subscribe()) }
                assertThrows(ReviewSubscriptionErrorV1.TooManySubscriptions::class.java) {
                    facade.subscribe().close()
                }
            } finally {
                handles.forEach { it.close() }
            }
        }
    }

    private fun capturedSnapshot(): RemoteSnapshotV1 =
        InstrumentationRegistry.getInstrumentation().context.assets
            .open("daemon-demo.json").use { decodeSnapshotV1(it.readBytes()) }

    private suspend fun readBatch(
        subscription: ReviewSubscriptionV1,
        job: ReviewJobV1,
    ): ReviewUpdateV1.Batch = withTimeout(5_000) {
        var reply = subscription.nextBatch(job, 1u)
        while (reply.update == ReviewUpdateV1.Pending || reply.update == ReviewUpdateV1.Running) {
            delay(10)
            reply = subscription.nextBatch(job, 1u)
        }
        assertEquals(job, reply.job)
        reply.update as? ReviewUpdateV1.Batch ?: error("Expected a native batch, got ${reply.update}")
    }
}
