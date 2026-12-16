package com.boogy777.terminal

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroid
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.input.pointer.AwaitPointerEventScope
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.IntSize
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.collectLatest
import kotlin.math.abs
import kotlin.math.floor
import kotlin.math.roundToInt
import kotlin.math.sqrt
import uniffi.terminal_ffi.BriefV1
import uniffi.terminal_ffi.ChartStyleV1
import uniffi.terminal_ffi.PointV2

private const val MAX_BARS = 16_384
private const val MAX_PIXELS = 4_194_304
private const val MAX_DIMENSION = 8_192
internal const val FERROCHART_READY = "ferrochart-ready"
// CPU calls are serialized, but this dispatcher does not promise a fixed OS thread.

// Fractional bar coordinates: bar i occupies [i, i + 1).
private data class Window(val start: Float, val span: Float) {
    val first = start.roundToInt()
    val last = (start + span).roundToInt() - 1

    fun transform(anchor: Float, pan: Float, zoom: Float, count: Int): Window {
        val next = (span / zoom).coerceIn(minOf(10f, count.toFloat()), minOf(count, MAX_BARS).toFloat())
        val left = start + anchor.coerceIn(0f, 1f) * (span - next) - pan * next
        return Window(left.coerceIn(0f, count - next), next)
    }
}

private fun initialWindow(count: Int, anchor: Int, width: Int, density: Float): Window {
    val initial = (width / (5.4f * density)).roundToInt().coerceIn(32, 72)
    val span = minOf(count, initial).toFloat()
    val recent = count - span
    val start = if (anchor >= 0 && anchor < recent) (anchor - span / 2).coerceIn(0f, recent) else recent
    return Window(start, span)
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

private fun renderSize(size: IntSize): IntSize {
    val scale = minOf(
        1.0,
        MAX_DIMENSION.toDouble() / size.width,
        MAX_DIMENSION.toDouble() / size.height,
        sqrt(MAX_PIXELS.toDouble() / (size.width.toDouble() * size.height)),
    )
    return IntSize(
        floor(size.width * scale).toInt().coerceAtLeast(1),
        floor(size.height * scale).toInt().coerceAtLeast(1),
    )
}

private data class RenderRequest(
    val identity: Any,
    val size: IntSize,
    val first: Int,
    val last: Int,
    val points: List<PointV2>,
    val style: ChartStyleV1,
)

private data class PresentedChart(
    val request: RenderRequest,
    val bitmap: androidx.compose.ui.graphics.ImageBitmap,
    val left: Float,
    val width: Float,
) {
    fun fraction(x: Float, displayWidth: Int): Float =
        (x * request.style.width.toFloat() / displayWidth - left) / width

    fun index(x: Float, displayWidth: Int): Int =
        (request.first + (fraction(x, displayWidth) * (request.last - request.first + 1)).toInt())
            .coerceIn(request.first, request.last)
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
    imageModifier: Modifier = Modifier,
    gridColor: Color = ink.grid,
) {
    val colors = ink
    val density = LocalDensity.current.density
    val identity = remember(timeframe, points) { Any() }
    val count = points.size
    val currentSelection by rememberUpdatedState(selected)
    val select by rememberUpdatedState(onInspect)
    val resetSelection by rememberUpdatedState(onReset)
    var anchor by remember(identity) { mutableIntStateOf(selected) }
    var viewport by remember(identity) { mutableStateOf<Window?>(null) }
    var size by remember { mutableStateOf(IntSize.Zero) }
    var presented by remember { mutableStateOf<PresentedChart?>(null) }
    var failed by remember { mutableStateOf<RenderRequest?>(null) }

    fun reset() {
        anchor = -1
        viewport = null
        val callback = resetSelection
        if (callback != null) callback() else select(-1)
    }

    val overlays = remember(enabled) { periods.indices.filter { periods[it] in enabled } }
    val window = if (count > 0 && size.width > 0 && size.height > 0) {
        viewport ?: initialWindow(count, anchor, size.width, density)
    } else null
    val first = window?.first?.coerceIn(0, count - 1)
    val last = if (first != null) window?.last?.coerceIn(first, minOf(count - 1, first + MAX_BARS - 1)) else null
    val request = remember(identity, size, first, last, selected, brief, overlays, colors, gridColor, density) {
        if (first != null && last != null) {
            val pixels = renderSize(size)
            val latest = brief?.takeIf { last == count - 1 && selected < 0 }
            RenderRequest(
                identity, size, first, last, points.subList(first, last + 1),
                ChartStyleV1(
                    pixels.width.toUInt(), pixels.height.toUInt(), density * pixels.width / size.width,
                    colors.surface.toArgb().toUInt(), colors.text.toArgb().toUInt(),
                    gridColor.toArgb().toUInt(), colors.up.toArgb().toUInt(),
                    colors.down.toArgb().toUInt(), colors.cursor.toArgb().toUInt(),
                    selected.takeIf { index -> index in first..last }?.let { index -> (index - first).toUInt() },
                    overlays.map { index -> index.toUInt() },
                    overlays.map { index -> colors.ema[index].toArgb().toUInt() },
                    latest?.upper, latest?.lower,
                ),
            )
        } else null
    }
    val currentRequest by rememberUpdatedState(request)
    val currentPresented by rememberUpdatedState(
        presented?.takeIf { it.request.identity === identity && it.request.size == size },
    )

    LaunchedEffect(Unit) {
        snapshotFlow { currentRequest }.collectLatest { next ->
            if (next == null) return@collectLatest
            try {
                val image = ChartModel.render(next.points, next.style)
                if (currentRequest == next) {
                    presented = PresentedChart(next, image.bitmap.asImageBitmap(), image.left, image.width)
                    failed = null
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (error: Exception) {
                if (currentRequest == next) {
                    presented = null
                    failed = next
                }
            }
        }
    }

    val frame = modifier.background(colors.surface).onSizeChanged { size = it }.semantics {
        contentDescription = "Свечной график и объём, ${frameDescription(frames.getValue(timeframe))}"
        onClick("Вернуть последние свечи и сбросить масштаб") {
            reset()
            true
        }
    }
    val input = if (count == 0) frame else frame.pointerInput(identity, density) {
        awaitEachGesture {
            val down = awaitFirstDown()
            if (currentPresented == null) return@awaitEachGesture
            var active = viewport ?: initialWindow(count, anchor, size.width, density)
            var intent = awaitIntent(down.position)
            if (intent == Gesture.Yield) return@awaitEachGesture
            var inspected = currentSelection
            if (intent == Gesture.Tap) {
                val up = currentEvent.changes.first()
                val image = currentPresented ?: return@awaitEachGesture
                up.consume()
                if (image.fraction(up.position.x, size.width) >= 1f) {
                    reset()
                } else {
                    val i = image.index(up.position.x, size.width)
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
                    val shown = currentPresented
                    if (shown != null) {
                        val i = shown.index(changes.first().position.x, size.width)
                        if (i != inspected) {
                            inspected = i
                            select(i)
                        }
                    }
                } else if (changes.any { it.pressed && it.previousPressed }) {
                    val shown = currentPresented
                    if (shown != null) {
                        val before = event.calculateCentroid(useCurrent = false).x
                        val plotWidth = shown.width * size.width / shown.request.style.width.toFloat()
                        val pan = (event.calculateCentroid().x - before) / plotWidth
                        active = active.transform(shown.fraction(before, size.width), pan, event.calculateZoom(), count)
                        viewport = active
                        if (inspected >= 0 && inspected !in active.first..active.last) {
                            inspected = -1
                            select(-1)
                        }
                    }
                }
                changes.forEach { it.consume() }
                if (changes.none { it.pressed }) break
                awaitPointerEvent()
            }
        }
    }

    Box(input) {
        val image = currentPresented
        if (image != null) {
            val ready = image.request == request
            Image(
                image.bitmap,
                contentDescription = null,
                modifier = Modifier.fillMaxSize().then(
                    if (ready) imageModifier.testTag(FERROCHART_READY) else Modifier,
                ),
                contentScale = ContentScale.FillBounds,
            )
        } else if (request != null && failed == request) {
            Text("Не удалось отобразить график", Modifier.align(Alignment.Center), color = colors.warning)
        } else if (count == 0) {
            Text("Нет данных", Modifier.align(Alignment.Center), color = colors.muted)
        }
    }
}
