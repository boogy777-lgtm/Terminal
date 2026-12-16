package com.boogy777.terminal

import android.os.Bundle
import android.util.Base64
import androidx.activity.compose.setContent
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.decodeWorkspaceV1
import uniffi.terminal_ffi.workspaceSpreadV1
import uniffi.terminal_ffi.workspaceWidgetV1

// AT-40. The desktop smoke check compares this asset to the native exporter.
@RunWith(AndroidJUnit4::class)
class WorkspaceTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()
    private val instrumentation = InstrumentationRegistry.getInstrumentation()

    @Test
    fun nativeTabsKeepPinnedBindingsAndUnknownRendererAcrossMobileReload() {
        val directory = File(instrumentation.targetContext.cacheDir, "transfer-${System.nanoTime()}")
        val path = File(directory, "workspace.json")
        val store = WorkspaceStore(path)
        val scope = MainScope()
        try {
            val original = store.importDocument(instrumentation.context.assets.open("desktop-workspace.json"))
            assertEquals(2, original.tabs.size)
            assertEquals(4, original.tabs[0].widgets.size)
            assertEquals(3, original.tabs[1].widgets.size)
            val model = ui.runOnIdle {
                val activity = ui.activity
                val state = WorkspaceModel(activity.application, scope, lazyOf(store))
                activity.setContent {
                    TerminalTheme(Appearance.DARK) { WorkspaceDialog(state) {} }
                }
                state
            }
            fun describe(phase: String, view: WorkspaceView): String {
                val preview = when (view.preview) {
                    WorkspacePreview.Loading -> "Loading"
                    WorkspacePreview.Missing -> "Missing"
                    WorkspacePreview.Unsupported -> "Unsupported"
                    is WorkspacePreview.Chart -> "Chart"
                    is WorkspacePreview.Spread -> "Spread"
                }
                val binding = when (view.widget?.binding?.instrument) {
                    null -> "none"
                    "SBER" -> "SBER"
                    "GAZP" -> "GAZP"
                    else -> "other"
                }
                return "phase=$phase busy=${view.busy} preview=$preview binding=$binding " +
                    "notice=${if (view.notice == null) "none" else "present"}"
            }
            fun await(phase: String, timeout: Long = 1_000, ready: (WorkspaceView) -> Boolean) {
                try {
                    ui.waitUntil(timeout) {
                        val view = model.view.value
                        check(view.notice == null) { describe(phase, view) }
                        check(view.busy || view.document != null) { describe(phase, view) }
                        ready(view)
                    }
                } catch (e: ComposeTimeoutException) {
                    throw AssertionError("Timeout: ${describe(phase, model.view.value)}", e)
                }
            }
            fun awaitChart(instrument: String) {
                await("chart-$instrument", 10_000) { view ->
                    if (view.busy || view.preview == WorkspacePreview.Loading) {
                        false
                    } else {
                        check(view.widget?.binding?.instrument == instrument &&
                            view.preview is WorkspacePreview.Chart) {
                            describe("chart-$instrument", view)
                        }
                        true
                    }
                }
                ui.onNodeWithText("$instrument · d1").assertExists()
            }
            fun select(name: String) {
                ui.onNodeWithText(name).performScrollTo().performClick()
            }
            awaitChart("SBER")
            val first = (model.view.value.preview as WorkspacePreview.Chart).series
            val firstTitles = model.view.value.titles
            assertEquals(867090L, first.points.last().bar.close)
            select("Длинные EMA")
            await("select-widget") { it.index == 1 }
            awaitChart("SBER")
            assertSame(firstTitles, model.view.value.titles)
            assertSame(first, (model.view.value.preview as WorkspacePreview.Chart).series)
            assertEquals(checkNotNull(workspaceWidgetV1(original.tabs[0].widgets[1])).overlays.toSet(),
                (model.view.value.preview as WorkspacePreview.Chart).overlays)
            select("Ширина EMA")
            await("spread-SBER", 10_000) { view ->
                if (view.busy || view.preview == WorkspacePreview.Loading) {
                    false
                } else {
                    check(view.index == 3 && view.widget?.binding?.instrument == "SBER" &&
                        view.preview is WorkspacePreview.Spread) { describe("spread-SBER", view) }
                    true
                }
            }
            val spread = model.view.value.preview as WorkspacePreview.Spread
            assertSame(firstTitles, model.view.value.titles)
            assertSame(first, spread.series)
            val expected = checkNotNull(workspaceSpreadV1(periods, first.points.last().ema))
            assertTrue(expected.isFinite() && expected > 0.0)
            assertEquals(2778.626452916306, expected, 1e-8)
            assertEquals(expected, checkNotNull(spread.value), 0.0)
            assertEquals("0,2779", price(expected))
            ui.onNodeWithText("Демо · ${first.points.last().bar.date} · ${price(expected)} ₽").assertExists()

            val spreadWidget = original.tabs[0].widgets[3]
            runBlocking {
                val warming = first.copy(points = first.points.take(1))
                val absent = preview(spreadWidget, warming) as WorkspacePreview.Spread
                assertNull(absent.value)
                assertSame(warming, absent.series)
                assertEquals(WorkspacePreview.Unsupported, preview(spreadWidget.copy(rendererVersion = 2u.toUShort()), first))
                assertEquals(WorkspacePreview.Unsupported, preview(spreadWidget.copy(output = "ohlcv"), first))
                assertEquals(WorkspacePreview.Unsupported, preview(spreadWidget.copy(timeMode = "history"), first))
            }
            select("Быстрые EMA")
            awaitChart("SBER")
            assertSame(first, (model.view.value.preview as WorkspacePreview.Chart).series)
            select("Сравнение")
            await("select-tab") { it.document?.active == 1u }
            awaitChart("SBER")
            select("Длинные EMA")
            awaitChart("GAZP")
            assertNotSame(first, (model.view.value.preview as WorkspacePreview.Chart).series)
            ui.onNodeWithText("Закреплён", substring = true).assertExists()
            select("Журнал")
            await("journal") { view ->
                if (view.busy || view.preview == WorkspacePreview.Loading) {
                    false
                } else {
                    check(view.index == 2 && view.preview == WorkspacePreview.Unsupported) {
                        describe("journal", view)
                    }
                    true
                }
            }
            ui.onNodeWithText("UNSUPPORTED_RENDERER", substring = true).assertExists()
            select("Быстрые EMA")
            awaitChart("SBER")

            val saved = checkNotNull(WorkspaceStore(path).restore())
            assertEquals(original.copy(active = 1u), saved)
            val export = ByteArrayOutputStream()
            store.export(saved, export)
            assertEquals(saved, decodeWorkspaceV1(export.toByteArray()))
            if (InstrumentationRegistry.getArguments().getString("returnDemoWorkspace") == "1") {
                instrumentation.sendStatus(2, Bundle().apply {
                    putString("demo_workspace", Base64.encodeToString(export.toByteArray(), Base64.NO_WRAP))
                })
            }
            assertThrows(IOException::class.java) {
                store.importDocument(ByteArray(65_537).inputStream())
            }
            assertEquals(saved, store.restore())
            val warming = WorkspacePreview.Spread(first.copy(points = emptyList()), null)
            ui.runOnIdle {
                ui.activity.setContent {
                    TerminalTheme(Appearance.DARK) { WorkspaceSpread(warming) }
                }
            }
            ui.onNodeWithText("Демо · Прогрев").assertExists()
        } finally {
            scope.cancel()
            directory.deleteRecursively()
        }
    }
}
