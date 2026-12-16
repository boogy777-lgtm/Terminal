package com.boogy777.terminal

import android.graphics.Bitmap
import java.nio.ByteBuffer
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.terminal_ffi.ChartException
import uniffi.terminal_ffi.ChartStyleV1
import uniffi.terminal_ffi.IndicatorSeriesV1
import uniffi.terminal_ffi.IndicatorStepV1
import uniffi.terminal_ffi.PointV2
import uniffi.terminal_ffi.decodeIndicatorStudyV1
import uniffi.terminal_ffi.encodeIndicatorStudyV1
import uniffi.terminal_ffi.indicatorSeriesV1
import uniffi.terminal_ffi.indicatorStepsV1
import uniffi.terminal_ffi.renderChartV1

// Only reviewed data crosses this boundary. A cancelled view cannot start
// another native call while a previous raster or study still owns the worker.
internal object ChartModel {
    private val worker = Dispatchers.Default.limitedParallelism(1)
    data class Choice(val name: String, val acceptsPeriod: Boolean, val needsVolume: Boolean)
    data class Step(
        val name: String, val input: String? = null, val period: Int? = null, val inputLine: Int? = null,
    )
    data class Image(val bitmap: Bitmap, val left: Float, val width: Float)

    suspend fun indicators(): List<Choice> = withContext(worker) {
        indicatorStepsV1().map { Choice(it.name, it.acceptsPeriod, it.needsVolume) }
    }

    private fun inputs(steps: List<Step>) =
        steps.map { IndicatorStepV1(it.name, it.input, it.period?.toUInt()) }

    suspend fun decodeStudy(document: String): List<Step>? = withContext(worker) {
        try {
            decodeIndicatorStudyV1(document).map {
                Step(it.name, it.input, it.period?.toInt(), it.inputLine?.toInt())
            }
        } catch (_: ChartException) {
            null
        }
    }

    suspend fun encodeStudy(steps: List<Step>): String? = withContext(worker) {
        try {
            encodeIndicatorStudyV1(inputs(steps))
        } catch (_: ChartException) {
            null
        }
    }

    suspend fun render(points: List<PointV2>, style: ChartStyleV1) = withContext(worker) {
        val frame = renderChartV1(points, style)
        val bitmap = Bitmap.createBitmap(style.width.toInt(), style.height.toInt(), Bitmap.Config.ARGB_8888)
        bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(frame.rgba))
        Image(bitmap, frame.left, frame.width)
    }

    suspend fun study(steps: List<Step>, points: List<PointV2>) = withContext(worker) {
        try {
            Study(indicatorSeriesV1(inputs(steps), points.map { it.bar }))
        } catch (_: ChartException) {
            Study(null)
        }
    }

    class Study(private val series: IndicatorSeriesV1?) {
        val outputs: List<String> = series?.outputs?.map { it.name }.orEmpty()

        fun at(index: Int): String {
            val reading = series ?: return "Индикатор недоступен для этого ряда"
            if (index < 0 || reading.outputs.any { index >= it.values.size }) return "Свеча отсутствует"
            val values = reading.outputs.mapIndexed { i, line ->
                val shift = if (line.shift == 0) "" else " (сдвиг ${line.shift})"
                val number = line.values[index]?.let(::amount) ?: "—"
                "${if (reading.outputs.size == 1) "Значение" else "Линия ${i + 1}"}$shift $number"
            }.joinToString(" · ")
            val warmup = if (index.toUInt() < reading.warmup) {
                " · ${index + 1} из ${reading.warmup + 1u}"
            } else ""
            val warmupText = "\nПрогрев: ${reading.warmup} свечей$warmup"
            return "$values$warmupText"
        }
    }
}
