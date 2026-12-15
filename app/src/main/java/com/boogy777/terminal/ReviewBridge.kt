package com.boogy777.terminal

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.buffer
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.flow.fold
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.ReviewFacadeV1
import uniffi.terminal_ffi.ReviewJobV1
import uniffi.terminal_ffi.ReviewUpdateV1
import uniffi.terminal_ffi.ReviewedSeriesV1
import java.util.concurrent.atomic.AtomicLong

internal object ReviewBridge {
    // The application owns the facade; each collection owns only its subscription.
    // Lazy so injecting a repository fetch in JVM tests never loads the native library.
    private val facade by lazy { ReviewFacadeV1() }
    private val nextGeneration = AtomicLong()
    private const val pollIntervalMs = 25L

    suspend fun review(source: String, bars: List<BarV2>, periods: List<Int>): List<ReviewedSeriesV1> =
        batches(source, bars, periods).fold(mutableListOf()) { result, batch ->
            result.apply { addAll(batch) }
        }

    private fun batches(source: String, bars: List<BarV2>, periods: List<Int>) = flow {
        currentCoroutineContext().ensureActive()
        facade.subscribe().use { subscription ->
            var submitted: ReviewJobV1? = null
            try {
                currentCoroutineContext().ensureActive()
                val generation = nextGeneration.incrementAndGet().toULong()
                val ticket = currentCoroutineContext()[LoadTicketContext]?.ticket
                val job = if (ticket == null) subscription.submit(generation, source, bars, periods)
                    else subscription.submitAdmitted(generation, source, bars, periods, ticket)
                submitted = job
                check(job.generation == generation)
                while (true) {
                    currentCoroutineContext().ensureActive()
                    val batch = subscription.nextBatch(job, UInt.MAX_VALUE)
                    // Neither an invalid cursor nor a previous generation may reach the UI.
                    if (batch.job != job) throw CancellationException("Stale native review job")
                    when (val update = batch.update) {
                        ReviewUpdateV1.Pending, ReviewUpdateV1.Running -> delay(pollIntervalMs)
                        is ReviewUpdateV1.Batch -> {
                            emit(update.series)
                            if (!update.hasMore) return@flow
                        }
                        is ReviewUpdateV1.Failed -> error(update.reason)
                        ReviewUpdateV1.Cancelled, ReviewUpdateV1.Superseded, ReviewUpdateV1.Stopped ->
                            throw CancellationException("Native review stopped")
                        ReviewUpdateV1.Consumed -> error("Native review was already consumed")
                    }
                }
            } finally {
                try {
                    submitted?.let(subscription::cancel)
                } finally {
                    subscription.stop()
                }
            }
        }
    }.flowOn(Dispatchers.Default).buffer(0)
}
