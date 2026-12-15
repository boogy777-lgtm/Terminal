package com.boogy777.terminal

import android.content.res.Resources
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.withContext
import uniffi.terminal_ffi.LoadClassV1

// A partially unavailable exchange must not prevent searching the other board.
internal class InstrumentDirectory(private val resources: Resources) {
    private fun read(id: Int) = resources.openRawResource(id).bufferedReader().use { it.readText() }
    private val shares by lazy { parseCatalog(read(R.raw.tqbr)) }
    private val futures by lazy { parseFutures(read(R.raw.rfud)) }
    var entries by mutableStateOf(emptyList<CatalogEntry>())
        private set
    var status by mutableStateOf("Загрузка каталога…")
        private set

    suspend fun refresh(demo: Boolean) {
        entries = withContext(Dispatchers.IO) { shares + futures }
        status = if (demo) "Встроенный каталог" else "Обновление MOEX…"
        if (demo) return
        val (stock, contracts) = withContext(Dispatchers.IO) {
            val data = MarketData()
            val a = async { fetch { NativeLoads.run(LoadClassV1.BACKGROUND, "catalog:shares") { data.loadCatalog() } } }
            val b = async { fetch { NativeLoads.run(LoadClassV1.BACKGROUND, "catalog:futures") { data.loadFutures() } } }
            a.await() to b.await()
        }
        entries = (stock ?: shares) + (contracts ?: futures)
        status = when {
            stock == null && contracts == null -> "Без связи · встроенный каталог"
            stock == null -> "Акции из встроенного каталога"
            contracts == null -> "Фьючерсы из встроенного каталога"
            else -> "MOEX"
        }
    }

    private suspend fun fetch(load: suspend () -> List<CatalogEntry>) = try {
        load()
    } catch (cancelled: CancellationException) {
        throw cancelled
    } catch (_: Exception) {
        null
    }
}
