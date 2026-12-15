package com.boogy777.terminal

import android.content.Context
import android.os.Looper
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.viewModelScope
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.ReviewFacadeV1
import uniffi.terminal_ffi.ReviewSubscriptionErrorV1
import uniffi.terminal_ffi.ReviewSubscriptionV1
import uniffi.terminal_ffi.analyzeReviewedV1
import java.time.LocalDate
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

// AT-37/38, UniFFI 0.29.4: gradlew connectedDebugAndroidTest
@RunWith(AndroidJUnit4::class)
class BridgeLifecycleTest {
    @Test
    fun mainSupersedesAnOffMainReviewWhileTheOldNativeLeaseIsHeld() = runBlocking<Unit> {
        val watchlist = instruments.take(2)
        val (previous, next) = watchlist
        val data = MarketData()
        val gate = InputGate()
        val oldCancelled = CompletableDeferred<Boolean>()
        val owner = SupervisorJob()
        val scope = CoroutineScope(owner + Dispatchers.Main.immediate)

        try {
            val repository = withContext(Dispatchers.Main) {
                TerminalRepository(
                    scope, true, previous,
                    completedDay = { LocalDate.of(2026, 3, 5) },
                    initialWatchlist = watchlist,
                ) { instrument, demo, source, through ->
                    val bars = withContext(Dispatchers.IO) { data.load(instrument, demo, source, through) }
                    if (instrument == previous && source == "h1") {
                        try {
                            ReviewBridge.review(source, gate.wrap(bars), periods)
                        } finally {
                            oldCancelled.complete(!currentCoroutineContext().isActive)
                        }
                    } else {
                        ReviewBridge.review(source, bars, periods)
                    }
                }
            }
            // Finish watchlist loads so only the superseded hourly request can hold a slot.
            withTimeout(DEADLINE_MS) { repository.market.first { !it.loading } }
            withContext(Dispatchers.Main) { repository.request("h1") }
            val onMain = withTimeout(DEADLINE_MS) { gate.enteredOnMain.await() }
            assertFalse("UniFFI input lowering ran on Main", onMain)

            withTimeout(DEADLINE_MS) {
                withContext(Dispatchers.Main) {
                    // This Main work must finish before the test lets the old FFI call proceed.
                    assertEquals(true, repository.market.value.study("h1")?.pending)
                    repository.select(next)
                    repository.request("h1")
                    assertEquals(next.key, repository.market.value.selected.key)
                }
            }
            val replacement = awaitHourly(repository.market, next)
            assertHourlyReplay(replacement, next)
            assertFalse("Old crossing finished before releasing the gate", oldCancelled.isCompleted)

            ReviewFacadeV1().use { facade ->
                val capacity = facade.limits().maxSubscriptions.toInt()
                assertFreeSlots(facade, capacity - 1)
                gate.release()
                val cancelled = withTimeout(DEADLINE_MS) { oldCancelled.await() }
                assertTrue("Previous screen request was not cancelled", cancelled)
                assertEquals("Stale replay changed the selected market", replacement, repository.market.value)
                assertFreeSlots(facade, capacity)
            }
        } finally {
            owner.cancel()
            gate.release()
            withTimeout(DEADLINE_MS) { owner.join() }
        }
    }

    @Test
    fun activityRecreationRetainsTheOwnerAndRelaunchReclaimsEverySlot() = runBlocking<Unit> {
        val watchlist = instruments.take(2)
        val next = watchlist.last()
        withDemoWatchlist(watchlist) {
            ReviewFacadeV1().use { facade ->
                val capacity = facade.limits().maxSubscriptions.toInt()
                val retired = ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                    val original = scenario.owner()
                    scenario.onActivity { original.session.select(next) }
                    scenario.recreate()
                    val retained = scenario.owner()
                    assertSame("Recreation allocated a second ViewModel", original.model, retained.model)
                    assertSame(original.job, retained.job)
                    assertTrue(retained.job.isActive)
                    assertHourlyReplay(awaitHourly(retained.session.market, next), next)
                    scenario.onActivity { retained.session.refresh() }
                    retained
                }
                withTimeout(DEADLINE_MS) { retired.job.join() }
                assertTrue(retired.job.isCancelled)
                assertFreeSlots(facade, capacity)

                val relaunched = ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                    val fresh = scenario.owner()
                    assertNotSame(retired.model, fresh.model)
                    assertNotSame(retired.job, fresh.job)
                    assertTrue(fresh.job.isActive)
                    assertHourlyReplay(awaitHourly(fresh.session.market, next), next)
                    fresh
                }
                withTimeout(DEADLINE_MS) { relaunched.job.join() }
                assertFreeSlots(facade, capacity)
            }
        }
    }

    private suspend fun awaitHourly(market: StateFlow<Market>, instrument: Instrument): Market =
        withTimeout(DEADLINE_MS) {
            market.first {
                it.selected.key == instrument.key && !it.loading &&
                    hourlyFrames.all { frame -> it.study(frame) != null }
            }
        }

    private suspend fun assertHourlyReplay(actual: Market, instrument: Instrument) {
        assertTrue(actual.demo)
        val expected = withContext(Dispatchers.Default) {
            val bars = MarketData().load(instrument, true, "h1", actual.through)
            analyzeReviewedV1("h1", bars, periods).associateBy { it.timeframe }
        }
        for (frame in hourlyFrames) {
            val series = expected.getValue(frame)
            assertTrue("$frame fixture is empty", series.points.isNotEmpty())
            assertEquals(
                "$frame must belong to ${instrument.key}",
                Quote(series.points, pending = false, brief = series.brief),
                actual.study(frame),
            )
        }
    }

    private fun assertFreeSlots(facade: ReviewFacadeV1, expected: Int) {
        val probes = mutableListOf<ReviewSubscriptionV1>()
        try {
            repeat(expected) { probes.add(facade.subscribe()) }
            assertThrows(ReviewSubscriptionErrorV1.TooManySubscriptions::class.java) {
                facade.subscribe().close()
            }
        } finally {
            probes.forEach { it.close() }
        }
    }

    private data class Owner(val model: TerminalViewModel, val session: TerminalSession, val job: Job)

    private suspend fun ActivityScenario<MainActivity>.owner(): Owner {
        lateinit var model: TerminalViewModel
        lateinit var job: Job
        onActivity { activity ->
            model = ViewModelProvider(activity)[TerminalViewModel::class.java]
            job = requireNotNull(model.viewModelScope.coroutineContext[Job])
        }
        val session = withTimeout(DEADLINE_MS) { model.session.filterNotNull().first() }
        return Owner(model, session, job)
    }

    private suspend fun withDemoWatchlist(watchlist: List<Instrument>, test: suspend () -> Unit) {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val prefs = context.getSharedPreferences("viewer", Context.MODE_PRIVATE)
        val keys = listOf("watchlists", "ticker", "demo", "page")
        val original = prefs.all
        val list = SavedList("bridge-lifecycle-test", "Bridge lifecycle test", watchlist)
        try {
            val fixture = prefs.edit()
                .putString("watchlists", encodeLists(ListBook(listOf(list), list.id)))
                .putString("ticker", watchlist.first().key)
                .putBoolean("demo", true)
                .putString("page", Destination.OVERVIEW.name)
            check(fixture.commit()) { "Could not install demo test preferences" }
            test()
        } finally {
            val restore = prefs.edit()
            for (key in keys) {
                when (val value = original[key]) {
                    null -> restore.remove(key)
                    is String -> restore.putString(key, value)
                    is Boolean -> restore.putBoolean(key, value)
                    else -> error("Unexpected stored type for $key")
                }
            }
            check(restore.commit()) { "Could not restore demo test preferences" }
        }
    }

    // UniFFI lowers the list synchronously inside submit, after the bridge
    // acquires a lease. This proves overlap at the boundary, not a Rust CPU phase.
    private class InputGate {
        val enteredOnMain = CompletableDeferred<Boolean>()
        private val released = CountDownLatch(1)

        fun wrap(bars: List<BarV2>): List<BarV2> = object : AbstractList<BarV2>() {
            override val size: Int get() = bars.size

            override fun get(index: Int): BarV2 {
                if (!enteredOnMain.isCompleted) {
                    val onMain = Looper.myLooper() == Looper.getMainLooper()
                    if (enteredOnMain.complete(onMain) && !onMain) {
                        check(released.await(2 * DEADLINE_MS, TimeUnit.MILLISECONDS)) {
                            "Timed out waiting to release gated UniFFI input"
                        }
                    }
                }
                return bars[index]
            }
        }

        fun release() = released.countDown()
    }

    private companion object {
        const val DEADLINE_MS = 15_000L
        val hourlyFrames = listOf("h1", "h4", "h12")
    }
}
