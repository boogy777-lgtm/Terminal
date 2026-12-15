package com.boogy777.terminal

import android.os.Looper
import androidx.test.ext.junit.runners.AndroidJUnit4
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.LoadClassV1
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.loadUsageV1
import java.time.LocalDate

@RunWith(AndroidJUnit4::class)
class LoadAdmissionTest {
    private suspend fun awaitCondition(condition: () -> Boolean) = withTimeout(10_000) {
        while (!condition()) delay(10)
    }

    @Test
    fun selectedProgressesWithOptionalHolderAndQueuedCancellationRetires() = runBlocking {
        val optionalEntered = CompletableDeferred<Unit>()
        val releaseOptional = CompletableDeferred<Unit>()
        val selectedEntered = CompletableDeferred<Unit>()
        val releaseSelected = CompletableDeferred<Unit>()
        val baseline = loadUsageV1()
        val optional = async {
            NativeLoads.run(LoadClassV1.BACKGROUND, "test-optional") {
                assertFalse(Looper.myLooper() == Looper.getMainLooper())
                optionalEntered.complete(Unit)
                releaseOptional.await()
            }
        }
        try {
            withTimeout(10_000) { optionalEntered.await() }
            val selected = async {
                NativeLoads.run(LoadClassV1.SELECTED, "test-selected") {
                    selectedEntered.complete(Unit)
                    releaseSelected.await()
                    "ready"
                }
            }
            try {
                withTimeout(10_000) { selectedEntered.await() }
                val entered = CompletableDeferred<Unit>()
                val queued = async {
                    NativeLoads.run(LoadClassV1.STUDY, "test-cancelled-study") { entered.complete(Unit) }
                }
                try {
                    awaitCondition { loadUsageV1().queued > baseline.queued }
                    assertFalse(entered.isCompleted)
                    queued.cancelAndJoin()
                    awaitCondition { loadUsageV1().queued == baseline.queued }
                    assertFalse(entered.isCompleted)
                } finally {
                    queued.cancelAndJoin()
                }
                releaseSelected.complete(Unit)
                assertEquals("ready", withTimeout(10_000) { selected.await() })
                // The optional holder is still alive after useful selected data is ready.
                assertFalse(optional.isCompleted)
            } finally {
                releaseSelected.complete(Unit)
                selected.cancelAndJoin()
            }
        } finally {
            releaseOptional.complete(Unit)
            optional.cancelAndJoin()
        }
        awaitCondition { loadUsageV1().active <= baseline.active && loadUsageV1().queued <= baseline.queued }
    }

    @Test
    fun cancellationOfAnAdmittedScopeDoesNotPublishAndReleasesCapacity() = runBlocking {
        val baseline = loadUsageV1()
        val entered = CompletableDeferred<Unit>()
        val never = CompletableDeferred<Unit>()
        var afterWait = false
        val worker = async {
            NativeLoads.run(LoadClassV1.POSITIONS, "test-positions") {
                entered.complete(Unit)
                never.await()
                afterWait = true
            }
        }
        try {
            withTimeout(10_000) { entered.await() }
            assertTrue(loadUsageV1().active > baseline.active)
            worker.cancelAndJoin()
            assertFalse(afterWait)
            awaitCondition { loadUsageV1().active <= baseline.active }
            assertEquals(7, NativeLoads.run(LoadClassV1.SELECTED, "test-next") { 7 })
        } finally {
            worker.cancelAndJoin()
        }
    }

    @Test
    fun admittedReviewUsesTheScopeAndAllowsNullableResults() = runBlocking {
        val baseline = loadUsageV1()
        val bars = (0 until 120).map {
            BarV2(LocalDate.of(2025, 1, 1).plusDays(it.toLong()).toString(), 0, 100, 110, 90, 105, 10)
        }
        val reviewed = NativeLoads.run(LoadClassV1.SELECTED, "test-review") {
            ReviewBridge.review("d1", bars, periods)
        }
        assertTrue(reviewed.any { it.timeframe == "d1" && it.points.isNotEmpty() })
        val nullable = NativeLoads.run<String?>(LoadClassV1.SAVE, "test-nullable") { null }
        assertEquals(null, nullable)
        awaitCondition { loadUsageV1().active <= baseline.active }
    }
}
