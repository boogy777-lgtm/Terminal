package com.boogy777.terminal

import android.database.sqlite.SQLiteConstraintException
import android.database.sqlite.SQLiteDatabase
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.BarV2
import java.time.LocalDate
import java.util.UUID

// AT-37 / AT-48, round 8: real Android SQLite, app-private disposable database only.
@RunWith(AndroidJUnit4::class)
class DailyStoreTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val name = "daily-test-${UUID.randomUUID()}.db"
    private val through = LocalDate.of(2026, 3, 5)
    private val yesterday = through.minusDays(1)
    private val store = DailyStore(context, name)

    @After
    fun cleanUp() {
        context.deleteDatabase(name)
    }

    @Test
    fun reopensAtOrBeforeRequestedCutoffWithAnExactCursorAndSourceIsolation() = runBlocking<Unit> {
        assertFalse(context.getDatabasePath(name).exists())
        val bars = listOf(BarV2(yesterday.toString(), 0, Long.MIN_VALUE, Long.MAX_VALUE, -33, 2, 9_007_199_254_740_993L))
        val committedAt = checkNotNull(store.save("SBER", false, through, bars))
        store.save("SBER", true, through, listOf(bar(through, 250)))
        store.save("RFUD:SBER", false, through, listOf(bar(through, 375)))

        val reopened = DailyStore(context, name)
        val saved = checkNotNull(reopened.read("SBER", false, through))
        assertEquals(through, saved.through)
        assertEquals(yesterday.toString(), saved.cursor)
        assertEquals(bars, saved.bars)
        assertTrue(committedAt > 0)
        assertEquals(committedAt, saved.savedAt)
        assertEquals(saved, reopened.read("SBER", false, through.plusDays(2)))
        assertNull(reopened.read("SBER", false, yesterday))
        assertNull(reopened.read("RFUD:SBER", true, through))
        assertEquals(listOf(bar(through, 250)), reopened.read("SBER", true, through)?.bars)
        assertEquals(listOf(bar(through, 375)), reopened.read("RFUD:SBER", false, through)?.bars)

        assertNull(reopened.save("SBER", false, yesterday, listOf(bar(yesterday, 50))))
        assertEquals(saved, reopened.read("SBER", false, through))
    }

    @Test
    fun sameCutoffCorrectionReturnsTheTimestampOfTheReplacedSqliteRow() = runBlocking<Unit> {
        var clockMs = 1234L
        val timed = DailyStore(context, name) { clockMs }
        val first = listOf(bar(yesterday))
        val firstAt = timed.save("SBER", false, through, first)
        assertEquals(clockMs, firstAt)
        assertEquals(DailyCheckpoint(through, clockMs, first), store.read("SBER", false, through))

        clockMs += 24 * 60 * 60 * 1000L
        val corrected = listOf(bar(yesterday, 108))
        val correctedAt = timed.save("SBER", false, through, corrected)
        assertEquals(clockMs, correctedAt)
        assertEquals(DailyCheckpoint(through, clockMs, corrected), store.read("SBER", false, through))
    }

    @Test
    fun rejectsInvalidInputsAndRoundTripsMaximumHistory() = runBlocking {
        val bars = List(16_384) { index -> bar(through.minusDays(16_383L - index)) }
        store.save("SBER", false, through, bars)
        val saved = checkNotNull(store.read("SBER", false, through))
        assertEquals(bars, saved.bars)

        val invalid = listOf(
            emptyList(),
            bars + bar(through),
            listOf(bar(through), bar(yesterday)),
            listOf(bar(through), bar(through)),
            listOf(bar(through.plusDays(1))),
            listOf(bar(through).copy(date = "2026-02-29")),
            listOf(bar(through).copy(minute = 1)),
        )
        for ((index, candidate) in invalid.withIndex()) {
            try {
                store.save("SBER", false, through, candidate)
                fail("Invalid daily checkpoint case $index was accepted")
            } catch (_: IllegalArgumentException) {
                // Rejected before writing.
            }
        }
        assertEquals(saved, store.read("SBER", false, through))
    }

    @Test
    fun treatsTamperedMetadataAndOversizedRowsAsMisses() = runBlocking<Unit> {
        val bars = listOf(bar(through))
        store.save("SBER", false, through, bars)
        edit { it.execSQL("UPDATE daily_checkpoint SET through_day = through_day + 1") }
        assertNull(store.read("SBER", false, through.plusDays(1)))
        // Corrupt newer metadata must not veto an actual commit.
        val committedAt = checkNotNull(store.save("SBER", false, through, bars))
        assertEquals(DailyCheckpoint(through, committedAt, bars), store.read("SBER", false, through))
        edit { it.execSQL("UPDATE daily_checkpoint SET payload = zeroblob(length(payload))") }
        assertNull(store.read("SBER", false, through))
        store.save("SBER", false, through, bars)
        edit {
            it.execSQL("PRAGMA ignore_check_constraints = ON")
            it.execSQL("UPDATE daily_checkpoint SET payload = zeroblob(2500000)")
        }
        assertNull(store.read("SBER", false, through))
        store.save("SBER", false, through, bars)
        assertEquals(bars, store.read("SBER", false, through)?.bars)
    }

    @Test
    fun evictsByLastSuccessfulSaveAndRollsBackWhenEvictionFails() = runBlocking {
        val bars = listOf(bar(through))
        repeat(16) { store.save("key-$it", false, through, bars) }
        store.save("key-0", false, through, bars) // Refresh the oldest entry.
        edit {
            it.execSQL(
                """CREATE TRIGGER reject_eviction BEFORE DELETE ON daily_checkpoint
                    WHEN OLD.instrument = 'key-1'
                    BEGIN SELECT RAISE(ABORT, 'test eviction failure'); END""",
            )
        }
        try {
            store.save("new", false, through, bars)
            fail("Expected the eviction trigger to abort the write")
        } catch (_: SQLiteConstraintException) {
            // The trigger aborts DELETE only; the transaction must undo the previous INSERT.
        }
        val reopened = DailyStore(context, name)
        assertNull(reopened.read("new", false, through))
        repeat(16) { assertEquals(bars, reopened.read("key-$it", false, through)?.bars) }

        edit { it.execSQL("DROP TRIGGER reject_eviction") }
        reopened.save("new", false, through, bars)
        assertNull(reopened.read("key-1", false, through))
        assertEquals(bars, reopened.read("key-0", false, through)?.bars)
        assertEquals(bars, reopened.read("new", false, through)?.bars)
    }

    @Test
    fun cancelledWriterDoesNotPublish() = runBlocking {
        store.save("SBER", false, yesterday, listOf(bar(yesterday)))
        val before = store.read("SBER", false, through)
        val writer = launch {
            val caller = currentCoroutineContext()
            val cancellingBars = object : AbstractList<BarV2>() {
                override val size = 1
                override fun get(index: Int): BarV2 = bar(through).also { caller.cancel() }
            }
            store.save("SBER", false, through, cancellingBars)
        }
        writer.join()
        assertTrue(writer.isCancelled)
        assertEquals(before, store.read("SBER", false, through))
    }

    private fun edit(block: (SQLiteDatabase) -> Unit) {
        SQLiteDatabase.openDatabase(context.getDatabasePath(name).path, null, SQLiteDatabase.OPEN_READWRITE).use(block)
    }

    private fun bar(day: LocalDate, close: Long = 105) = BarV2(day.toString(), 0, 100, close, 90, close, 123)
}
