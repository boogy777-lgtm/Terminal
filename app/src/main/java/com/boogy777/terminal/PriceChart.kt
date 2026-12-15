package com.boogy777.terminal

import android.graphics.Paint
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroid
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.layout.Spacer
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.*
import androidx.compose.ui.graphics.*
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.AwaitPointerEventScope
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.sp
import kotlin.math.abs
import kotlin.math.round
import kotlin.math.roundToInt
import uniffi.terminal_ffi.PointV2
import uniffi.terminal_ffi.BriefV1

// Fractional bar coordinates: bar i occupies [i, i + 1), with its wick at i + 0.5.
private data class Window(val start: Float, val span: Float) {
    val first = start.roundToInt()
    val last = (start + span).roundToInt() - 1

    fun transform(anchor: Float, pan: Float, zoom: Float, count: Int): Window {
        val next = (span / zoom).coerceIn(minOf(10f, count.toFloat()), count.toFloat())
        val left = start + anchor.coerceIn(0f, 1f) * (span - next) - pan * next
        return Window(left.coerceIn(0f, count - next), next)
    }
}

private class Plot(width: Float, axis: Float, dp: Float) {
    val right = if (width >= 132 * dp) width - minOf(axis, width * .40f) else width
    val edge = minOf(right * .1f, 8 * dp)
    val pixels = (right - edge * 2).coerceAtLeast(1f)
    private val initial = (pixels / (5.4f * dp)).roundToInt().coerceIn(32, 72)

    fun initialWindow(count: Int, anchor: Int): Window {
        val span = minOf(count, initial).toFloat()
        val recent = count - span
        val start = if (anchor >= 0 && anchor < recent) (anchor - span / 2).coerceIn(0f, recent) else recent
        return Window(start, span)
    }

    fun fraction(x: Float) = (x - edge) / pixels
    fun index(x: Float, window: Window) =
        (window.start + fraction(x) * window.span).toInt().coerceIn(window.first, window.last)
}

private enum class Gesture { Pending, Tap, Inspect, Transform, Yield }

// Leave down and sub-slop motion unconsumed. A vertical drag belongs to the scrolling parent.
private suspend fun AwaitPointerEventScope.awaitIntent(origin: Offset): Gesture {
    val slop = viewConfiguration.touchSlop
    return withTimeoutOrNull(viewConfiguration.longPressTimeoutMillis) {
        var intent = Gesture.Pending
        while (intent == Gesture.Pending) {
            if (awaitPointerEvent(PointerEventPass.Final).changes.any { it.isConsumed }) {
                return@withTimeoutOrNull Gesture.Yield
            }
            val changes = awaitPointerEvent().changes
            val pointer = changes.first()
            val delta = pointer.position - origin
            intent = when {
                changes.any { it.isConsumed } -> Gesture.Yield
                changes.size > 1 -> Gesture.Transform
                abs(delta.y) > slop && abs(delta.y) >= abs(delta.x) -> Gesture.Yield
                abs(delta.x) > slop -> Gesture.Transform
                !pointer.pressed -> Gesture.Tap
                else -> Gesture.Pending
            }
        }
        intent
    } ?: Gesture.Inspect
}

private val months = arrayOf("янв", "фев", "мар", "апр", "май", "июн", "июл", "авг", "сен", "окт", "ноя", "дек")
private data class Stamp(val short: String, val dated: String, val full: String)

private fun stamp(point: PointV2, timeframe: String): Stamp {
    val iso = point.bar.date
    val year = iso.take(4)
    val month = months[iso.substring(5, 7).toInt() - 1]
    val day = "${iso.takeLast(2).toInt()} $month"
    return when (timeframe) {
        "mo1" -> "$month $year".let { Stamp(it, it, it) }
        "w1", "d1" -> Stamp(day, day, "$day $year")
        else -> {
            val minute = point.bar.minute
            val time = "${(minute / 60).toString().padStart(2, '0')}:${(minute % 60).toString().padStart(2, '0')}"
            Stamp(time, "$day $time", "$day $year $time")
        }
    }
}

private fun PointV2.emaAt(slot: Int) = ema.getOrNull(slot)?.takeIf { it.isFinite() }

private class PriceScale(
    val first: Int,
    val last: Int,
    points: List<PointV2>,
    overlays: IntArray,
    divisions: Int,
) {
    val close = points[last].bar.close.toDouble()
    val quote = price(close)
    val maxVolume: Long
    val floor: Double
    val span: Double
    val ticks: Array<String>

    init {
        var low = Double.POSITIVE_INFINITY
        var high = Double.NEGATIVE_INFINITY
        var volume = 1L
        for (i in first..last) {
            val point = points[i]
            low = minOf(low, point.bar.low.toDouble())
            high = maxOf(high, point.bar.high.toDouble())
            volume = maxOf(volume, point.bar.volume)
            for (slot in overlays) {
                val value = point.emaAt(slot) ?: continue
                low = minOf(low, value)
                high = maxOf(high, value)
            }
        }
        maxVolume = volume
        span = maxOf(if (high > low) high - low else abs(high) * .01, 4.0)
        floor = low - (span - (high - low)) / 2
        val unit = if (span >= 1_000) 100.0 else 1.0
        ticks = Array(divisions + 1) { j ->
            price(round((floor + span * j / divisions) / unit) * unit)
        }
    }
}

@Composable
internal fun PriceChart(
    points: List<PointV2>,
    timeframe: String,
    enabled: Set<Int>,
    selected: Int,
    brief: BriefV1?,
    onInspect: (Int) -> Unit,
    modifier: Modifier = Modifier,
    onReset: (() -> Unit)? = null,
) {
    val colors = ink
    val currentSelection by rememberUpdatedState(selected)
    val select by rememberUpdatedState(onInspect)
    val resetSelection by rememberUpdatedState(onReset)
    val count = points.size
    // Both drawing and hit testing must start on the linked candle, even far back in the calendar.
    var anchor by remember(timeframe, points) { mutableIntStateOf(selected) }
    var viewport by remember(timeframe, points) { mutableStateOf<Window?>(null) }
    fun reset() {
        anchor = -1
        viewport = null
        val callback = resetSelection
        if (callback != null) callback() else select(-1)
    }
    val overlays = remember(enabled) { periods.indices.filter { periods[it] in enabled }.toIntArray() }
    val density = LocalDensity.current
    val dp = density.density
    val paint = remember(density) {
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            textSize = with(density) { 12.sp.toPx() }
            textAlign = Paint.Align.CENTER
        }
    }
    // Keep the price gutter fixed as prices change, so the pinch anchor cannot jump.
    val axis = remember(paint, dp) { paint.measureText("88\u00a0888,8888") + 12 * dp }
    val frame = modifier.background(colors.surface).semantics {
        contentDescription = "Свечной график и объём, ${frameDescription(frames.getValue(timeframe))}"
        onClick("Вернуть последние свечи и сбросить масштаб") {
            reset()
            true
        }
    }
    val input = if (count == 0) frame else frame.pointerInput(timeframe, count, axis, dp) {
        awaitEachGesture {
            val down = awaitFirstDown()
            val plot = Plot(size.width.toFloat(), axis, dp)
            var window = viewport ?: plot.initialWindow(count, anchor)
            var intent = awaitIntent(down.position)
            if (intent == Gesture.Yield) return@awaitEachGesture
            var inspected = currentSelection
            if (intent == Gesture.Tap) {
                val up = currentEvent.changes.first()
                up.consume()
                if (up.position.x >= plot.right) {
                    reset()
                } else {
                    val i = plot.index(up.position.x, window)
                    select(if (i == inspected) -1 else i)
                }
                return@awaitEachGesture
            }
            while (true) {
                val event = currentEvent
                val changes = event.changes
                if (changes.any { it.isConsumed }) break
                if (changes.size > 1) intent = Gesture.Transform
                if (intent == Gesture.Inspect) {
                    val i = plot.index(changes.first().position.x, window)
                    if (i != inspected) {
                        inspected = i
                        select(i)
                    }
                } else if (changes.any { it.pressed && it.previousPressed }) {
                    val before = event.calculateCentroid(useCurrent = false).x
                    val pan = (event.calculateCentroid().x - before) / plot.pixels
                    window = window.transform(plot.fraction(before), pan, event.calculateZoom(), count)
                    viewport = window
                    if (inspected >= 0 && inspected !in window.first..window.last) {
                        inspected = -1
                        select(-1)
                    }
                }
                changes.forEach { it.consume() }
                if (changes.none { it.pressed }) break
                awaitPointerEvent()
            }
        }
    }

    Spacer(input.drawWithCache {
        val plot = Plot(size.width, axis, dp)
        val line = Path()
        val stroke = Stroke(1.5f * dp)
        val dash = PathEffect.dashPathEffect(floatArrayOf(4 * dp, 3 * dp))
        val grid = colors.grid
        val cursor = colors.cursor
        // Format only dates actually drawn, rather than all bars on every data change.
        val stamps = arrayOfNulls<Stamp>(count)
        fun dateAt(i: Int) = stamps[i] ?: stamp(points[i], timeframe).also { stamps[i] = it }
        val tagHeight = paint.descent() - paint.ascent() + 6 * dp
        val baseline = (paint.ascent() + paint.descent()) / 2
        val right = plot.right
        val gutter = size.width - right
        val axisX = right + gutter / 2
        val showDates = size.height >= 4 * tagHeight && right > 44 * dp
        val base = size.height - if (showDates) tagHeight + 5 * dp else 0f
        val top = minOf(tagHeight * .65f, base * .15f)
        val bottom = base * .77f
        val showPrices = gutter > 0 && top >= tagHeight / 2
        val divisions = ((bottom - top) / tagHeight).toInt().coerceIn(1, 4)
        // Data, overlays and dimensions invalidate the draw cache. Cursor motion does not.
        var cachedScale: PriceScale? = null

        fun DrawScope.label(text: String, cx: Float, cy: Float, limit: Float, fill: Color? = null) {
            val width = paint.measureText(text)
            val box = minOf(width + 10 * dp, limit)
            if (box <= 10 * dp) return
            if (fill != null) {
                drawRoundRect(fill, Offset(cx - box / 2, cy - tagHeight / 2), Size(box, tagHeight), CornerRadius(4 * dp))
            }
            paint.color = (if (fill == null) colors.muted else colors.surface).toArgb()
            paint.textScaleX = minOf(1f, (box - 10 * dp) / width)
            drawContext.canvas.nativeCanvas.drawText(text, cx, cy - baseline, paint)
            paint.textScaleX = 1f
        }
        onDrawBehind {
            if (size.minDimension < 24 * dp) return@onDrawBehind
            if (count == 0) {
                if (size.height >= tagHeight && size.width >= paint.measureText("Нет данных")) {
                    label("Нет данных", center.x, center.y, size.width)
                }
                return@onDrawBehind
            }
            val window = viewport ?: plot.initialWindow(count, anchor)
            val first = window.first
            val last = window.last
            val inspected = currentSelection.takeIf { it in first..last }
            val scale = cachedScale?.takeIf { it.first == first && it.last == last }
                ?: PriceScale(first, last, points, overlays, divisions).also { cachedScale = it }
            val step = plot.pixels / window.span
            fun x(i: Int) = plot.edge + (i + .5f - window.start) * step
            fun y(value: Double) = bottom - ((value - scale.floor) / scale.span).toFloat() * (bottom - top)
            fun color(i: Int) = if (points[i].bar.close >= points[i].bar.open) colors.up else colors.down
            val lastY = y(scale.close)
            val chosenY = inspected?.let { y(points[it].bar.close.toDouble()) }
            for (j in 0..divisions) {
                val cy = bottom - (bottom - top) * j / divisions
                drawLine(grid, Offset(0f, cy), Offset(right, cy), dp * .65f)
                if (showPrices && abs(cy - lastY) > tagHeight &&
                    (chosenY == null || abs(cy - chosenY) > tagHeight)) {
                    label(scale.ticks[j], axisX, cy, gutter)
                }
            }
            if (showDates) {
                val start = points[first].bar.date
                val end = points[last].bar.date
                val sameYear = start.regionMatches(0, end, 0, 4)
                fun tick(i: Int) = when {
                    start == end -> dateAt(i).short
                    sameYear -> dateAt(i).dated
                    else -> dateAt(i).full
                }
                val dateY = size.height - tagHeight / 2
                fun width(text: String) = minOf(right, paint.measureText(text) + 14 * dp)
                fun centerX(i: Int, w: Float) = x(i).coerceIn(w / 2, right - w / 2)
                val chosen = inspected?.let { dateAt(it).full }
                val tag = if (chosen != null) width(chosen) else 0f
                val tagX = if (inspected != null) centerX(inspected, tag) else -right
                val slots = minOf(5, last - first + 1, (right / width(tick(last))).toInt().coerceAtLeast(1))
                var previous = 0f
                repeat(slots) { j ->
                    val i = if (slots == 1) last else first + (j * (last - first).toFloat() / (slots - 1)).roundToInt()
                    val text = tick(i)
                    val w = width(text)
                    val cx = centerX(i, w)
                    if (cx - w / 2 >= previous && abs(cx - tagX) >= (w + tag) / 2) {
                        drawLine(grid, Offset(x(i), top), Offset(x(i), base), dp * .65f)
                        label(text, cx, dateY, w)
                        previous = cx + w / 2
                    }
                }
                if (chosen != null) label(chosen, tagX, dateY, tag, cursor)
            }

            // These levels belong only to the latest observation. Never paint them on a historical viewport.
            if (brief != null && last == count - 1) {
                val left = (x(count - 21) - step / 2).coerceAtLeast(0f)
                val upper = y(brief.upper.toDouble())
                val lower = y(brief.lower.toDouble())
                val startY = upper.coerceIn(top, bottom)
                val endY = lower.coerceIn(top, bottom)
                drawRect(colors.accent.copy(alpha = .085f), Offset(left, startY), Size(right - left, endY - startY))
                val edge = colors.accent.copy(alpha = .78f)
                if (upper in top..bottom) drawLine(edge, Offset(left, upper), Offset(right, upper), dp)
                if (lower in top..bottom) drawLine(edge, Offset(left, lower), Offset(right, lower), dp)
            }
            val body = minOf(step * .72f, 14 * dp)
            val wick = minOf(body * .6f, dp)
            for (i in first..last) {
                val bar = points[i].bar
                val open = y(bar.open.toDouble())
                val close = y(bar.close.toDouble())
                val cx = x(i)
                val left = cx - body / 2
                val volume = base * .16f * (bar.volume.toDouble() / scale.maxVolume).toFloat()
                val tint = color(i)
                drawRect(tint.copy(alpha = .42f), Offset(left, base - volume), Size(body, volume))
                drawLine(tint, Offset(cx, y(bar.high.toDouble())), Offset(cx, y(bar.low.toDouble())), wick)
                drawRect(tint, Offset(left, minOf(open, close)), Size(body, maxOf(1f, wick, abs(open - close))))
            }
            for (slot in overlays) {
                val tint = colors.ema[slot]
                line.rewind()
                var connected = false
                for (i in first..last) {
                    val value = points[i].emaAt(slot)
                    if (value != null) {
                        if (connected) line.lineTo(x(i), y(value))
                        else if (i < last && points[i + 1].emaAt(slot) != null) line.moveTo(x(i), y(value))
                        else drawCircle(tint, 2 * dp, Offset(x(i), y(value)))
                    }
                    connected = value != null
                }
                drawPath(line, tint, style = stroke)
            }

            val tint = color(last)
            drawLine(tint.copy(alpha = .60f), Offset(0f, lastY), Offset(right, lastY), dp, pathEffect = dash)
            if (showPrices && (chosenY == null || abs(chosenY - lastY) > tagHeight)) {
                label(scale.quote, axisX, lastY, gutter, tint)
            }
            if (inspected != null && chosenY != null) {
                val cx = x(inspected)
                val cy = chosenY
                drawLine(cursor.copy(alpha = .8f), Offset(cx, 0f), Offset(cx, base), dp, pathEffect = dash)
                drawLine(cursor.copy(alpha = .6f), Offset(0f, cy), Offset(right, cy), dp, pathEffect = dash)
                if (showPrices) label(price(points[inspected].bar.close.toDouble()), axisX, cy, gutter, cursor)
                drawCircle(colors.surface, 5 * dp, Offset(cx, cy))
                drawCircle(cursor, 3 * dp, Offset(cx, cy))
            }
        }
    })
}
