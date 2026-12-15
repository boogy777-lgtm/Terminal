package com.boogy777.terminal

import android.os.Bundle
import android.os.Process
import android.os.SystemClock.elapsedRealtimeNanos
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Column
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import java.time.Duration
import java.time.LocalDate
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

// AT-48/NFR-06, round 8, API 35 / Compose BOM 2024.12.01.
// android_lifecycle.py force-stops the writer. Standalone instrumentation reopens the same DB.
@RunWith(AndroidJUnit4::class)
class DailyCatchUpTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val item = instruments.single { it.ticker == "SBER" }
    private val through = LocalDate.of(2026, 3, 5)
    private val priorDay = through.minusDays(1)

    @Test
    fun previousDayIsVisibleUntilTheSourceConfirmsTheNextClose() = runBlocking<Unit> {
        val args = InstrumentationRegistry.getArguments()
        val phase = args.getString("processPhase")
        val id = args.getString("recoveryId")?.let(UUID::fromString) ?: UUID.randomUUID()
        val name = "daily-catchup-$id.db"
        val gap = Duration.ofDays(1).toMillis()
        try {
            if (phase != "recover") {
                val prefix = demoBars(item, CandleSource.D1, through).dropLast(1)
                assertEquals(priorDay.toString(), prefix.last().date)
                val savedAt = System.currentTimeMillis() - gap
                val store = DailyStore(context, name) { savedAt }
                assertEquals(savedAt, store.save(item.key, true, priorDay, prefix))
                if (phase == "arm") {
                    report(JSONObject().put("rows", prefix.size).put("saved_at", savedAt))
                    CountDownLatch(1).await(45, TimeUnit.SECONDS)
                    fail("Host did not stop the checkpoint writer")
                }
            }
            val receipt = withTimeout(30_000) { recover(name) }
            report(receipt.put("gap_ms", gap))
        } finally {
            context.deleteDatabase(name)
        }
    }

    private suspend fun recover(name: String): JSONObject {
        val dbBytes = context.getDatabasePath(name).length()
        assertTrue("No saved checkpoint", dbBytes > 0)
        val store = DailyStore(context, name)
        val scope = CoroutineScope(Dispatchers.Main.immediate)
        val cachedDraw = CompletableDeferred<Long>()
        val releaseSource = CompletableDeferred<Unit>()
        val freshDraw = CompletableDeferred<Long>()
        val data = MarketData()
        lateinit var repo: TerminalRepository
        var started = 0L
        var fetching = 0L
        var computing = 0L
        var calculated = 0L
        try {
            ui.activityRule.scenario.onActivity { activity ->
                started = elapsedRealtimeNanos()
                repo = TerminalRepository(scope, true, item, { through }, listOf(item), DailyRecovery(store)) {
                        instrument, demo, source, cutoff ->
                    releaseSource.await()
                    fetching = elapsedRealtimeNanos()
                    val bars = withContext(Dispatchers.IO) { data.load(instrument, demo, source, cutoff) }
                    computing = elapsedRealtimeNanos()
                    ReviewBridge.review(source, bars, periods).also { calculated = elapsedRealtimeNanos() }
                }
                val markets = repo.market
                activity.setContent {
                    val market by markets.collectAsState()
                    val quote = market.quotes.getValue(item.key)
                    TerminalTheme(Appearance.LIGHT) {
                        Column(Modifier.drawWithContent {
                            drawContent()
                            if (quote.previous && quote.restored != null) cachedDraw.complete(elapsedRealtimeNanos())
                            if (quote.usableBrief != null) freshDraw.complete(elapsedRealtimeNanos())
                        }) {
                            Overview(market, quote, {}, {}, {})
                        }
                    }
                }
            }
            // ComposeTestRule advances its frame clock during waitUntil. Suspending
            // on a draw alone leaves the StateFlow recomposition queued indefinitely.
            suspend fun drawTime(draw: CompletableDeferred<Long>): Long {
                ui.waitUntil(12_000) {
                    val quote = repo.market.value.quotes.getValue(item.key)
                    check(quote.storageError == null && quote.error == null) {
                        "Daily recovery failed: ${quote.storageError ?: quote.error}"
                    }
                    draw.isCompleted
                }
                return draw.await()
            }
            val cachedAt = drawTime(cachedDraw)
            val cached = repo.market.value.quotes.getValue(item.key)
            assertTrue(cached.pending)
            assertNull(cached.usableBrief)
            assertEquals(359, cached.points.size)
            val stamp = checkNotNull(cached.restored)
            assertEquals(priorDay.toString(), stamp.cursor)
            ui.onNodeWithText("Свечи по $priorDay", substring = true).assertIsDisplayed()
            ui.onNodeWithText("24 ч", substring = true).assertIsDisplayed()
            // Exclude the deliberately blocked provider and the semantics checks from fetch time.
            releaseSource.complete(Unit)
            val drawnAt = drawTime(freshDraw)
            val confirmed = repo.market.first {
                val quote = it.quotes.getValue(item.key)
                quote.savedCursor != null || quote.storageError != null
            }.quotes.getValue(item.key)
            assertNull(confirmed.storageError)
            assertEquals(through.toString(), confirmed.savedCursor)
            assertFalse(confirmed.previous)
            ui.onNodeWithText("Свечи по $priorDay", substring = true).assertDoesNotExist()

            val points = confirmed.points
            assertEquals(360, points.size)
            assertEquals(cached.points, points.dropLast(1))
            val continuous = cached.points.map { it.bar } + demoBars(item, CandleSource.D1, through).last()
            val reference = ReviewBridge.review("d1", continuous, periods).single { it.timeframe == "d1" }
            assertEquals(reference.points, points)
            assertNotNull(reference.brief)
            assertEquals(reference.brief, confirmed.usableBrief)
            assertEquals(continuous, store.read(item.key, true, through)?.bars)
            val ema = points.last().ema
            assertEquals(periods.size, ema.size)
            val regions = listOf(ema.all { it != null }, confirmed.usableBrief != null)
            assertTrue(regions.all { it })
            return JSONObject()
                .put("saved_at", stamp.savedAt).put("cached_db_bytes", dbBytes)
                .put("cached_rows", cached.points.size).put("rows", points.size)
                .put("from", points.first().bar.date).put("through", confirmed.savedCursor)
                .put("cached_draw_us", (cachedAt - started) / 1_000)
                .put("backfill_us", (computing - fetching) / 1_000)
                .put("recompute_us", (calculated - computing) / 1_000)
                .put("source_to_draw_us", (drawnAt - fetching) / 1_000)
                .put("ready", regions.count { it }).put("unready", regions.count { !it })
        } finally {
            scope.cancel()
        }
    }

    private fun report(receipt: JSONObject) {
        receipt.put("pid", Process.myPid())
        instrumentation.sendStatus(2, Bundle().apply { putString("process_receipt", receipt.toString()) })
    }
}
