package com.boogy777.terminal

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.terminal_ffi.LoadClassV1

@OptIn(ExperimentalCoroutinesApi::class)
class LoadAdmissionTest {
    private val transparentAdmission = object : LoadAdmission {
        override suspend fun <T> run(type: LoadClassV1, key: String, block: suspend () -> T): T = block()
    }

    @Test
    fun backgroundDailyCannotOccupyStudyPermitsAndSelectionCanJumpItsQueue() = runTest {
        val watchlist = instruments.take(4)
        assertEquals(4, watchlist.size)
        val release = CompletableDeferred<Unit>()
        val started = mutableListOf<Pair<String, String>>()
        val repository = TerminalRepository(
            this, false, watchlist.first(), initialWatchlist = watchlist,
            admission = transparentAdmission,
        ) { item, _, source, _ ->
            started += item.key to source
            if (source == "d1" && item != watchlist.first() && item != watchlist.last()) release.await()
            emptyList()
        }
        try {
            runCurrent()
            assertEquals(1, started.count { it.second == "d1" && it.first != watchlist.first().key })
            repository.request("w1")
            repository.request("h1")
            runCurrent()
            assertTrue(started.contains(watchlist.first().key to "w1"))
            assertTrue(started.contains(watchlist.first().key to "h1"))
            repository.select(watchlist.last())
            runCurrent()
            assertTrue(started.contains(watchlist.last().key to "d1"))
        } finally {
            release.complete(Unit)
        }
        advanceUntilIdle()
    }
}
