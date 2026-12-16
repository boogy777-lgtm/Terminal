package com.boogy777.terminal

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.json.JSONObject
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.RemoteSnapshotV1
import uniffi.terminal_ffi.OwnerBatchV1
import uniffi.terminal_ffi.OwnerFeedV1
import uniffi.terminal_ffi.OwnerUpdateV1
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
        assertEquals("2", headless.graphVersion)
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
        for (graph in listOf("1", "3")) {
            assertThrows(SnapshotV1Exception.UnsupportedVersion::class.java) {
                decodeSnapshotV1(text.replace("\"graph_version\":\"2\"", "\"graph_version\":\"$graph\"").encodeToByteArray())
            }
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
    fun ownerFeedReconstructsChangedSubsetAndNullableTransitionsBeforeConflation() {
        val initial = capturedSnapshot().copy(atr = null, rsi = 42.0)
        val firstWire = encodeSnapshotV1(initial)
        OwnerFeedV1().use { feed ->
            val reader = OwnerFeedReader()
            val full = feed.nextBatch(reader.cursor, firstWire)
            assertTrue(full.update is OwnerUpdateV1.Full)
            reader.accept(full)
            assertFalse(reader.resynced)
            assertEquals(decodeSnapshotV1(firstWire), reader.accept(feed.nextBatch(reader.cursor, firstWire)))
            assertEquals(OwnerUpdateV1.Unchanged, feed.nextBatch(reader.cursor, firstWire).update)

            val next = initial.copy(
                seq = initial.seq + 1uL, close = initial.close + 1,
                availableAt = initial.availableAt + 1, atr = 12.5, rsi = null,
                ema = initial.ema.mapIndexed { index, reading ->
                    if (index == 1) reading.copy(value = null, reason = SnapshotReadingReasonV1.WARMUP)
                    else reading
                },
            )
            val wire = encodeSnapshotV1(next)
            val batch = feed.nextBatch(reader.cursor, wire)
            val delta = batch.update as OwnerUpdateV1.Delta
            assertEquals(listOf(initial.ema[1].period), delta.ema.map { it.period })
            assertEquals(null, delta.ema.single().value)
            assertEquals(SnapshotReadingReasonV1.WARMUP, delta.ema.single().reason)
            assertEquals(12.5, delta.atr!!, 0.0)
            assertEquals(null, delta.rsi)
            assertEquals(decodeSnapshotV1(wire), reader.accept(batch))

            val restored = next.copy(
                seq = next.seq + 1uL, atr = null, rsi = 35.0,
                ema = next.ema.mapIndexed { index, reading ->
                    if (index == 1) initial.ema[1] else reading
                },
            )
            val restoredWire = encodeSnapshotV1(restored)
            val restoredBatch = feed.nextBatch(reader.cursor, restoredWire)
            assertEquals(listOf(initial.ema[1].period), (restoredBatch.update as OwnerUpdateV1.Delta).ema.map { it.period })
            assertEquals(decodeSnapshotV1(restoredWire), reader.accept(restoredBatch))
        }
    }

    @Test
    fun ownerFeedResetsForMissedCursorGapGenerationAndRejectsSameIdConflict() {
        val initial = capturedSnapshot()
        OwnerFeedV1().use { feed ->
            val reader = OwnerFeedReader()
            fun advance(snapshot: RemoteSnapshotV1): OwnerBatchV1 {
                val wire = encodeSnapshotV1(snapshot)
                val batch = feed.nextBatch(reader.cursor, wire)
                assertEquals(decodeSnapshotV1(wire), reader.accept(batch))
                return batch
            }
            val first = advance(initial)
            val gap = initial.copy(seq = initial.seq + 2uL)
            assertTrue(advance(gap).update is OwnerUpdateV1.Full)

            val changedGeneration = gap.copy(seq = gap.seq + 1uL, configRevision = gap.configRevision + 1uL)
            assertTrue(advance(changedGeneration).update is OwnerUpdateV1.Full)
            val changedBinding = changedGeneration.copy(
                seq = changedGeneration.seq + 1uL,
                binding = changedGeneration.binding.copy(instance = "other"),
            )
            assertTrue(advance(changedBinding).update is OwnerUpdateV1.Full)
            val changedQuality = changedBinding.copy(
                seq = changedBinding.seq + 1uL, quality = SnapshotQualityV1.RECONSTRUCTED,
            )
            assertTrue(advance(changedQuality).update is OwnerUpdateV1.Full)
            val changedPeriods = changedQuality.copy(
                seq = changedQuality.seq + 1uL, ema = changedQuality.ema.drop(1),
            )
            assertTrue(advance(changedPeriods).update is OwnerUpdateV1.Full)

            val missedWire = encodeSnapshotV1(changedPeriods.copy(seq = changedPeriods.seq + 1uL))
            val missed = feed.nextBatch(first.cursor, missedWire)
            assertTrue(missed.update is OwnerUpdateV1.Full)
            reader.accept(missed)
            assertTrue(reader.resynced)
            assertEquals(decodeSnapshotV1(missedWire), reader.accept(feed.nextBatch(reader.cursor, missedWire)))

            reader.reset()
            assertEquals(decodeSnapshotV1(missedWire), reader.snapshot)
            val reset = feed.nextBatch(reader.cursor, missedWire)
            assertTrue(reset.update is OwnerUpdateV1.Full)
            reader.accept(reset)
            assertTrue(reader.resynced)
            assertThrows(SnapshotV1Exception.Invalid::class.java) {
                feed.nextBatch(reader.cursor, encodeSnapshotV1(decodeSnapshotV1(missedWire).copy(close = initial.close + 10)))
            }
        }
    }

    @Test
    fun ownerFeedAlertsRequireCurrentCursorAndHandlesCloseIndependently() {
        val snapshot = capturedSnapshot()
        val wire = encodeSnapshotV1(snapshot)
        val id = JSONObject(wire.decodeToString()).getString("snapshot_id")
        val alerts = """{"version":1,"snapshot_id":"$id","more":false,"alerts":[]}""".encodeToByteArray()
        val firstFeed = OwnerFeedV1()
        try {
            val oldCursor = firstFeed.nextBatch(null, wire).cursor
            assertTrue(firstFeed.alerts(oldCursor, alerts).alerts.isEmpty())
            val newerWire = encodeSnapshotV1(snapshot.copy(seq = snapshot.seq + 1uL))
            val newCursor = firstFeed.nextBatch(oldCursor, newerWire).cursor
            assertNotEquals(oldCursor, newCursor)
            assertThrows(SnapshotV1Exception.Invalid::class.java) { firstFeed.alerts(oldCursor, alerts) }
            assertThrows(SnapshotV1Exception.Invalid::class.java) { firstFeed.alerts(newCursor, alerts) }
            firstFeed.close()
            firstFeed.close()
            assertThrows(IllegalStateException::class.java) { firstFeed.nextBatch(null, wire) }
            OwnerFeedV1().use { secondFeed ->
                val reply = secondFeed.nextBatch(oldCursor, wire)
                assertTrue(reply.update is OwnerUpdateV1.Full)
                assertNotEquals(oldCursor, reply.cursor)
                assertThrows(SnapshotV1Exception.Invalid::class.java) { secondFeed.alerts(oldCursor, alerts) }
            }
        } finally {
            firstFeed.close()
        }
    }

    @Test
    fun ownerReaderRejectsNonAdjacentDelta() {
        val snapshot = capturedSnapshot()
        OwnerFeedV1().use { feed ->
            val reader = OwnerFeedReader()
            reader.accept(feed.nextBatch(null, encodeSnapshotV1(snapshot)))
            val bad = OwnerBatchV1(
                reader.cursor!!,
                OwnerUpdateV1.Delta(
                    snapshot.seq + 2uL, snapshot.asOf, snapshot.availableAt, snapshot.close,
                    snapshot.atr, snapshot.rsi, emptyList(),
                ),
            )
            assertThrows(InvalidPublication::class.java) { reader.accept(bad) }
        }
    }

    @Test
    fun ownerReaderRejectsUnchangedWithDifferentCursorWithoutChangingState() {
        val wire = encodeSnapshotV1(capturedSnapshot())
        OwnerFeedV1().use { feed ->
            val reader = OwnerFeedReader()
            val full = feed.nextBatch(null, wire)
            reader.accept(full)
            val before = reader.snapshot
            val unchanged = feed.nextBatch(reader.cursor, wire)
            assertEquals(OwnerUpdateV1.Unchanged, unchanged.update)
            assertEquals(full.cursor, unchanged.cursor)
            assertThrows(InvalidPublication::class.java) {
                reader.accept(OwnerBatchV1(unchanged.cursor xor 1uL, OwnerUpdateV1.Unchanged))
            }
            assertEquals(full.cursor, reader.cursor)
            assertEquals(before, reader.snapshot)
            assertEquals(before, reader.accept(unchanged))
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
