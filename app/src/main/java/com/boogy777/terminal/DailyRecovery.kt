package com.boogy777.terminal

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.ReviewedSeriesV1
import java.time.LocalDate

// A checkpoint stores confirmed inputs. Each restore leases a new native subscription.
internal class DailyRecovery(
    private val store: DailyCheckpoints,
    private val replay: suspend (List<BarV2>) -> ReviewedSeriesV1 = { bars ->
        ReviewBridge.review("d1", bars, periods).single { it.timeframe == "d1" }
    },
) {
    suspend fun restore(key: String, demo: Boolean, through: LocalDate): Quote? {
        return try {
            val saved = store.read(key, demo, through) ?: return null
            val series = replay(saved.bars)
            check(series.timeframe == "d1" && series.points.last().bar.date == saved.cursor)
            // Until the source confirms its current window there is only a restore origin, not a confirmed save.
            Quote(series.points, restored = RestoredDay(saved.cursor, saved.savedAt))
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            Quote(storageError = "Не удалось восстановить историю")
        }
    }

    suspend fun save(key: String, demo: Boolean, through: LocalDate, quote: Quote): Long? {
        val bars = withContext(Dispatchers.Default) { quote.points.map { it.bar } }
        return store.save(key, demo, through, bars)
    }
}
