package com.boogy777.terminal

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.abs
import uniffi.terminal_ffi.PositionPointV1
import uniffi.terminal_ffi.PositionSeriesV1
import uniffi.terminal_ffi.PositionSideV1

private val positionLocale = Locale.forLanguageTag("ru-RU")
private val positionTime = DateTimeFormatter.ofPattern("dd.MM.yyyy HH:mm", positionLocale)
    .withZone(ZoneId.of("Europe/Moscow"))
private val observationTime = DateTimeFormatter.ofPattern("dd.MM.yyyy HH:mm:ss", positionLocale)
    .withZone(positionTime.zone)

private enum class PositionMode(val title: String, val unit: String) {
    NET("Нетто", "контрактов"),
    DELTA("Изменение", "контрактов"),
    IMBALANCE("Дисбаланс", "%"),
}

private fun PositionSideV1.positionValue(mode: PositionMode): Double? = when (mode) {
    PositionMode.NET -> net.toDouble()
    PositionMode.DELTA -> delta?.toDouble()
    PositionMode.IMBALANCE -> imbalance?.times(100)
}?.takeIf { it.isFinite() }

private fun positionNumber(value: Long): String = String.format(positionLocale, "%,d", value)

private fun positionMetric(side: PositionSideV1, mode: PositionMode): String = when (mode) {
    PositionMode.NET -> positionNumber(side.net)
    PositionMode.DELTA -> side.delta?.let(::positionNumber) ?: "—"
    PositionMode.IMBALANCE -> side.positionValue(mode)?.let {
        String.format(positionLocale, "%.2f%%", it)
    } ?: "—"
}

private fun positionTimestamp(seconds: Long, format: DateTimeFormatter = observationTime): String =
    runCatching { format.format(Instant.ofEpochSecond(seconds)) }.getOrDefault("—")

@Composable
internal fun PositionPanel(item: Instrument, state: PositionState, retry: () -> Unit) {
    Sheet(gutters) {
        Heading("Позиции участников")
        Caption("Цена · ${item.ticker}")
        when (state) {
            PositionState.Loading -> LoadingRows(2)
            is PositionState.Unavailable -> {
                Caption("Канал позиций недоступен", color = ink.warning)
                Caption(state.message)
                OutlinedButton(onClick = retry) { Text("Повторить загрузку") }
            }
            is PositionState.Ready -> PositionHistory(item, state.series, state.demo, retry)
        }
    }
}

@Composable
private fun ColumnScope.PositionHistory(
    item: Instrument,
    series: PositionSeriesV1,
    demo: Boolean,
    retry: () -> Unit,
) {
    val colors = ink
    val points = series.points
    var modeName by rememberSaveable(item.key, series.family) { mutableStateOf(PositionMode.NET.name) }
    val mode = PositionMode.entries.firstOrNull { it.name == modeName } ?: PositionMode.NET
    var selectedTime by rememberSaveable(item.key, series.family) { mutableStateOf<Long?>(null) }
    val index = selectedTime?.let { time ->
        points.binarySearchBy(time) { it.tradedAt }.takeIf { it >= 0 }
    } ?: points.lastIndex

    Caption("Семейство ${series.family} · все активные серии", color = colors.text)
    Caption(if (demo) "Демо-данные" else "MOEX · Задержка 15 дней")
    if (series.stale) Caption("Данные устарели", color = colors.warning)
    if (series.missing > 0) Caption("Пропущено наблюдений: ${series.missing}", color = colors.warning)
    if (series.stale || series.missing > 0) {
        OutlinedButton(onClick = retry) { Text("Повторить загрузку") }
    }
    if (points.isEmpty()) {
        Caption("Нет наблюдений")
        if (!series.stale && series.missing <= 0) {
            OutlinedButton(onClick = retry) { Text("Повторить загрузку") }
        }
        return
    }

    HorizontalDivider(color = colors.line)
    BoxWithConstraints(Modifier.fillMaxWidth()) {
        val compact = maxWidth < 310.dp * LocalDensity.current.fontScale
        val labels = PositionMode.entries.map {
            if (compact && it == PositionMode.DELTA) "Δ нетто" else it.title
        }
        Column(verticalArrangement = Arrangement.spacedBy(9.dp)) {
            Segments(labels, mode.ordinal) { modeName = PositionMode.entries[it].name }
            Caption("Позиции · ${mode.unit} · отдельная шкала времени")
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                PositionLegend(if (compact) "Физлица" else "Физические лица", colors.ema[0], false)
                PositionLegend(if (compact) "Юрлица" else "Юридические лица", colors.ema[1], true)
            }
        }
    }
    PositionPlot(points, index, mode) { selectedTime = points[it].tradedAt }
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
        Caption(positionTimestamp(points.first().tradedAt, positionTime))
        if (points.size > 1) Caption(positionTimestamp(points.last().tradedAt, positionTime))
    }
    if (points.any { it.gapBefore }) Caption("Вертикальные отметки показывают разрывы наблюдений.", color = colors.warning)

    val point = points[index]
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text("Точка ${index + 1} из ${points.size}", Modifier.weight(1f),
            color = colors.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
        OutlinedButton(onClick = { selectedTime = points[index - 1].tradedAt }, enabled = index > 0,
            modifier = Modifier.semantics { contentDescription = "Предыдущее наблюдение" }) { Text("←") }
        Spacer(Modifier.width(6.dp))
        OutlinedButton(onClick = { selectedTime = points[index + 1].tradedAt }, enabled = index < points.lastIndex,
            modifier = Modifier.semantics { contentDescription = "Следующее наблюдение" }) { Text("→") }
    }
    Caption("На момент: ${positionTimestamp(point.tradedAt)} · Москва")
    Caption("Доступно с: ${positionTimestamp(point.availableAt)} · Москва")
    Caption("Дата сессии: ${point.sessionDate.ifBlank { "не указана" }}")
    if (point.gapBefore) Caption("Перед наблюдением есть разрыв", color = colors.warning)
    if (mode == PositionMode.DELTA) {
        if (index > 0) {
            val elapsed = point.tradedAt - points[index - 1].tradedAt
            Caption("Между наблюдениями: ${elapsed / 60} мин ${elapsed % 60} с")
        }
        Caption(if (point.physical.delta == null) "Нет непрерывной пары для сравнения"
            else "Изменение нетто, не объём сделок")
    }
    PositionColumns()
    PositionMetricRow(mode.title, positionMetric(point.physical, mode), positionMetric(point.legal, mode))

    HorizontalDivider(color = colors.line)
    Text("Контракты", color = colors.text, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
    PositionColumns()
    PositionMetricRow("Лонг", positionNumber(point.physical.longContracts), positionNumber(point.legal.longContracts))
    PositionMetricRow("Шорт", positionNumber(point.physical.shortContracts), positionNumber(point.legal.shortContracts))
    HorizontalDivider(color = colors.line)
    Text("Лица по направлениям", color = colors.text, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
    PositionColumns()
    PositionMetricRow("Лонг", positionNumber(point.physical.longPersons), positionNumber(point.legal.longPersons))
    PositionMetricRow("Шорт", positionNumber(point.physical.shortPersons), positionNumber(point.legal.shortPersons))
    Caption("Один участник может присутствовать в обоих направлениях.")
}

@Composable
private fun PositionLegend(label: String, color: Color, square: Boolean) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
        Spacer(Modifier.size(9.dp).background(color, if (square) RoundedCornerShape(1.dp) else RoundedCornerShape(50)))
        Caption(label)
    }
}

@Composable
private fun PositionColumns() {
    Row(Modifier.fillMaxWidth()) {
        Caption("", Modifier.weight(.8f))
        Caption("Физ. лица", Modifier.weight(1f), color = ink.text)
        Caption("Юр. лица", Modifier.weight(1f), color = ink.text)
    }
}

@Composable
private fun PositionMetricRow(label: String, physical: String, legal: String) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.Top) {
        Caption(label, Modifier.weight(.8f))
        Text(physical, Modifier.weight(1f), fontSize = 14.sp, lineHeight = 19.sp, color = ink.text)
        Text(legal, Modifier.weight(1f), fontSize = 14.sp, lineHeight = 19.sp, color = ink.text)
    }
}

@Composable
private fun PositionPlot(
    points: List<PositionPointV1>,
    selected: Int,
    mode: PositionMode,
    select: (Int) -> Unit,
) {
    val colors = ink
    val values = remember(points, mode) {
        points.flatMap { listOfNotNull(it.physical.positionValue(mode), it.legal.positionValue(mode)) }
    }
    val low = values.minOrNull() ?: 0.0
    val high = values.maxOrNull() ?: 0.0
    val first = points.first().tradedAt.toDouble()
    val span = (points.last().tradedAt.toDouble() - first).coerceAtLeast(1.0)
    val plotDescription = "История: ${mode.title}. ${points.size} наблюдений. " +
        "Выберите наблюдение кнопками ниже."
    if (values.isNotEmpty()) {
        val format = if (mode == PositionMode.IMBALANCE) "%,.2f" else "%,.0f"
        Caption("От ${String.format(positionLocale, format, low)} до " +
            "${String.format(positionLocale, format, high)} ${mode.unit}")
    }
    Box(Modifier.fillMaxWidth().height(150.dp)) {
        Canvas(
            Modifier.fillMaxSize()
                .semantics { contentDescription = plotDescription }
                .pointerInput(points) {
                    detectTapGestures { tap ->
                        val inset = 8.dp.toPx()
                        val width = (size.width - 2 * inset).coerceAtLeast(1f)
                        val target = ((tap.x - inset) / width).coerceIn(0f, 1f)
                        select(points.indices.minBy { abs(((points[it].tradedAt.toDouble() - first) / span) - target) })
                    }
                },
        ) {
            val inset = 8.dp.toPx()
            val width = (size.width - 2 * inset).coerceAtLeast(1f)
            val height = (size.height - 2 * inset).coerceAtLeast(1f)
            fun x(point: PositionPointV1): Float =
                inset + (((point.tradedAt.toDouble() - first) / span).toFloat() * width)
            fun y(value: Double): Float = if (high == low) size.height / 2 else
                inset + ((high - value) / (high - low)).toFloat() * height
            if (low <= 0.0 && high >= 0.0 && values.isNotEmpty()) {
                val zero = y(0.0)
                drawLine(colors.grid, Offset(inset, zero), Offset(size.width - inset, zero))
            }
            points.forEachIndexed { index, point ->
                val px = x(point)
                if (point.gapBefore) {
                    drawLine(colors.warning.copy(alpha = .7f), Offset(px, inset), Offset(px, size.height - inset),
                        strokeWidth = 1.dp.toPx())
                }
                if (index == selected) {
                    drawLine(colors.cursor.copy(alpha = .45f), Offset(px, inset), Offset(px, size.height - inset),
                        strokeWidth = 1.dp.toPx())
                }
                point.physical.positionValue(mode)?.let {
                    drawCircle(colors.ema[0], radius = 3.dp.toPx(), center = Offset(px, y(it)))
                }
                point.legal.positionValue(mode)?.let {
                    val side = 10.dp.toPx()
                    drawRect(colors.ema[1], topLeft = Offset(px - side / 2, y(it) - side / 2),
                        size = Size(side, side), style = Stroke(width = 1.5.dp.toPx()))
                }
            }
        }
        if (values.isEmpty()) {
            Text("Нет доступных значений", Modifier.align(Alignment.Center), color = colors.muted,
                textAlign = TextAlign.Center, fontSize = 13.sp)
        }
    }
}
