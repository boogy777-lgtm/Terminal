package com.boogy777.terminal

import android.os.Bundle
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.unit.dp
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.PointV2
import uniffi.terminal_ffi.decodeWorkspaceV1

// NFR-02, round 8: Android SDK 35 / Compose BOM 2024.12.01; ordinary instrumentation.
@RunWith(AndroidJUnit4::class)
class ReadySnapshotTest {
    @Test
    fun readySnapshotPaint() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val workspace = instrumentation.context.assets.open("desktop-workspace.json")
            .use { decodeWorkspaceV1(it.readBytes()) }
        val comparison = workspace.tabs.single { tab ->
            tab.widgets.any { it.renderer == "candles.slow" && it.group == null }
        }
        val fast = comparison.widgets.single { it.renderer == "candles.fast" }
        val slow = comparison.widgets.single { it.renderer == "candles.slow" }
        check(fast.binding.instrument == "SBER" && slow.binding.instrument == "GAZP")
        val (sber, gazp) = runBlocking {
            withTimeout(TIMEOUT_MS) {
                ReadySeries(preview(fast, null) as WorkspacePreview.Chart) to
                    ReadySeries(preview(slow, null) as WorkspacePreview.Chart)
            }
        }
        check(sber.timeframe == "d1" && gazp.timeframe == "d1")
        check(sber.points.size == 260 && sber.points.last().bar.close == 867_090L)
        check(gazp.points.size == 260 && gazp.points.last().bar.close == 940_522L)

        val initial = DrawPair(0, sber, gazp)
        val selection = mutableStateOf(initial)
        val samples = LongArray(SAMPLES)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { activity ->
                // Stop the stock market/demo jobs as in ChartLoadTest.
                activity.viewModelStore.clear()
                initial.start()
                activity.setContent {
                    TerminalTheme(Appearance.DARK) {
                        val pair = selection.value
                        Column(Modifier.fillMaxSize()) {
                            ProbedChart(pair.main, sber.overlays, pair, isMain = true,
                                modifier = Modifier.weight(1f).fillMaxWidth())
                            ProbedChart(gazp, gazp.overlays, pair, isMain = false,
                                modifier = Modifier.weight(1f).fillMaxWidth())
                        }
                    }
                }
            }
            initial.awaitMicros() // Establish the SBER / pinned GAZP pair before any switch.
            repeat(WARMUP + samples.size) { step ->
                val next = DrawPair(step + 1, if (step % 2 == 0) gazp else sber, gazp)
                instrumentation.runOnMainSync {
                    next.start()
                    selection.value = next
                }
                // Neither main-thread dispatch nor this test-thread wake-up is timed.
                val elapsed = next.awaitMicros()
                if (step >= WARMUP) samples[step - WARMUP] = elapsed
            }
        }
        val ordered = samples.sortedArray()
        fun percentile(p: Int) = ordered[(ordered.size * p + 99) / 100 - 1]
        val p95 = percentile(95)
        val profile = JSONObject()
            .put("samples_us", JSONArray().apply { samples.forEach { put(it) } })
            .put("warmup_switches", WARMUP).put("sample_count", samples.size)
            .put("p50_us", percentile(50)).put("p95_us", p95).put("p99_us", percentile(99))
            .put("target_p95_us", TARGET_P95_US).put("p95_within_target", p95 <= TARGET_P95_US)
            .put("frame_scope", "ui_selection_to_paired_ferrochart_image_draw_completion_monotonic")
            .put("main_symbols", "SBER,GAZP").put("pinned_symbol", "GAZP")
            .put("bars_per_series", sber.points.size)
        instrumentation.sendStatus(2, Bundle().apply { putString("ready_snapshot_profile", profile.toString()) })
    }

    @Composable
    private fun ProbedChart(
        series: ReadySeries, overlays: Set<Int>, pair: DrawPair, isMain: Boolean, modifier: Modifier,
    ) {
        val points = series.points
        val imageProbe = remember(pair, isMain, points) {
            Modifier.drawWithContent {
                drawContent()
                // A collapsed pane has not painted a usable chart.
                if (size.minDimension >= 24.dp.toPx()) pair.afterDraw(isMain, points)
            }
        }
        PriceChart(points, series.timeframe, overlays, -1, series.brief, onInspect = {},
            modifier = modifier, imageModifier = imageProbe)
    }

    // Keep only read-only rendering inputs to the two completed Rust reviews.
    private class ReadySeries(chart: WorkspacePreview.Chart) {
        val points = chart.series.points
        val timeframe = chart.series.timeframe
        val brief = chart.series.brief
        val overlays = chart.overlays
    }

    // Draw closures capture their switch's receipt, never the active selection.
    private class DrawPair(private val generation: Int, val main: ReadySeries, private val pinned: ReadySeries) {
        private val done = CountDownLatch(1)
        private var mainDrawn = false
        private var pinnedDrawn = false
        private var startedAt = 0L
        private var elapsedNanos = 0L

        fun start() { startedAt = System.nanoTime() }

        fun afterDraw(isMain: Boolean, points: List<PointV2>) {
            if (mainDrawn && pinnedDrawn) return
            if (points !== (if (isMain) main else pinned).points) return
            if (isMain) mainDrawn = true else pinnedDrawn = true
            if (mainDrawn && pinnedDrawn) {
                elapsedNanos = System.nanoTime() - startedAt
                done.countDown()
            }
        }

        fun awaitMicros(): Long {
            check(done.await(TIMEOUT_MS, TimeUnit.MILLISECONDS)) { "No matching draw pair for switch $generation" }
            return (elapsedNanos / 1_000).also { check(it > 0) { "Invalid elapsed time for switch $generation" } }
        }
    }

    private companion object {
        const val WARMUP = 8
        const val SAMPLES = 32
        const val TIMEOUT_MS = 10_000L
        const val TARGET_P95_US = 250_000L
    }
}
