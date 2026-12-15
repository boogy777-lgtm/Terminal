package com.boogy777.terminal

import android.util.AtomicFile
import okio.buffer
import okio.source
import uniffi.terminal_ffi.WorkspaceV1
import uniffi.terminal_ffi.WorkspaceWidgetV1
import uniffi.terminal_ffi.decodeWorkspaceV1
import uniffi.terminal_ffi.encodeWorkspaceV1
import uniffi.terminal_ffi.workspaceDemoBarsV1
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream

// Called serially on IO. Only the logical document is durable, never a renderer,
// a quote, an authentication credential or a runtime checkpoint.
internal class WorkspaceStore(file: File) {
    private val cache = AtomicFile(file)

    private fun read(input: InputStream): WorkspaceV1 {
        val bytes = input.source().buffer().use {
            if (it.request(65_537)) throw IOException("Workspace exceeds 64 KiB")
            it.readByteArray()
        }
        return decodeWorkspaceV1(bytes)
    }

    fun restore(): WorkspaceV1? {
        val input = try {
            cache.openRead()
        } catch (_: FileNotFoundException) {
            return null
        }
        return read(input)
    }

    fun importDocument(input: InputStream): WorkspaceV1 = save(read(input))

    fun save(document: WorkspaceV1): WorkspaceV1 {
        val bytes = encodeWorkspaceV1(document)
        val out = cache.startWrite()
        try {
            out.write(bytes)
            cache.finishWrite(out)
        } catch (e: IOException) {
            cache.failWrite(out)
            throw e
        }
        return document
    }

    fun export(document: WorkspaceV1, output: OutputStream) {
        output.use { it.write(encodeWorkspaceV1(document)) }
    }
}

internal suspend fun preview(widget: WorkspaceWidgetV1, reusable: WorkspacePreview.Chart?): WorkspacePreview {
    val overlays = when (widget.renderer) {
        "candles.fast" -> setOf(9, 21, 50)
        "candles.slow" -> setOf(100, 200)
        else -> return WorkspacePreview.Unsupported
    }
    if (widget.rendererVersion != 1.toUShort() || widget.output != "ohlcv" || widget.timeMode != "latest") {
        return WorkspacePreview.Unsupported
    }
    if (reusable != null) return reusable.copy(overlays = overlays)
    // Imported labels never authorize market access. A demo binding identifies
    // the same deterministic input as Desktop, independent of local watchlists.
    val bars = workspaceDemoBarsV1(widget.binding)
    return WorkspacePreview.Chart(ReviewBridge.review("d1", bars, periods).single(), overlays)
}
