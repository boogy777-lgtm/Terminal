package com.boogy777.terminal

import java.io.IOException
import java.net.Proxy
import java.util.concurrent.TimeUnit
import okhttp3.OkHttpClient
import okhttp3.Request
import uniffi.terminal_ffi.OwnerBatchV1
import uniffi.terminal_ffi.OwnerFeedV1
import uniffi.terminal_ffi.OwnerUpdateV1
import uniffi.terminal_ffi.PendingAlertsV1
import uniffi.terminal_ffi.RemoteSnapshotV1
import uniffi.terminal_ffi.SnapshotV1Exception

private const val maxSnapshotBytes = 64 * 1024L

private val loopback by lazy {
    OkHttpClient.Builder()
        .proxy(Proxy.NO_PROXY)
        .followRedirects(false)
        .retryOnConnectionFailure(false)
        .callTimeout(3, TimeUnit.SECONDS)
        .build()
}

internal class AccessDenied : IOException()
internal class InvalidPublication : IOException()

internal data class OwnerPublication(val snapshot: RemoteSnapshotV1, val alerts: PendingAlertsV1?)

// One instance per feed/collection. Native owns validation and delta selection;
// this side reconstructs the full value before any flow conflation.
internal class OwnerFeedReader {
    var cursor: ULong? = null
        private set
    var snapshot: RemoteSnapshotV1? = null
        private set
    var resynced: Boolean = false
        private set

    fun reset() {
        cursor = null
    }

    fun accept(batch: OwnerBatchV1): RemoteSnapshotV1 {
        val previous = snapshot
        val update = batch.update
        val next = when (update) {
            is OwnerUpdateV1.Full -> update.snapshot
            OwnerUpdateV1.Unchanged -> {
                if (cursor == null || previous == null || batch.cursor != cursor) throw InvalidPublication()
                previous
            }
            is OwnerUpdateV1.Delta -> {
                if (cursor == null || previous == null || previous.seq == ULong.MAX_VALUE ||
                    update.seq != previous.seq + 1uL
                ) throw InvalidPublication()
                val changed = update.ema.associateBy { it.period }
                previous.copy(
                    seq = update.seq, asOf = update.asOf, availableAt = update.availableAt,
                    close = update.close, atr = update.atr, rsi = update.rsi,
                    ema = previous.ema.map { changed[it.period] ?: it },
                )
            }
        }
        cursor = batch.cursor
        snapshot = next
        resynced = previous != null && update is OwnerUpdateV1.Full
        return next
    }
}

// Keep the credential out of generated toString(), saved state, URLs and errors.
internal class OwnerClient(port: Int, private val token: String) {
    init {
        require(port in 1..65535 && token.length in 32..128 && token.all { it in '!'..'~' })
    }

    private val origin = "http://127.0.0.1:$port/v1"

    suspend fun fetch(feed: OwnerFeedV1, reader: OwnerFeedReader): OwnerPublication {
        val (bytes, offered) = get("snapshot")
        val batch = feed.nextBatch(reader.cursor, bytes)
        val snapshot = reader.accept(batch)
        if (!offered) return OwnerPublication(snapshot, null)
        // A tick can win the race between GETs. Never attach a page from a different snapshot.
        val alerts = try {
            feed.alerts(batch.cursor, get("alerts").first)
        } catch (e: AccessDenied) {
            throw e
        } catch (_: SnapshotV1Exception) {
            null
        } catch (_: IOException) {
            null
        }
        return OwnerPublication(snapshot, alerts)
    }

    private suspend fun get(resource: String): Pair<ByteArray, Boolean> {
        val request = Request.Builder().url("$origin/$resource")
            .header("Authorization", "Bearer $token")
            .header("Accept-Encoding", "identity")
            .build()
        return loopback.newCall(request).readResponse { response ->
            when (response.code) {
                401, 403 -> throw AccessDenied()
                503 -> throw IOException()
                200 -> Unit
                else -> throw InvalidPublication()
            }
            val body = response.body ?: throw InvalidPublication()
            val type = body.contentType()
            if (type?.type != "application" || type.subtype != "json" ||
                response.header("Content-Encoding") != null || body.contentLength() > maxSnapshotBytes
            ) throw InvalidPublication()
            val source = body.source()
            if (source.request(maxSnapshotBytes + 1)) throw InvalidPublication()
            // Capability only: never follow a URL supplied by the peer.
            source.readByteArray() to (response.header("Link") == "</v1/alerts>; rel=\"alerts\"")
        }
    }
}
