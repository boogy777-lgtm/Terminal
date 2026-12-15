package com.boogy777.terminal

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import org.junit.Assert.*
import org.junit.Test
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.BiasV1
import uniffi.terminal_ffi.BriefV1
import uniffi.terminal_ffi.PointV2
import uniffi.terminal_ffi.RangePositionV1
import uniffi.terminal_ffi.ReviewedSeriesV1
import java.io.IOException
import java.time.LocalDate

// AT-37 / AT-48 / REC-03, round 8. JDK 17, JUnit 4.13.2, coroutines-test 1.9.0.
@OptIn(ExperimentalCoroutinesApi::class)
class DailyRecoveryTest {
    private val item = instruments.first()
    private val cutoff = LocalDate.parse("2026-03-05")
    private val bar = BarV2("2026-03-04", 0, 100, 110, 90, 105, 10)
    private val restoredAt = 1234L
    private val confirmedAt = restoredAt + 24 * 60 * 60 * 1000L
    private val brief = BriefV1(BiasV1.UP, 110, 90, RangePositionV1.INSIDE, emptyList(), 4.76, -14.29)
    private fun series(input: List<BarV2>) = ReviewedSeriesV1(
        "d1", input.map { PointV2(it, List(5) { null }, null) }, brief,
    )

    private open inner class Store : DailyCheckpoints {
        val saved = mutableListOf<List<BarV2>>()
        override suspend fun read(key: String, demo: Boolean, through: LocalDate): DailyCheckpoint? {
            assertEquals(item.key, key)
            assertEquals(cutoff, through)
            return if (demo) null else DailyCheckpoint(cutoff.minusDays(1), restoredAt, listOf(bar))
        }

        override suspend fun save(key: String, demo: Boolean, through: LocalDate, bars: List<BarV2>): Long? {
            saved += bars
            return confirmedAt
        }
    }

    @Test
    fun recoveredCursorStaysStaleDuringFetchAndAfterOfflineOrRegressingSource() = runTest {
        val store = Store()
        val release = CompletableDeferred<Unit>()
        var online = false
        val repo = TerminalRepository(this, false, item, { cutoff }, listOf(item), DailyRecovery(store, ::series)) {
                _, _, _, _ ->
            release.await()
            if (!online) throw IOException()
            listOf(series(listOf(bar.copy(date = "2026-03-03"))))
        }
        fun current() = repo.market.value.quotes.getValue(item.key)
        runCurrent()
        assertTrue(current().pending && current().previous)
        assertEquals(RestoredDay(bar.date, restoredAt), current().restored)
        assertNull(current().savedAt)
        assertNull(current().savedCursor)
        assertNull(current().usableBrief)
        release.complete(Unit)
        runCurrent()
        assertEquals("Нет связи с MOEX", current().error)
        online = true
        repo.reload()
        runCurrent()
        assertTrue(current().previous)
        assertEquals(bar, current().points.single().bar)
        assertTrue(current().error!!.contains("отстаёт"))
        assertEquals(RestoredDay(bar.date, restoredAt), current().restored)
        assertNull(current().savedCursor)
        assertTrue(store.saved.isEmpty())
    }

    @Test
    fun sameDayCorrectionUsesItsCommittedTimeWhileNextReloadIsPendingOrOffline() = runTest {
        val store = Store()
        var response = CompletableDeferred<List<ReviewedSeriesV1>>()
        val repo = TerminalRepository(this, false, item, { cutoff }, listOf(item), DailyRecovery(store, ::series)) {
                _, _, _, _ -> response.await()
        }
        fun current() = repo.market.value.quotes.getValue(item.key)
        runCurrent()
        assertEquals(bar, current().points.single().bar)
        assertEquals(restoredAt, current().restored?.savedAt)

        val corrected = bar.copy(close = 108)
        response.complete(listOf(series(listOf(corrected))))
        val confirmed = repo.market.first { it.study("d1")?.savedAt == confirmedAt }.quotes.getValue(item.key)
        assertEquals(RestoredDay(bar.date, restoredAt), confirmed.restored)
        assertEquals(corrected.date, confirmed.savedCursor)
        assertEquals(brief, confirmed.usableBrief)

        response = CompletableDeferred()
        repo.reload()
        runCurrent()
        assertTrue(current().pending && current().previous)
        assertEquals(corrected, current().points.single().bar)
        assertEquals(confirmedAt, current().savedAt)
        assertNull(current().restored)
        assertNull(current().usableBrief)
        response.completeExceptionally(IOException())
        runCurrent()
        assertTrue(current().previous)
        assertEquals("Нет связи с MOEX", current().error)
        assertEquals(corrected, current().points.single().bar)
        assertEquals(confirmedAt, current().savedAt)
        assertNull(current().restored)
        assertNull(current().usableBrief)
        assertEquals(listOf(listOf(corrected)), store.saved)
    }

    @Test
    fun newerVerifiedCheckpointVetoDoesNotClaimCorrectedPointsWereSaved() = runTest {
        val attempted = CompletableDeferred<List<BarV2>>()
        val store = object : Store() {
            override suspend fun save(key: String, demo: Boolean, through: LocalDate, bars: List<BarV2>): Long? {
                attempted.complete(bars)
                return null
            }
        }
        val corrected = bar.copy(close = 108)
        var online = true
        val repo = TerminalRepository(this, false, item, { cutoff }, listOf(item), DailyRecovery(store, ::series)) {
                _, _, _, _ ->
            if (!online) throw IOException()
            listOf(series(listOf(corrected)))
        }
        assertEquals(listOf(corrected), attempted.await())
        runCurrent()
        val confirmed = repo.market.value.quotes.getValue(item.key)
        assertEquals(corrected, confirmed.points.single().bar)
        assertEquals(brief, confirmed.usableBrief)
        assertNull(confirmed.savedAt)
        assertNull(confirmed.savedCursor)
        assertNull(confirmed.storageError)

        online = false
        repo.reload()
        runCurrent()
        val stale = repo.market.value.quotes.getValue(item.key)
        assertTrue(stale.previous)
        assertEquals(corrected, stale.points.single().bar)
        assertNull(stale.savedAt)
        assertNull(stale.restored)
        assertNull(stale.usableBrief)
    }

    @Test
    fun supersededDiskReadCannotPublishIntoDemoOrStartOldNetworkFetch() = runTest {
        val release = CompletableDeferred<Unit>()
        val store = object : Store() {
            override suspend fun read(key: String, demo: Boolean, through: LocalDate): DailyCheckpoint? {
                if (!demo) withContext(NonCancellable) { release.await() }
                return super.read(key, demo, through)
            }
        }
        val fresh = bar.copy(close = 108)
        val repo = TerminalRepository(this, false, item, { cutoff }, listOf(item), DailyRecovery(store, ::series)) {
                _, demo, _, _ ->
            assertTrue(demo)
            listOf(series(listOf(fresh)))
        }
        runCurrent()
        repo.reload(demo = true)
        release.complete(Unit)
        val quote = repo.market.first { it.study("d1")?.savedCursor != null }.study("d1")!!
        assertNull(quote.restored)
        assertEquals(fresh, quote.points.single().bar)
        assertEquals(listOf(listOf(fresh)), store.saved)
    }

    @Test
    fun diskFailureDoesNotReplaceFreshMarketDataOrClaimDurability() = runTest {
        val store = object : Store() {
            override suspend fun read(key: String, demo: Boolean, through: LocalDate) = throw IOException()
            override suspend fun save(key: String, demo: Boolean, through: LocalDate, bars: List<BarV2>) =
                throw IOException()
        }
        val repo = TerminalRepository(this, false, item, { cutoff }, listOf(item), DailyRecovery(store, ::series)) {
                _, _, _, _ -> listOf(series(listOf(bar)))
        }
        val quote = repo.market.first { !it.loading && it.study("d1")?.storageError != null }.study("d1")!!
        assertNull(quote.error)
        assertNull(quote.savedCursor)
        assertFalse(quote.previous)
        assertEquals(bar, quote.points.single().bar)
    }

    @Test
    fun reloadAfterFailedSaveDoesNotAttributePreviousRestoreTimeToConfirmedCorrection() = runTest {
        val store = object : Store() {
            override suspend fun save(key: String, demo: Boolean, through: LocalDate, bars: List<BarV2>): Long? =
                throw IOException()
        }
        val corrected = bar.copy(close = 108)
        var online = true
        val repo = TerminalRepository(this, false, item, { cutoff }, listOf(item), DailyRecovery(store, ::series)) {
                _, _, _, _ ->
            if (!online) throw IOException()
            listOf(series(listOf(corrected)))
        }
        val confirmed = repo.market.first { it.study("d1")?.storageError != null }.quotes.getValue(item.key)
        assertEquals(RestoredDay(bar.date, restoredAt), confirmed.restored)
        assertNull(confirmed.savedAt)

        online = false
        repo.reload()
        runCurrent()
        val stale = repo.market.value.quotes.getValue(item.key)
        assertTrue(stale.previous)
        assertEquals(corrected, stale.points.single().bar)
        assertNull(stale.savedAt)
        assertNull(stale.restored)
    }
}
