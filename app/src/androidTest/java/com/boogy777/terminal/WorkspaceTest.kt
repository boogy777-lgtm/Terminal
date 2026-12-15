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
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.decodeWorkspaceV1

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
            val model = ui.runOnIdle {
                val activity = ui.activity
                val state = WorkspaceModel(activity.application, scope, lazyOf(store))
                activity.setContent {
                    TerminalTheme(Appearance.DARK) { WorkspaceDialog(state) {} }
                }
                state
            }
            fun awaitChart(instrument: String) {
                ui.waitUntil(10_000) {
                    val view = model.view.value
                    view.widget?.binding?.instrument == instrument &&
                        view.preview is WorkspacePreview.Chart && !view.busy
                }
                ui.onNodeWithText("$instrument · d1").assertExists()
            }
            fun select(name: String) {
                ui.onNodeWithText(name).performScrollTo().performClick()
            }
            awaitChart("SBER")
            val first = (model.view.value.preview as WorkspacePreview.Chart).series
            assertEquals(867090L, first.points.last().bar.close)
            select("Длинные EMA")
            ui.waitUntil { model.view.value.index == 1 }
            awaitChart("SBER")
            assertSame(first, (model.view.value.preview as WorkspacePreview.Chart).series)
            select("Сравнение")
            ui.waitUntil { model.view.value.document?.active == 1u }
            awaitChart("SBER")
            select("Длинные EMA")
            awaitChart("GAZP")
            ui.onNodeWithText("Закреплён", substring = true).assertExists()
            select("Журнал")
            ui.waitUntil { model.view.value.preview == WorkspacePreview.Unsupported }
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
        } finally {
            scope.cancel()
            directory.deleteRecursively()
        }
    }
}
