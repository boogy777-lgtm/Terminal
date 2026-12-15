package com.boogy777.terminal

import android.content.Context
import android.content.SharedPreferences
import android.database.sqlite.SQLiteDatabase
import android.os.Bundle
import android.os.Process
import android.util.AtomicFile
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createEmptyComposeRule
import androidx.lifecycle.ViewModelProvider
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.util.UUID
import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.LoadClassV1
import uniffi.terminal_ffi.LoadTicketV1
import uniffi.terminal_ffi.loadUsageV1
import uniffi.terminal_ffi.requestLoadV1

// AT-95 / BOOT-01, 03–05. Run in an isolated instrumentation process.
@RunWith(AndroidJUnit4::class)
class StartupProfileTest {
    @get:Rule val ui = createEmptyComposeRule()

    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val prefs = context.getSharedPreferences("viewer", Context.MODE_PRIVATE)
    private val keys = listOf("watchlists", "ticker", "demo", "page", "frame", "matrix")

    @Test
    fun cachedAndCurrentDrawsWithOptionalWorkStalled() = runBlocking {
        val args = InstrumentationRegistry.getArguments()
        val phase = args.getString("startupPhase")
        if (phase != null) {
            val id = checkNotNull(args.getString("startupId"))
            require(Regex("[0-9a-f]{32}").matches(id)) { "startupId must be 32 lowercase hex digits" }
            when (phase) {
                "seed" -> seed(id, checkNotNull(args.getString("startupMode")))
                "measure" -> measure(id)
                "cleanup" -> cleanup(id)
                else -> error("Unknown startupPhase: $phase")
            }
            return@runBlocking
        }
        val before = keys.associateWith { prefs.all[it] }
        val instrument = Instrument("T" + UUID.randomUUID().toString().replace("-", "").take(14).uppercase(), "Startup fixture")
        val database = context.getDatabasePath("daily-v1.db")
        // DailyStore retains at most 16 rows. Never evict a user's checkpoint.
        assumeTrue("A free daily checkpoint slot is required", checkpointCount(database) < 16)
        check(!containsFixture(database, instrument.key)) { "Synthetic checkpoint key already exists" }
        val through = lastCompletedMoscowDay()
        val bars = MarketData().load(instrument, true, "d1", through)
        val reviewed = ReviewBridge.review("d1", bars, periods).single { it.timeframe == "d1" }
        assertTrue(reviewed.points.isNotEmpty())
        assertEquals(bars.last().date, reviewed.points.last().bar.date)
        val agedAt = System.currentTimeMillis() - 3 * 60_000L
        val store = DailyStore(context, now = { agedAt })
        try {
            assertNotNull(store.save(instrument.key, true, through, bars))
            configure(instrument, demo = true)
            profile("first_activity", instrument, demo = true, offline = false)
            // Same process and the checkpoint actually written by the preceding activity.
            profile("warm_activity", instrument, demo = true, offline = false)
            if (args.getString("startupOffline") == "true") {
                // Reuse the one reserved slot; a second source row could evict user data.
                removeFixture(database, instrument.key)
                assertNotNull(store.save(instrument.key, false, through, bars))
                configure(instrument, demo = false)
                profile("offline_activity", instrument, demo = false, offline = true)
            }
        } finally {
            try { restore(prefs, before) } finally { removeFixture(database, instrument.key) }
        }
    }

    private fun manifestFile(id: String) = File(context.filesDir, "startup-profile-$id.json")

    private fun readManifest(id: String): JSONObject {
        val data = JSONObject(manifestFile(id).readText())
        check(data.getString("id") == id)
        check(data.getString("ticker") == "T" + id.take(14).uppercase())
        return data
    }

    private fun savedPreferences(): JSONObject = JSONObject().apply {
        val all = prefs.all
        keys.forEach { key ->
            val value = all[key]
            check(value == null || value is String || value is Boolean) { "Unexpected preference type for $key" }
            put(key, value ?: JSONObject.NULL)
        }
    }

    private fun originalPreferences(data: JSONObject): Map<String, Any?> {
        val saved = data.getJSONObject("preferences")
        return keys.associateWith { key -> if (saved.isNull(key)) null else saved.get(key) }
    }

    private fun assertPreferences(expected: Map<String, Any?>) {
        val actual = prefs.all
        keys.forEach { key ->
            assertEquals("Preference $key changed outside the profile", expected[key], actual[key])
            assertEquals("Preference $key presence changed", expected[key] != null, actual.containsKey(key))
        }
    }

    private suspend fun seed(id: String, mode: String) {
        require(mode == "demo" || mode == "offline") { "startupMode must be demo or offline" }
        val demo = mode == "demo"
        val instrument = Instrument("T" + id.take(14).uppercase(), "Startup fixture")
        val database = context.getDatabasePath("daily-v1.db")
        check(checkpointCount(database) < 16) { "A free daily checkpoint slot is required" }
        check(!containsFixture(database, instrument.key)) { "Synthetic checkpoint key already exists" }
        val manifest = manifestFile(id)
        check(!manifest.exists()) { "Startup manifest already exists" }
        val before = keys.associateWith { prefs.all[it] }
        val agedAt = System.currentTimeMillis() - 3 * 60_000L
        val data = JSONObject()
            .put("id", id).put("ticker", instrument.ticker).put("mode", mode)
            .put("seed_pid", Process.myPid()).put("seed_wall_ms", System.currentTimeMillis())
            .put("saved_at_ms", agedAt).put("preferences", savedPreferences())
        val atomic = AtomicFile(manifest)
        val output = atomic.startWrite()
        try {
            output.write(data.toString().toByteArray(Charsets.UTF_8))
            atomic.finishWrite(output)
        } catch (failure: Throwable) {
            atomic.failWrite(output)
            throw failure
        }
        val through = lastCompletedMoscowDay()
        val bars = MarketData().load(instrument, true, "d1", through)
        val reviewed = ReviewBridge.review("d1", bars, periods).single { it.timeframe == "d1" }
        check(reviewed.points.isNotEmpty() && reviewed.points.last().bar.date == bars.last().date)
        // Offline mode deliberately stores synthetic demo inputs in the live namespace:
        // they must remain visibly previous when the real network fetch fails.
        check(DailyStore(context, now = { agedAt }).save(instrument.key, demo, through, bars) != null)
        assertPreferences(before)
        status("startup_seed", JSONObject()
            .put("id", id).put("mode", mode).put("ticker", instrument.ticker)
            .put("pid", Process.myPid()).put("seed_wall_ms", data.getLong("seed_wall_ms"))
            .put("saved_at_ms", agedAt)
            .put("fixture", if (demo) "demo" else "demo_bars_in_live_namespace"))
    }

    private fun measure(id: String) {
        val data = readManifest(id)
        val seedPid = data.getInt("seed_pid")
        check(seedPid != Process.myPid()) { "Seed and measurement share a process" }
        val before = originalPreferences(data)
        assertPreferences(before)
        val mode = data.getString("mode")
        check(mode == "demo" || mode == "offline")
        val instrument = Instrument(data.getString("ticker"), "Startup fixture")
        status("startup_measure", JSONObject()
            .put("id", id).put("mode", mode).put("pid", Process.myPid())
            .put("seed_pid", seedPid).put("seed_wall_ms", data.getLong("seed_wall_ms"))
            .put("saved_at_ms", data.getLong("saved_at_ms"))
            .put("measure_wall_ms", System.currentTimeMillis()))
        try {
            configure(instrument, demo = mode == "demo")
            if (mode == "demo") {
                profile("cold_process", instrument, demo = true, offline = false,
                    expectedSavedAt = data.getLong("saved_at_ms"))
                profile("warm_activity", instrument, demo = true, offline = false)
            } else {
                profile("offline_process", instrument, demo = false, offline = true,
                    expectedSavedAt = data.getLong("saved_at_ms"))
            }
        } finally {
            restore(prefs, before)
            assertPreferences(before)
        }
    }

    private fun cleanup(id: String) {
        val data = readManifest(id)
        val before = originalPreferences(data)
        restore(prefs, before)
        assertPreferences(before)
        val database = context.getDatabasePath("daily-v1.db")
        removeFixture(database, data.getString("ticker"))
        check(!containsFixture(database, data.getString("ticker"))) { "Fixture checkpoint was not removed" }
        check(manifestFile(id).delete()) { "Cannot remove startup manifest" }
        status("startup_cleanup", JSONObject().put("id", id).put("pid", Process.myPid())
            .put("preferences_verified", true).put("fixture_removed", true)
            .put("cleanup_wall_ms", System.currentTimeMillis()))
    }

    private fun status(name: String, value: JSONObject) {
        instrumentation.sendStatus(2, Bundle().apply { putString(name, value.toString()) })
    }

    private fun configure(instrument: Instrument, demo: Boolean) {
        val list = SavedList("startup-profile", "Startup profile", listOf(instrument))
        assertTrue(prefs.edit()
            .putString("watchlists", encodeLists(ListBook(listOf(list), list.id)))
            .putString("ticker", instrument.key)
            .putBoolean("demo", demo)
            .putString("page", Destination.CHART.name)
            .putString("frame", "d1")
            .putBoolean("matrix", false)
            .commit())
    }

    private fun profile(
        label: String, instrument: Instrument, demo: Boolean, offline: Boolean,
        expectedSavedAt: Long? = null,
    ) {
        val tickets = mutableListOf<LoadTicketV1>()
        fun reserve(type: LoadClassV1, name: String): LoadTicketV1 =
            requestLoadV1(type, "startup-profile:$label:$name").also(tickets::add)

        try {
            val archive = reserve(LoadClassV1.ARCHIVE, "archive")
            assertTrue("Archive reservation must be active", archive.admitted())
            val gate = reserve(LoadClassV1.SELECTED, "selected-gate")
            assertTrue("Selected gate must be active", gate.admitted())
            val weights = reserve(LoadClassV1.WEIGHTS, "weights")
            val positions = reserve(LoadClassV1.POSITIONS, "positions")
            assertFalse("Weights should be stalled", weights.admitted())
            assertFalse("Positions should be stalled", positions.admitted())

            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                await(scenario) { activity, session ->
                    session != null && activity.startup[StartupStep.CACHED] != null
                }
                val stale = snapshot(scenario)
                assertEquals(instrument.key, stale.market.selected.key)
                assertEquals(demo, stale.market.demo)
                assertEquals(Destination.CHART, stale.page)
                assertEquals("d1", stale.frame)
                assertFalse(stale.matrix)
                val cached = checkNotNull(stale.market.study("d1"))
                assertTrue("Cached data must remain previous while selected is gated", cached.previous)
                assertTrue(cached.pending)
                assertNull(cached.usableBrief)
                val origin = checkNotNull(cached.restored)
                if (expectedSavedAt != null) {
                    assertEquals("Restored checkpoint must be the one seeded by the previous process",
                        expectedSavedAt, origin.savedAt)
                }
                assertEquals(cached.points.last().bar.date, origin.cursor)
                assertNotNull(stale.draws.getValue(StartupStep.SHELL))
                assertNull("A cached chart is not current", stale.draws.getValue(StartupStep.CHART))
                assertNull("Cached analytics must not claim readiness", stale.draws.getValue(StartupStep.ANALYTICS))
                assertTrue(stale.draws.getValue(StartupStep.SHELL)!! <= stale.draws.getValue(StartupStep.CACHED)!!)
                ui.onNodeWithText("прошлый снимок", substring = true).assertIsDisplayed()
                val age = ui.onNodeWithText("Свечи по ${origin.cursor} · сохранено", substring = true)
                    .assertIsDisplayed().fetchSemanticsNode().config[SemanticsProperties.Text]
                    .joinToString(" ") { it.text }
                assertVisibleAge(age, origin.savedAt)

                // Keep all optional reservations alive. Only the artificial selected gate ends.
                gate.finish(false)
                if (offline) {
                    await(scenario) { _, session ->
                        session?.market?.value?.study("d1")?.let { !it.pending && it.error != null } == true
                    }
                    val failed = snapshot(scenario)
                    val quote = checkNotNull(failed.market.study("d1"))
                    assertEquals("Нет связи с MOEX", quote.error)
                    assertTrue(quote.previous)
                    assertNull(quote.usableBrief)
                    assertNull(failed.draws.getValue(StartupStep.CHART))
                    assertNull(failed.draws.getValue(StartupStep.ANALYTICS))
                    ui.onNodeWithText("прошлый снимок", substring = true).assertIsDisplayed()
                    ui.onNodeWithText("Свечи по ${origin.cursor} · сохранено", substring = true).assertIsDisplayed()
                    receipt(label, failed, origin, age)
                } else {
                    await(scenario) { activity, session ->
                        val quote = session?.market?.value?.study("d1")
                        quote?.usableBrief != null && quote.savedAt != null &&
                            activity.startup[StartupStep.CHART] != null
                    }
                    // Analytics is below the chart on phones. Scrolling is user work, not
                    // an assumed draw; report its actual first draw separately.
                    ui.onNode(hasText("Выход вверх") or hasText("Выход вниз"))
                        .performScrollTo().assertIsDisplayed()
                    await(scenario) { activity, _ -> activity.startup[StartupStep.ANALYTICS] != null }
                    val current = snapshot(scenario)
                    val quote = checkNotNull(current.market.study("d1"))
                    assertFalse(quote.previous)
                    assertNotNull(quote.usableBrief)
                    assertNotNull(current.draws.getValue(StartupStep.CHART))
                    assertNotNull(current.draws.getValue(StartupStep.ANALYTICS))
                    assertTrue(current.draws.getValue(StartupStep.SHELL)!! <= current.draws.getValue(StartupStep.CHART)!!)
                    assertTrue(current.draws.getValue(StartupStep.SHELL)!! <= current.draws.getValue(StartupStep.ANALYTICS)!!)
                    assertFalse("Weights must still be stalled", weights.admitted())
                    assertFalse("Positions must still be stalled", positions.admitted())
                    assertTrue("Archive must still be active", archive.admitted())
                    receipt(label, current, origin, age)
                }
            }
        } finally {
            tickets.asReversed().forEach { ticket ->
                try { ticket.finish(false) } finally { ticket.close() }
            }
        }
    }

    private data class Snapshot(
        val market: Market,
        val page: Destination,
        val frame: String,
        val matrix: Boolean,
        val draws: Map<StartupStep, Long?>,
    )

    private fun snapshot(scenario: ActivityScenario<MainActivity>): Snapshot {
        lateinit var result: Snapshot
        scenario.onActivity { activity ->
            val session = checkNotNull(ViewModelProvider(activity)[TerminalViewModel::class.java].session.value)
            result = Snapshot(session.market.value, session.page, session.frame, session.matrix,
                StartupStep.entries.associateWith { activity.startup[it] })
        }
        return result
    }

    private fun await(
        scenario: ActivityScenario<MainActivity>,
        condition: (MainActivity, TerminalSession?) -> Boolean,
    ) {
        ui.waitUntil(timeoutMillis = 30_000) {
            var ready = false
            scenario.onActivity { activity ->
                val model = ViewModelProvider(activity)[TerminalViewModel::class.java]
                ready = condition(activity, model.session.value)
            }
            ready
        }
    }

    private fun assertVisibleAge(text: String, savedAt: Long) {
        val match = checkNotNull(Regex("сохранено (?:(\\d+) ч )?(\\d+) мин назад").find(text)) {
            "Missing saved age in: $text"
        }
        val minutes = (match.groupValues[1].toLongOrNull() ?: 0L) * 60 + match.groupValues[2].toLong()
        val actual = ((System.currentTimeMillis() - savedAt).coerceAtLeast(0) / 60_000)
        assertTrue("Displayed age $minutes differs from actual age $actual", actual - minutes in 0L..1L)
    }

    private fun receipt(label: String, state: Snapshot, origin: RestoredDay, visibleAge: String) {
        val usage = loadUsageV1()
        assertTrue("Native reservation peak exceeded 128 MiB", usage.peakBytes <= 128uL * 1024uL * 1024uL)
        val drawTimes = JSONObject()
        StartupStep.entries.forEach { drawTimes.put(it.name.lowercase(), state.draws[it] ?: JSONObject.NULL) }
        val rss = File("/proc/self/status").useLines { lines ->
            lines.first { it.startsWith("VmHWM:") }.substringAfter(':')
                .trim().removeSuffix("kB").trim().toLong() * 1_024
        }
        val result = JSONObject()
            .put("run", label).put("draw_us", drawTimes)
            .put("pid", Process.myPid()).put("receipt_wall_ms", System.currentTimeMillis())
            .put("cached_cursor", origin.cursor).put("cached_saved_at_ms", origin.savedAt)
            .put("cached_visible_text", visibleAge)
            .put("peak_rss_bytes", rss).put("peak_rss_scope", "process_lifetime_VmHWM")
            .put("reservation_peak_bytes", usage.peakBytes.toLong())
            .put("reservation_peak_scope", "process_lifetime_native_scheduler")
            .put("selected_gate", "held_until_cached_draw")
            .put("analytics_scope", "first_draw_after_scroll_if_needed")
            .put("timeout_ms", 30_000)
        status("startup_profile", result)
    }

    private fun checkpointCount(file: File): Long {
        if (!file.exists()) return 0
        return SQLiteDatabase.openDatabase(file.path, null, SQLiteDatabase.OPEN_READONLY).use { db ->
            db.rawQuery("SELECT count(*) FROM daily_checkpoint", null).use { cursor ->
                check(cursor.moveToFirst())
                cursor.getLong(0)
            }
        }
    }

    private fun removeFixture(file: File, key: String) {
        if (!file.exists()) return
        SQLiteDatabase.openDatabase(file.path, null, SQLiteDatabase.OPEN_READWRITE).use { db ->
            db.delete("daily_checkpoint", "instrument = ?", arrayOf(key))
        }
    }

    private fun containsFixture(file: File, key: String): Boolean {
        if (!file.exists()) return false
        return SQLiteDatabase.openDatabase(file.path, null, SQLiteDatabase.OPEN_READONLY).use { db ->
            db.rawQuery("SELECT 1 FROM daily_checkpoint WHERE instrument = ? LIMIT 1", arrayOf(key))
                .use { it.moveToFirst() }
        }
    }

    private fun restore(preferences: SharedPreferences, before: Map<String, *>) {
        val edit = preferences.edit()
        before.forEach { (key, value) ->
            when (value) {
                null -> edit.remove(key)
                is String -> edit.putString(key, value)
                is Boolean -> edit.putBoolean(key, value)
                else -> error("Unexpected preference type for $key")
            }
        }
        check(edit.commit())
    }
}
