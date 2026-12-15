package com.boogy777.terminal

import android.os.Bundle
import android.os.Process
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.ViewModelProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

// AT-37/42, round 8. The host kills the armed process without an Activity teardown.
// The ordinary suite exercises the foreground/background path in a single process.
@RunWith(AndroidJUnit4::class)
class ProcessRecoveryTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()
    private val args = InstrumentationRegistry.getArguments()

    @Test
    fun checkpointAndOwnerAcrossStop() = runBlocking<Unit> {
        val phase = args.getString("processPhase")
        val scenario = ui.activityRule.scenario
        val model = ui.runOnIdle { ViewModelProvider(ui.activity)[TerminalViewModel::class.java] }
        val initialPage = model.page
        val first = model.market.value
        if (phase != null) check(first.demo && first.watchlist.isNotEmpty()) {
            "Run this host check on a test device with a nonempty demo list"
        }
        if (first.demo && first.watchlist.isNotEmpty()) {
            val market = withTimeout(15_000) {
                model.market.first {
                    val quote = it.study("d1")
                    quote?.savedCursor != null || quote?.storageError != null || quote?.error != null
                }
            }
            val daily = checkNotNull(market.study("d1"))
            assertNull(daily.error)
            assertNull(daily.storageError)
            assertFalse(daily.previous)
            assertNotNull(daily.usableBrief)
            assertEquals(daily.points.last().bar.date, daily.savedCursor)
            if (phase == "recover") {
                val restored = checkNotNull(daily.restored) { "No input replay from the previous process" }
                assertEquals(args.getString("expectedCursor"), restored.cursor)
                assertEquals(args.getString("expectedKey"), market.selected.key)
                assertEquals(args.getString("expectedPage"), initialPage.name)
                assertNull(model.owner)
            }
            if (phase != null) {
                val receipt = JSONObject()
                    .put("pid", Process.myPid()).put("cursor", daily.savedCursor)
                    .put("key", market.selected.key).put("page", initialPage.name)
                    .put("rows", daily.points.size).put("close", daily.points.last().bar.close.toString())
                InstrumentationRegistry.getInstrumentation().sendStatus(2, Bundle().apply {
                    putString("process_receipt", receipt.toString())
                })
            }
            if (phase == "arm") {
                CountDownLatch(1).await(45, TimeUnit.SECONDS)
                fail("Host did not force-stop the armed process")
            }
        }
        try {
            ui.onNode(hasText("Ещё") and isSelectable()).performClick()
            ui.onNodeWithText("Фонового наблюдения нет", substring = true).assertExists()
            if (phase == "recover") {
                ui.onNodeWithText("Снимок сервера", useUnmergedTree = true).performScrollTo().performClick()
                ui.runOnIdle {
                    check(model.connectOwner(args.getString("ownerPort")!!.toInt(), args.getString("ownerToken")!!))
                }
                awaitAlert(model)
            }
            scenario.moveToState(Lifecycle.State.CREATED)
            if (phase == "recover") {
                // With no visible collectors the network flow must detach and discard its replay.
                ui.waitUntil(10_000) { checkNotNull(model.owner).value.snapshot == null }
            }
            scenario.moveToState(Lifecycle.State.RESUMED)
            ui.runOnIdle {
                assertSame(model, ViewModelProvider(ui.activity)[TerminalViewModel::class.java])
            }
            if (phase == "recover") awaitAlert(model)
        } finally {
            scenario.moveToState(Lifecycle.State.RESUMED)
            ui.runOnIdle {
                model.disconnectOwner()
                model.navigate(initialPage)
            }
        }
    }

    private fun awaitAlert(model: TerminalViewModel) {
        val cursor = args.getString("alertCursor")!!.toULong()
        ui.waitUntil(15_000) {
            model.owner?.value?.publication?.alerts?.alerts?.any { it.cursor == cursor } == true
        }
        ui.onNodeWithText("· №$cursor", substring = true).assertExists()
    }
}
