package com.boogy777.terminal

import android.os.Bundle
import android.os.Debug
import android.os.SystemClock
import android.view.InputDevice
import android.view.MotionEvent
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.layout.onPlaced
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.SnapshotBindingV1
import uniffi.terminal_ffi.decodeWorkspaceV1

// AT-36, round 8: Android SDK 35 / Compose BOM 2024.12.01; ordinary instrumentation.
@RunWith(AndroidJUnit4::class)
class ChartLoadTest {
    @Test
    fun matchedLinkedChartProfile() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val workspace = instrumentation.context.assets.open("desktop-workspace.json")
            .use { decodeWorkspaceV1(it.readBytes()) }
        val widgets = workspace.tabs.first().widgets
        val fast = widgets.single { it.renderer == "candles.fast" }
        val slow = widgets.single { it.renderer == "candles.slow" }
        assertEquals(SnapshotBindingV1("demo", "main", "SBER", "fixture.daily.v1:1", "d1"), fast.binding)
        assertEquals(fast.binding, slow.binding)
        assertNotNull(fast.group)
        assertEquals(fast.group, slow.group)
        val (first, second) = runBlocking {
            withTimeout(TIMEOUT_MS) {
                val first = preview(fast, null) as WorkspacePreview.Chart
                first to (preview(slow, first.series) as WorkspacePreview.Chart)
            }
        }
        assertSame(first.series, second.series)
        assertEquals(setOf(9, 21, 50), first.overlays)
        assertEquals(setOf(100, 200), second.overlays)
        val points = first.series.points
        assertEquals(260, points.size)
        val close = points.last().bar.close
        assertEquals(867090L, close)

        val result = CompletableDeferred<Result<LongArray>>()
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { activity ->
                // Stop the stock market/demo jobs; the test uses only the fixed workspace preview.
                activity.viewModelStore.clear()
                val cursor = mutableIntStateOf(-1)
                val probe = DrawProbe()
                val overlays = listOf(first.overlays, second.overlays)
                activity.setContent {
                    TerminalTheme(Appearance.DARK) {
                        val selected = cursor.intValue
                        Column(Modifier.fillMaxSize()) {
                            overlays.forEachIndexed { pane, periods ->
                                val imageProbe = remember(pane, selected) {
                                    Modifier.drawWithContent {
                                        drawContent()
                                        probe.afterDraw(pane, selected)
                                    }
                                }
                                PriceChart(points, fast.binding.timeframe, periods, selected, first.series.brief,
                                    onInspect = { cursor.intValue = it },
                                    modifier = Modifier.weight(1f).fillMaxWidth()
                                        .onPlaced { probe.bounds[pane] = it.boundsInWindow() },
                                    imageModifier = imageProbe)
                            }
                        }
                        LaunchedEffect(Unit) {
                            result.complete(runCatching { measure(activity, probe, cursor, points.size) }
                                .onFailure { if (it is CancellationException) throw it })
                        }
                    }
                }
            }
            val samples = runBlocking { withTimeout(TIMEOUT_MS) { result.await().getOrThrow() } }
            val runtime = Runtime.getRuntime()
            val managed = runtime.totalMemory() - runtime.freeMemory()
            val native = Debug.getNativeHeapAllocatedSize()
            val profile = JSONObject()
                .put("samples_us", JSONArray().apply { samples.forEach { put(it) } })
                .put("bars", points.size).put("charts", 2).put("close", close)
                .put("peak_rss_bytes", peakRssBytes())
                .put("managed_bytes", managed).put("native_bytes", native)
                .put("frame_scope", "paired_ferrochart_image_draw_completion_monotonic")
                .put("peak_rss_scope", "process_lifetime_VmHWM")
                .put("heap_scope", "process_allocated_after_workload")
                .put("fixture", fast.binding.series).put("warmup_frames", WARMUP)
                .put("timeout_ms", TIMEOUT_MS)
            instrumentation.sendStatus(2, Bundle().apply { putString("chart_profile", profile.toString()) })
        }
    }

    private suspend fun measure(activity: MainActivity, probe: DrawProbe, cursor: MutableIntState, bars: Int): LongArray {
        probe.awaitDraw(-1)
        val minPx = 24 * activity.resources.displayMetrics.density
        check(probe.bounds.all { it.width >= minPx && it.height >= minPx }) { "Collapsed chart" }
        check(probe.bounds[0].bottom <= probe.bounds[1].top) { "Charts are not stacked" }
        probe.bounds.forEachIndexed { pane, bounds ->
            val previous = cursor.intValue
            val x = bounds.left + bounds.width * (if (pane == 0) .30f else .48f)
            val down = SystemClock.uptimeMillis()
            for (action in intArrayOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP)) {
                val event = MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, x, bounds.center.y, 0)
                try {
                    event.source = InputDevice.SOURCE_TOUCHSCREEN
                    activity.dispatchTouchEvent(event)
                } finally { event.recycle() }
            }
            val selected = cursor.intValue
            check(selected in 0 until bars && selected != previous) { "Touch on pane $pane did not select a new bar" }
            probe.awaitDraw(selected) // Both renderers must consume each real touch before timing.
        }
        cursor.intValue = -1
        probe.awaitDraw(-1)
        var previous = 0L
        return LongArray(31).also { samples ->
            repeat(WARMUP + samples.size + 1) { step ->
                // PriceChart's default window shows at least 32 bars. Keep the 24-bar sweep inside it.
                cursor.intValue = bars - 1 - step % 24
                val drawn = probe.awaitDraw(cursor.intValue)
                if (step > WARMUP) samples[step - WARMUP - 1] = (drawn - previous) / 1_000
                previous = drawn
            }
            check(samples.all { it > 0 }) { "Non-increasing draw completion timestamps" }
        }
    }

    private class DrawProbe {
        val bounds = Array(2) { Rect.Zero }
        private val drawn = IntArray(2) { Int.MIN_VALUE }
        private var completedAt = 0L
        fun afterDraw(pane: Int, cursor: Int) {
            if (drawn[pane] == cursor) return
            drawn[pane] = cursor
            if (drawn[1 - pane] == cursor) completedAt = System.nanoTime()
        }
        suspend fun awaitDraw(cursor: Int): Long {
            // ActivityScenario installs no test clock. Keep all time between completed pairs,
            // including refreshes on which the requested change has not reached both charts.
            while (drawn.any { it != cursor }) withFrameNanos { }
            return completedAt
        }
    }

    private fun peakRssBytes(): Long = File("/proc/self/status").useLines { lines ->
        val highWater = lines.first { it.startsWith("VmHWM:") }
        highWater.substringAfter(':').trim().removeSuffix("kB").trim().toLong() * 1_024
    }

    private companion object {
        const val WARMUP = 8
        const val TIMEOUT_MS = 10_000L
    }
}
