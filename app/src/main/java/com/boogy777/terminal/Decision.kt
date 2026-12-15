package com.boogy777.terminal

import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import uniffi.terminal_ffi.*
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.abs

internal val gutters = Modifier.padding(horizontal = 14.dp)
internal fun Instrument.quotePrice(value: Number): String {
    val unit = when (kind) {
        InstrumentKind.COMMON, InstrumentKind.PREFERRED -> "₽"
        InstrumentKind.FUTURE -> "п."
    }
    return "${price(value.toDouble())} $unit"
}

private val ru = Locale.forLanguageTag("ru-RU")
private val shortDay = DateTimeFormatter.ofPattern("d MMM", ru)
private val rising = glyph("Rising", "M4 20L19 5M7 5H19V17")
private val falling = glyph("Falling", "M4 4L19 19M7 19H19V7")
private val steady = glyph("Steady", "M3 12H21M14 5L21 12L14 19")
private val bars = glyph("Bars", "M4 20V14H6V20ZM11 20V9H13V20ZM18 20V4H20V20Z")
private val tick = glyph("Done", "M2 12A10 10 0 1 1 22 12A10 10 0 1 1 2 12M7 12L11 16L17 9")
private val clock = glyph("Clock", "M2 12A10 10 0 1 1 22 12A10 10 0 1 1 2 12M12 6V12L16 15")
private val cancel = glyph("Cancel", "M2 12A10 10 0 1 1 22 12A10 10 0 1 1 2 12M8 8L16 16M8 16L16 8")
private val range = glyph("Range", "M3 5H21M3 19H21M12 8V16M9 11L12 8L15 11M9 13L12 16L15 13")
private val explain = glyph("Explain", "M11 3Q10 11 2 12Q10 13 11 21Q12 13 20 12Q12 11 11 3 M19 2V8M16 5H22")

private val BiasV1.label get() = when (this) {
    BiasV1.UP -> "Рост"
    BiasV1.DOWN -> "Снижение"
    BiasV1.MIXED -> "Смешанный"
}

private val BiasV1.fact get() = when (this) {
    BiasV1.UP -> "Цена закрытия выше EMA 21, а EMA 21 выше EMA 50"
    BiasV1.DOWN -> "Цена закрытия ниже EMA 21, а EMA 21 ниже EMA 50"
    BiasV1.MIXED -> "Цена закрытия, EMA 21 и EMA 50 не дают единого направления"
}

private val RangePositionV1.label get() = when (this) {
    RangePositionV1.INSIDE -> "внутри диапазона"
    RangePositionV1.ABOVE -> "выше диапазона"
    RangePositionV1.BELOW -> "ниже диапазона"
}

@Composable
internal fun InstrumentStrip(
    market: Market, frame: String, search: () -> Unit, back: (() -> Unit)? = null, selected: PointV2? = null,
) {
    val quote = market.study(frame)
    val bar = (selected ?: quote?.points?.lastOrNull())?.bar
    Row(gutters.fillMaxWidth().clip(panelShape).background(ink.surface).border(1.dp, ink.line, panelShape)
        .heightIn(min = 45.dp).padding(end = 10.dp), verticalAlignment = Alignment.CenterVertically) {
        if (back != null) {
            IconButton(back, Modifier.size(38.dp)) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Назад", Modifier.size(20.dp)) }
            VerticalDivider(Modifier.height(22.dp), color = ink.line)
        }
        Row(Modifier.clickable(onClick = search).heightIn(min = 44.dp).padding(start = 10.dp, end = 5.dp),
            verticalAlignment = Alignment.CenterVertically) {
            Text(market.selected.ticker + if (back == null) " · ${frames.getValue(frame)}" else "",
                fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
            Icon(Icons.Default.KeyboardArrowDown, "Выбрать инструмент", Modifier.size(18.dp), tint = ink.muted)
        }
        VerticalDivider(Modifier.height(22.dp), color = ink.line)
        if (bar == null && quote?.error == null) {
            Bone(Modifier.weight(1f).padding(horizontal = 12.dp).height(18.dp))
        } else {
            Text(bar?.let { market.selected.quotePrice(it.close) } ?: "—", Modifier.weight(1f).padding(horizontal = 9.dp),
                fontSize = 17.sp, lineHeight = 19.sp, fontWeight = FontWeight.SemiBold)
        }
        val source = if (market.demo) "Демо" else "MOEX"
        val stamp = remember(bar, frame) {
            bar?.let {
                val day = LocalDate.parse(it.date).format(shortDay)
                when (frame) {
                    "mo1", "w1" -> "с $day"
                    "d1" -> day
                    else -> "$day · %02d:%02d".format(Locale.ROOT, it.minute / 60, it.minute % 60)
                }
            }
        }
        val old = quote?.previous == true
        Text(when {
            old -> "Прошлый\nснимок"
            stamp == null -> source
            back != null -> stamp
            else -> "$source · $stamp"
        }, color = if (old) ink.warning else if (selected != null) ink.accent else ink.muted,
            fontSize = 12.sp, lineHeight = 15.sp)
    }
}

@Composable
internal fun Unavailable(quote: Quote, refresh: () -> Unit) {
    PreviousQuoteCaption(quote)
    when {
        quote.pending -> {
            if (quote.previous) Caption("Обновляем прошлый снимок", color = ink.warning)
            LoadingRows(2)
        }
        quote.error != null || quote.points.isEmpty() -> {
            Heading(quote.error ?: "Нет свечей")
            Caption(if (quote.previous) "Прошлый снимок доступен на графике. Условия не проверены."
                else "Для разбора нужна история выбранной бумаги. Проверьте источник данных.")
            OutlinedButton(onClick = refresh) { Text("Повторить загрузку") }
        }
        else -> {
            Heading("Недостаточно истории")
            Caption("Для сравнения EMA нужны 50 свечей. Доступно: ${quote.points.size}.")
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TimeComparison(market: Market, modifier: Modifier, frame: String) {
    val comparedFrames = remember(frame) { listOf(frame, comparisonFrame(frame)) }
    Row(modifier.fillMaxWidth().clip(panelShape).background(ink.inset.copy(alpha = .7f))
        .border(1.dp, ink.line, panelShape).heightIn(min = 44.dp), verticalAlignment = Alignment.CenterVertically) {
        for ((index, comparedFrame) in comparedFrames.withIndex()) {
            if (index > 0) VerticalDivider(Modifier.height(22.dp), color = ink.line)
            val quote = market.study(comparedFrame)
            val bias = quote?.usableBrief?.bias
            val (icon, color) = when (bias) {
                BiasV1.UP -> rising to ink.up
                BiasV1.DOWN -> falling to ink.down
                else -> steady to ink.muted
            }
            FlowRow(Modifier.weight(1f).padding(horizontal = 4.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.Center) {
                if (quote == null || quote.pending) Bone(Modifier.fillMaxWidth(.8f).height(17.dp))
                else {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Icon(icon, null, Modifier.size(17.dp), tint = color)
                        Text(" ${frames.getValue(comparedFrame)} · ", color = color, fontSize = 14.sp,
                            lineHeight = 18.sp, fontWeight = FontWeight.Bold)
                    }
                    Text(bias?.label ?: if (quote.error != null) "Нет данных" else "Прогрев",
                        fontSize = 14.sp, lineHeight = 18.sp, fontWeight = FontWeight.Medium)
                }
            }
        }
    }
}

@Composable
internal fun Overview(market: Market, daily: Quote, chart: () -> Unit, scenarios: () -> Unit, refresh: () -> Unit) {
    val brief = daily.usableBrief
    TimeComparison(market, gutters, "d1")
    if (brief == null) {
        Sheet(gutters) { Unavailable(daily, refresh) }
        return
    }
    val point = daily.points.last()
    Sheet(gutters.startupDraw(StartupStep.ANALYTICS)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Column(Modifier.weight(1.6f)) {
                Heading(market.selected.name)
                Caption("Закрытие ${brief.position.label}")
            }
            Trend(daily.points, Modifier.weight(.9f).height(36.dp))
            Change(point.changePct)
        }
        val colors = ink
        val width = brief.upper - brief.lower
        val fraction = if (width > 0) ((point.bar.close - brief.lower).toDouble() / width).toFloat().coerceIn(0f, 1f)
            else if (brief.position == RangePositionV1.INSIDE) .5f else if (brief.position == RangePositionV1.ABOVE) 1f else 0f
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            Caption(market.selected.quotePrice(brief.lower), color = ink.text)
            Caption("20 свечей")
            Caption(market.selected.quotePrice(brief.upper), color = ink.text)
        }
        Spacer(Modifier.fillMaxWidth().height(10.dp).drawBehind {
            val r = 4.dp.toPx()
            val x = r + (size.width - 2 * r) * fraction
            drawLine(colors.line, Offset(r, center.y), Offset(size.width - r, center.y), 3.dp.toPx(), StrokeCap.Round)
            drawLine(colors.accent, Offset(r, center.y), Offset(x, center.y), 3.dp.toPx(), StrokeCap.Round)
            drawCircle(colors.accent, r, Offset(x, center.y))
        })
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Action("График", Destination.CHART.icon, chart, Modifier.weight(1f))
            Action("Сценарии", Destination.SCENARIOS.icon, scenarios, Modifier.weight(1f))
        }
    }
}

@Composable
private fun Action(text: String, icon: ImageVector, click: () -> Unit, modifier: Modifier) {
    Row(modifier.fillMaxWidth().clip(panelShape).border(1.dp, ink.accent, panelShape)
        .clickable(onClick = click).heightIn(min = 42.dp), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.Center) {
        Icon(icon, null, Modifier.size(20.dp), tint = ink.accent)
        Text(text, Modifier.padding(start = 8.dp), color = ink.accent, fontWeight = FontWeight.SemiBold)
    }
}

// Sort the two boundaries for presentation only: observed exit first, otherwise the closer one.
private val BriefV1.firstSide get() = when (position) {
    RangePositionV1.INSIDE -> if (abs(upperMovePct) < abs(lowerMovePct)) RangePositionV1.ABOVE else RangePositionV1.BELOW
    else -> position
}

private class Scenario(
    val brief: BriefV1,
    val side: RangePositionV1,
    instrument: Instrument,
    frame: String,
) {
    val up = side == RangePositionV1.ABOVE
    val confirmed = brief.position == side
    val level = instrument.quotePrice(if (up) brief.upper else brief.lower)
    val title = if (up) "Выход вверх" else "Выход вниз"
    val status = if (confirmed) "Подтверждён" else "Ждём подтверждения"
    private val candle = if (frame == "d1") "дня" else "свечи ${frames.getValue(frame)}"
    val trigger = "Закрытие $candle ${if (up) "выше" else "ниже"} $level"
    val invalidation = "Закрытие ${if (frame == "d1") "дня" else frames.getValue(frame)} ${if (up) "не выше" else "не ниже"} $level"
    private val move = if (up) brief.upperMovePct else brief.lowerMovePct
    val distance get() = when {
        move == 0.0 -> "Цена на границе"
        abs(move) < .005 -> "До уровня меньше 0,01%"
        else -> "До уровня: %+.2f%%".format(ru, move)
    }
}

@Composable
internal fun ChartContext(
    market: Market, model: TerminalSession, selected: PointV2?, reset: () -> Unit, scenarios: () -> Unit,
) {
    val frame = model.frame
    val quote = market.study(frame) ?: Quote()
    val item = market.selected
    val hasPositions = item.kind == InstrumentKind.FUTURE
    var tab by rememberSaveable(frame, item.key, market.demo) { mutableIntStateOf(0) }
    val index = when {
        model.matrix -> 1
        selected != null -> 2
        tab == 3 && !hasPositions -> 0
        else -> tab
    }
    val tabs = listOf("Контекст", "Матрица EMA", "Свеча")
    LineTabs(if (hasPositions) tabs + "Позиции" else tabs, index, gutters) {
        tab = if (it == 1) 0 else it
        if (it != 2 && selected != null) reset()
        if (it == 1) model.openMatrix() else if (model.matrix) model.openChart(frame)
    }
    when (index) {
        1 -> EmaMatrix(market, frame, model::openChart)
        3 -> key(item.key, market.demo) {
            val feed = remember { model.positions(item, market.demo) }
            val state by feed.collectAsStateWithLifecycle(PositionState.Loading)
            PositionPanel(item, state, model::retryPositions)
        }
        2 -> Sheet(gutters) {
            val point = selected ?: quote.points.lastOrNull()
            if (point == null) Unavailable(quote, model::refresh) else {
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                    Caption("${frames.getValue(frame)} · ${point.bar.timestamp(frame)}", Modifier.weight(1f))
                    if (selected != null) {
                        TextButton(onClick = reset) { Text("К последней") }
                    } else Badge("Последняя", ink.muted)
                }
                CandleValues(point)
                CandleEvidence(quote, point, market.selected, frame)
            }
        }
        else -> {
            TimeComparison(market, gutters, frame)
            val brief = quote.usableBrief
            if (brief == null) Sheet(gutters) {
                if (quote.previous) {
                    // The chart already shows the source error, cursor and age.
                    Caption("Условия не проверены: нужны актуальные свечи.")
                    if (quote.error != null) {
                        OutlinedButton(onClick = model::refresh) { Text("Повторить загрузку") }
                    }
                } else Unavailable(quote, model::refresh)
            } else {
                val scenario = Scenario(brief, brief.firstSide, market.selected, frame)
                Sheet(gutters.startupDraw(StartupStep.ANALYTICS).clip(panelShape).clickable(onClick = scenarios)) {
                    ScenarioHeading(scenario)
                    Caption(scenario.trigger, color = ink.text)
                    Caption(if (scenario.confirmed) "Отмена: ${scenario.invalidation.replaceFirstChar { it.lowercase() }}"
                        else scenario.distance)
                }
                RangeAndExplanation(quote, market.selected, frame)
            }
        }
    }
}

@Composable
private fun ScenarioHeading(scenario: Scenario, expanded: Boolean? = null, alternative: Boolean = false) {
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically) {
        Icon(if (alternative) (if (scenario.up) rising else falling) else bars,
            null, Modifier.size(23.dp), tint = if (alternative) ink.muted else ink.accent)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Heading(scenario.title)
            if (alternative && expanded == false) Caption("Альтернативный сценарий")
            else Badge(scenario.status, if (scenario.confirmed) ink.up else ink.warning)
        }
        Icon(when (expanded) {
            null -> Icons.AutoMirrored.Filled.KeyboardArrowRight
            true -> Icons.Default.KeyboardArrowUp
            false -> Icons.Default.KeyboardArrowDown
        }, null, tint = ink.muted)
    }
}

@Composable
private fun Evidence(icon: ImageVector, color: Color, title: String, text: String) {
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Icon(icon, null, Modifier.size(20.dp), tint = color)
        Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(title, fontSize = 16.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold)
            Text(text, fontSize = 14.sp, lineHeight = 19.sp, color = ink.muted)
        }
    }
}

@Composable
internal fun Scenarios(market: Market, frame: String, chart: (CandleTime?) -> Unit, refresh: () -> Unit) {
    var history by rememberSaveable { mutableStateOf(false) }
    Segments(listOf("Активные", "История"), if (history) 1 else 0, gutters) { history = it == 1 }
    val quote = market.study(frame) ?: Quote()
    val brief = quote.usableBrief
    if (brief == null) {
        Sheet(gutters) { Unavailable(quote, refresh) }
        if (quote.pending) repeat(2) { Sheet(gutters) { LoadingRows(2) } }
        return
    }
    val first = brief.firstSide
    var open by rememberSaveable(frame, first) { mutableStateOf<RangePositionV1?>(first) }
    if (history) {
        Caption("Подтверждённые выходы за последние 20 свечей · ${frames.getValue(frame)}", gutters)
        val breaks = brief.events.filter { it.kind == ObservationKindV1.BREAK_HIGH || it.kind == ObservationKindV1.BREAK_LOW }
        if (breaks.isEmpty()) Sheet(gutters) { Caption("За этот период выходов не было.") }
        for (event in breaks) {
            val bar = quote.points.getOrNull(event.index)?.bar ?: continue
            val up = event.kind == ObservationKindV1.BREAK_HIGH
            Sheet(gutters.clip(panelShape).clickable { chart(bar.time) }) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Icon(if (up) rising else falling, null, Modifier.size(20.dp), tint = if (up) ink.up else ink.down)
                    Heading(if (up) "Выход вверх" else "Выход вниз", Modifier.weight(1f).padding(start = 10.dp))
                    Caption(bar.timestamp(frame))
                }
                Caption("Закрытие ${market.selected.quotePrice(bar.close)} · уровень ${market.selected.quotePrice(event.reference)}")
            }
        }
        return
    }
    val second = if (first == RangePositionV1.ABOVE) RangePositionV1.BELOW else RangePositionV1.ABOVE
    for (side in listOf(first, second)) {
        val expanded = open == side
        val scenario = Scenario(brief, side, market.selected, frame)
        Sheet(gutters) {
            Box(Modifier.fillMaxWidth().clickable { open = if (expanded) null else side }) {
                ScenarioHeading(scenario, expanded, side != first)
            }
            if (expanded) {
                TimeComparison(market, Modifier, frame)
                HorizontalDivider(color = ink.line)
                if (scenario.confirmed) Evidence(tick, ink.up, "Подтверждено", scenario.trigger)
                else Evidence(bars, ink.accent, "Сейчас",
                    "${brief.bias.fact}.\nЦена ${brief.position.label} за 20 свечей · ${frames.getValue(frame)}.")
                HorizontalDivider(color = ink.line)
                Evidence(clock, ink.warning, if (scenario.confirmed) "Наблюдаем" else "Ожидаем",
                    if (scenario.confirmed) "Удержание за уровнем ${scenario.level} на следующем закрытии свечи (${frames.getValue(frame)})"
                    else "${scenario.trigger}. ${scenario.distance}")
                HorizontalDivider(color = ink.line)
                Evidence(cancel, ink.down, "Условие отмены", scenario.invalidation)
                HorizontalDivider(color = ink.line)
                Row(Modifier.fillMaxWidth().clickable { chart(null) }.heightIn(min = 34.dp),
                    verticalAlignment = Alignment.CenterVertically) {
                    Icon(Destination.CHART.icon, null, Modifier.size(21.dp), tint = ink.accent)
                    Text("Показать на графике", Modifier.weight(1f).padding(start = 10.dp),
                        color = ink.accent, fontWeight = FontWeight.SemiBold)
                    Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.size(18.dp), tint = ink.muted)
                }
            }
        }
    }
    RangeAndExplanation(quote, market.selected, frame)
}

@Composable
private fun RangeAndExplanation(quote: Quote, instrument: Instrument, frame: String) {
    val brief = quote.usableBrief ?: return
    var show by rememberSaveable(frame) { mutableStateOf(false) }
    Row(gutters.fillMaxWidth().background(ink.surface, panelShape).border(1.dp, ink.line, panelShape)
        .padding(10.dp), verticalAlignment = Alignment.CenterVertically) {
        Icon(range, null, Modifier.size(19.dp), tint = ink.muted)
        Caption("20 свечей · ${frames.getValue(frame)}", Modifier.weight(1f).padding(start = 8.dp))
        Caption("${instrument.quotePrice(brief.lower)} — ${instrument.quotePrice(brief.upper)}", color = ink.text)
    }
    Action("Объяснить", explain, { show = true }, gutters)
    if (show) AlertDialog(
        onDismissRequest = { show = false }, title = { Text("Основания сценария") },
        text = {
            val point = quote.points.last()
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("${frames.getValue(frame)} · ${point.bar.timestamp(frame)} · ${instrument.quotePrice(point.bar.close)}", color = ink.text)
                Text(brief.bias.fact)
                for (period in listOf(21, 50)) {
                    Row {
                        Text("EMA $period", Modifier.weight(1f))
                        Text(point.ema[periods.indexOf(period)]?.let { instrument.quotePrice(it) } ?: "Прогрев", color = ink.text)
                    }
                }
                Text("Границы ${instrument.quotePrice(brief.lower)} и ${instrument.quotePrice(brief.upper)} — минимум и максимум предыдущих 20 свечей (${frames.getValue(frame)}).")
                Text("Выход подтверждает закрытие свечи за границей, а не касание. Это проверка условий, не прогноз.")
            }
        }, confirmButton = { TextButton({ show = false }) { Text("Закрыть") } },
    )
}
