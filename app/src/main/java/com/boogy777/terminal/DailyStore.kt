package com.boogy777.terminal

import android.content.Context
import android.database.DatabaseUtils
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteOpenHelper
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import uniffi.terminal_ffi.BarV2
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import java.security.MessageDigest
import java.time.LocalDate
import java.time.format.DateTimeParseException
import kotlin.coroutines.CoroutineContext

internal data class DailyCheckpoint(val through: LocalDate, val savedAt: Long, val bars: List<BarV2>) {
    val cursor: String get() = bars.last().date
}

internal interface DailyCheckpoints {
    suspend fun read(key: String, demo: Boolean, through: LocalDate): DailyCheckpoint?
    // The committed row's timestamp, or null if a verified newer checkpoint wins.
    suspend fun save(key: String, demo: Boolean, through: LocalDate, bars: List<BarV2>): Long?
}

internal class DailyStore(
    context: Context,
    private val name: String = "daily-v1.db",
    private val now: () -> Long = System::currentTimeMillis,
) : DailyCheckpoints {
    private val app = context.applicationContext
    private val mutex = Mutex()

    override suspend fun read(key: String, demo: Boolean, through: LocalDate): DailyCheckpoint? = onIo {
        val encodedKey = keyBytes(key)
        val source = if (demo) 1 else 0
        database { it.checkpoint(key, source, encodedKey, minDay, through.toEpochDay()) }
    }

    override suspend fun save(
        key: String, demo: Boolean, through: LocalDate, bars: List<BarV2>,
    ): Long? = onIo { operation ->
        val encodedKey = keyBytes(key)
        val source = if (demo) 1 else 0
        val day = through.toEpochDay()
        val payload = encode(day, bars)
        operation.ensureActive()
        database { db ->
            db.beginTransaction()
            try {
                // Only a verified newer checkpoint blocks replacement. Bad metadata cannot pin a row.
                if (day < maxDay && db.checkpoint(key, source, encodedKey, day + 1, maxDay) != null) return@database null
                val savedAt = now()
                val digest = digest(encodedKey, source, day, savedAt, payload)
                db.execSQL(
                    """INSERT OR REPLACE INTO daily_checkpoint
                        (instrument, demo, through_day, saved_at, payload, digest) VALUES (?, ?, ?, ?, ?, ?)""",
                    arrayOf(key, source, day, savedAt, payload, digest),
                )
                // New rowids order successful saves independently of wall-clock changes.
                db.execSQL(
                    """DELETE FROM daily_checkpoint WHERE id IN (
                        SELECT id FROM daily_checkpoint ORDER BY id DESC LIMIT -1 OFFSET $maxEntries
                    )""",
                )
                operation.ensureActive() // Nothing suspends between SQLite begin and end.
                db.setTransactionSuccessful()
                savedAt
            } finally {
                db.endTransaction()
            }
        }
    }

    private suspend fun <T> onIo(block: (CoroutineContext) -> T): T = withContext(Dispatchers.IO) {
        mutex.withLock {
            val operation = currentCoroutineContext()
            operation.ensureActive()
            block(operation)
        }
    }

    private inline fun <T> database(block: (SQLiteDatabase) -> T): T {
        val file = app.getDatabasePath(name)
        val oversizedSidecar = listOf("-journal", "-wal", "-shm").any {
            File(file.path + it).length() > 2 * maxDatabaseBytes
        }
        if (file.length() > maxDatabaseBytes || oversizedSidecar) {
            throw IOException("Daily checkpoint database exceeds its size limit")
        }
        // SQLiteOpenHelper has close() but is not AutoCloseable on Android 7.
        val helper = DailyDatabase(app, name)
        return try {
            block(helper.writableDatabase)
        } finally {
            helper.close()
        }
    }
}

private const val version = 1
private const val maxEntries = 16
private const val maxBars = 16_384
private const val maxKeyBytes = 256
private const val maxDatabaseBytes = 16L * 1024 * 1024
private const val barBytes = 6 * Long.SIZE_BYTES
private val minDay = LocalDate.MIN.toEpochDay()
private val maxDay = LocalDate.MAX.toEpochDay()
private const val validPayload = "typeof(payload) = 'blob' AND length(payload) BETWEEN $barBytes AND ${barBytes * maxBars}" +
    " AND length(payload) % $barBytes = 0"
private const val validDigest = "typeof(digest) = 'blob' AND length(digest) = 32"
private val codecId = "terminal.android.daily-d1-input/v$version/sha256".toByteArray(Charsets.US_ASCII)

private fun SQLiteDatabase.checkpoint(
    key: String, source: Int, encodedKey: ByteArray, firstDay: Long, lastDay: Long,
): DailyCheckpoint? = rawQuery(
    """SELECT through_day, saved_at, payload, digest FROM daily_checkpoint
        WHERE instrument = ? AND demo = ? AND through_day BETWEEN ? AND ?
        AND typeof(through_day) = 'integer' AND typeof(saved_at) = 'integer'
        AND $validPayload AND $validDigest LIMIT 1""",
    arrayOf(key, source.toString(), firstDay.toString(), lastDay.toString()),
).use { row ->
    if (!row.moveToFirst()) return@use null
    val day = row.getLong(0)
    val savedAt = row.getLong(1)
    val payload = row.getBlob(2)
    if (!MessageDigest.isEqual(digest(encodedKey, source, day, savedAt, payload), row.getBlob(3))) return@use null
    val bars = decode(day, payload) ?: return@use null
    DailyCheckpoint(LocalDate.ofEpochDay(day), savedAt, bars)
}

private class DailyDatabase(context: Context, name: String) :
    SQLiteOpenHelper(context, name, null, version, { /* Propagate corruption instead of deleting the files. */ }) {
    override fun onConfigure(db: SQLiteDatabase) {
        db.disableWriteAheadLogging()
        val mode = DatabaseUtils.stringForQuery(db, "PRAGMA journal_mode=DELETE", null)
        if (!mode.equals("delete", ignoreCase = true)) throw IOException("Cannot set daily checkpoint journal mode")
        db.execSQL("PRAGMA synchronous=FULL")
        if (db.setMaximumSize(maxDatabaseBytes) > maxDatabaseBytes) {
            throw IOException("Daily checkpoint database exceeds its size limit")
        }
    }

    override fun onCreate(db: SQLiteDatabase) = db.execSQL(
        """CREATE TABLE daily_checkpoint (
            id INTEGER PRIMARY KEY,
            instrument TEXT NOT NULL CHECK(length(CAST(instrument AS BLOB)) BETWEEN 1 AND $maxKeyBytes),
            demo INTEGER NOT NULL CHECK(demo IN (0, 1)),
            through_day INTEGER NOT NULL CHECK(typeof(through_day) = 'integer' AND through_day BETWEEN $minDay AND $maxDay),
            saved_at INTEGER NOT NULL CHECK(typeof(saved_at) = 'integer'),
            payload BLOB NOT NULL CHECK($validPayload),
            digest BLOB NOT NULL CHECK($validDigest),
            UNIQUE(instrument, demo)
        )""",
    )

    override fun onUpgrade(db: SQLiteDatabase, oldVersion: Int, newVersion: Int) {
        throw IOException("Unsupported daily checkpoint schema $oldVersion → $newVersion")
    }
}

private fun keyBytes(key: String): ByteArray {
    require(key.length in 1..maxKeyBytes && '\u0000' !in key) { "Invalid checkpoint instrument key" }
    return key.toByteArray(Charsets.UTF_8).also {
        require(it.size <= maxKeyBytes && it.toString(Charsets.UTF_8) == key) { "Invalid checkpoint instrument key" }
    }
}

// Canonical d1 inputs: big-endian epoch day and five signed i64s per bar. Minute is always zero.
private fun encode(through: Long, bars: List<BarV2>): ByteArray {
    val count = bars.size
    require(count in 1..maxBars) { "Daily checkpoint needs 1..$maxBars bars" }
    val buffer = ByteBuffer.allocate(count * barBytes)
    var previous = minDay - 1
    for (bar in bars) {
        val raw = bar.date
        require(raw.length in 10..16 && bar.minute == 0) { "Invalid daily checkpoint bar" }
        val date = try {
            LocalDate.parse(raw)
        } catch (e: DateTimeParseException) {
            throw IllegalArgumentException("Invalid daily checkpoint date", e)
        }
        val day = date.toEpochDay()
        require(date.toString() == raw && day > previous && day <= through) { "Invalid daily checkpoint date order" }
        buffer.putLong(day).putLong(bar.open).putLong(bar.high).putLong(bar.low).putLong(bar.close).putLong(bar.volume)
        previous = day
    }
    check(!buffer.hasRemaining()) { "Daily checkpoint inputs changed during save" }
    return buffer.array()
}

private fun decode(through: Long, payload: ByteArray): List<BarV2>? {
    val buffer = ByteBuffer.wrap(payload)
    val bars = ArrayList<BarV2>(payload.size / barBytes)
    var previous = minDay - 1
    while (buffer.hasRemaining()) {
        val day = buffer.long
        if (day <= previous || day > through) return null
        bars += BarV2(LocalDate.ofEpochDay(day).toString(), 0, buffer.long, buffer.long, buffer.long, buffer.long, buffer.long)
        previous = day
    }
    return bars
}

private fun digest(key: ByteArray, source: Int, through: Long, savedAt: Long, payload: ByteArray): ByteArray =
    MessageDigest.getInstance("SHA-256").run {
        update(codecId)
        update(ByteBuffer.allocate(2 * Int.SIZE_BYTES + 2 * Long.SIZE_BYTES)
            .putInt(key.size).putInt(source).putLong(through).putLong(savedAt).array())
        update(key)
        digest(payload)
    }
