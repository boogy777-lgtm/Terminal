package com.boogy777.terminal

import kotlin.coroutines.AbstractCoroutineContextElement
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.terminal_ffi.LoadClassV1
import uniffi.terminal_ffi.LoadTicketV1
import uniffi.terminal_ffi.requestLoadV1

internal interface LoadAdmission {
    suspend fun <T> run(type: LoadClassV1, key: String, block: suspend () -> T): T
}

internal class LoadTimeoutException(type: LoadClassV1, key: String) :
    Exception("Load timed out: $type / $key")

internal class LoadRetiredException(type: LoadClassV1, key: String) :
    Exception("Load was retired: $type / $key")

internal class LoadTicketContext(val ticket: LoadTicketV1) :
    AbstractCoroutineContextElement(Key) {
    companion object Key : CoroutineContext.Key<LoadTicketContext>
}

internal object NativeLoads : LoadAdmission {
    private const val timeoutMs = 60_000L
    private const val pollMs = 25L
    private class Value<T>(val value: T)

    override suspend fun <T> run(type: LoadClassV1, key: String, block: suspend () -> T): T {
        check(currentCoroutineContext()[LoadTicketContext] == null) { "Nested load admission" }
        // Keep request, polling and ticket destruction off Main. The timeout covers the queue.
        return withContext(Dispatchers.IO) {
            val result = withTimeoutOrNull(timeoutMs) {
                requestLoadV1(type, key).use { ticket ->
                    var finished = false
                    try {
                        while (!ticket.admitted()) {
                            currentCoroutineContext().ensureActive()
                            delay(pollMs)
                        }
                        currentCoroutineContext().ensureActive()
                        val value = withContext(LoadTicketContext(ticket)) { block() }
                        currentCoroutineContext().ensureActive()
                        val publishable = ticket.finish(true)
                        finished = true
                        if (!publishable) throw LoadRetiredException(type, key)
                        Value(value)
                    } finally {
                        if (!finished) ticket.finish(false)
                    }
                }
            }
            if (result == null) throw LoadTimeoutException(type, key)
            result.value
        }
    }
}
