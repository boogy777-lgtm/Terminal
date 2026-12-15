package com.boogy777.terminal

import android.os.Debug
import android.os.SystemClock
import android.util.Log
import androidx.test.ext.junit.runners.AndroidJUnit4
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.ReviewFacadeV1
import uniffi.terminal_ffi.ReviewJobV1
import uniffi.terminal_ffi.ReviewSubscriptionErrorV1
import uniffi.terminal_ffi.ReviewSubscriptionV1
import uniffi.terminal_ffi.ReviewUpdateV1
import uniffi.terminal_ffi.parityFixtureV1

// ENG-10: gradlew connectedDebugAndroidTest -Pandroid.testInstrumentationRunnerArguments.class=com.boogy777.terminal.ReviewRetentionTest
@RunWith(AndroidJUnit4::class)
class ReviewRetentionTest {
    @Test
    fun freshQueriesDrainAndReleaseAtCapacityWhileMainRemainsResponsive() = runBlocking<Unit> {
        val bars = parityFixtureV1().single().points.map { it.bar }
        val periods = listOf(9, 21, 50, 100, 200)
        val firstBatchTimes = mutableListOf<Long>()
        val queryMillis = mutableListOf<Long>()
        val mainMillis = mutableListOf<Long>()
        val heapSamples = mutableListOf<String>()
        var points = 0
        var batches = 0
        var releaseNanos = 0L
        heapSamples += heapSample("before")

        ReviewFacadeV1().use { facade ->
            val limit = facade.limits().maxSubscriptions.toInt()
            val held = mutableListOf<ReviewSubscriptionV1>()
            try {
                repeat(limit - 1) { held += facade.subscribe() }
                facade.subscribe().use { active ->
                    val job = active.submit(0uL, "h1", bars, periods)
                    try {
                        assertTrue(readBatch(active, job).hasMore)
                        assertThrows(ReviewSubscriptionErrorV1.TooManySubscriptions::class.java) {
                            facade.subscribe().close()
                        }
                        val releaseStart = SystemClock.elapsedRealtimeNanos()
                        active.cancel(job)
                        assertEquals(ReviewUpdateV1.Cancelled, active.nextBatch(job, 1u).update)
                        active.stop()
                        releaseNanos = SystemClock.elapsedRealtimeNanos() - releaseStart
                    } finally {
                        active.stop()
                    }
                    facade.subscribe().use { replacement -> replacement.stop() }
                }
            } finally {
                held.forEach { it.stop(); it.close() }
            }

            repeat(8) { index ->
                val start = SystemClock.elapsedRealtimeNanos()
                facade.subscribe().use { subscription ->
                    val job = subscription.submit((index + 1).toULong(), "h1", bars, periods)
                    try {
                        for ((batchIndex, frame) in listOf("h1", "h4", "h12").withIndex()) {
                            val batch = readBatch(subscription, job)
                            if (batchIndex == 0) firstBatchTimes += SystemClock.elapsedRealtimeNanos()
                            assertEquals(frame, batch.series.single().timeframe)
                            assertEquals(batchIndex < 2, batch.hasMore)
                            points += batch.series.single().points.size
                            batches++
                            if (batchIndex == 0) {
                                // The native snapshot still holds the other two series.
                                val mainStart = SystemClock.elapsedRealtimeNanos()
                                withTimeout(DEADLINE_MS) { withContext(Dispatchers.Main) { } }
                                mainMillis += (SystemClock.elapsedRealtimeNanos() - mainStart) / 1_000_000
                            }
                        }
                        assertEquals(ReviewUpdateV1.Consumed, subscription.nextBatch(job, 1u).update)
                    } finally {
                        subscription.cancel(job)
                        subscription.stop()
                    }
                }
                queryMillis += (SystemClock.elapsedRealtimeNanos() - start) / 1_000_000
                heapSamples += heapSample("query${index + 1}")
            }
        }

        val firstSpanMs = (firstBatchTimes.last() - firstBatchTimes.first()) / 1_000_000.0
        assertEquals(24, batches)
        assertTrue(points > 0)
        assertTrue(firstSpanMs > 0)
        Log.i(TAG, "data: input_bars=${bars.size} periods=${periods.size} queries=8 batches=$batches points=$points")
        Log.i(TAG, "timing_ms: query=$queryMillis main_dispatch=$mainMillis cancel_verify_stop=${releaseNanos / 1_000_000.0} first_batch_span=$firstSpanMs first_batch_per_second=${7000.0 / firstSpanMs}")
        // Heap and PSS are process-wide observations, not live DTO sizes or GC guarantees.
        Log.i(TAG, "memory_bytes (managed_used,native_allocated,process_pss): $heapSamples")
    }

    private suspend fun readBatch(
        subscription: ReviewSubscriptionV1,
        job: ReviewJobV1,
    ): ReviewUpdateV1.Batch = withTimeout(DEADLINE_MS) {
        var reply = subscription.nextBatch(job, 1u)
        while (reply.update == ReviewUpdateV1.Pending || reply.update == ReviewUpdateV1.Running) {
            delay(10)
            reply = subscription.nextBatch(job, 1u)
        }
        assertEquals(job, reply.job)
        reply.update as? ReviewUpdateV1.Batch ?: error("Expected a native batch, got ${reply.update}")
    }

    private fun heapSample(label: String): String {
        val runtime = Runtime.getRuntime()
        val memory = Debug.MemoryInfo()
        Debug.getMemoryInfo(memory)
        return "$label=${runtime.totalMemory() - runtime.freeMemory()},${Debug.getNativeHeapAllocatedSize()},${memory.totalPss * 1024L}"
    }

    private companion object {
        const val TAG = "ReviewRetention"
        const val DEADLINE_MS = 10_000L
    }
}
