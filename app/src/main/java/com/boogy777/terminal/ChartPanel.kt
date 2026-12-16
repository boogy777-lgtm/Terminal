package com.boogy777.terminal

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.Placeable
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import uniffi.terminal_ffi.PointV2
import java.text.DecimalFormat
import java.text.DecimalFormatSymbols
import java.time.LocalDate
import java.util.Locale

private val russian = Locale.forLanguageTag("ru-RU")
private val amounts = object : ThreadLocal<DecimalFormat>() {
    override fun initialValue() = DecimalFormat("#,##0.00##", DecimalFormatSymbols(russian))
}

internal fun amount(value: Double): String = amounts.get()!!.format(value)
internal fun price(value: Double): String = amount(value / 10_000)

@Composable
internal fun emaColor(period: Int) = ink.ema[periods.indexOf(period)]

private val controlShape = RoundedCornerShape(10.dp)
private val stripShape = RoundedCornerShape(8.dp)
private val quickFrames = listOf("m5", "m15", "h1", "h4", "d1")

@Composable
internal fun ChartCard(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    val colors = ink
    Column(
        modifier.fillMaxWidth().padding(horizontal = 14.dp)
            .background(colors.surface, controlShape).border(1.dp, colors.line, controlShape)
            .padding(horizontal = 6.dp).padding(bottom = 6.dp),
        content = content,
    )
}

@Composable
internal fun QuoteNotice(quote: Quote) {
    val colors = ink
    quote.storageError?.let { Caption(it, color = colors.warning) }
    if (quote.error != null || quote.previous) {
        Text((quote.error ?: "Обновление…") + if (quote.previous) " · прошлый снимок" else "",
            color = if (quote.error != null) colors.down else colors.warning,
            fontSize = 13.sp, lineHeight = 18.sp, modifier = Modifier.padding(vertical = 6.dp))
        PreviousQuoteCaption(quote)
    }
}

private const val minuteMs = 60_000L

@Composable
internal fun PreviousQuoteCaption(quote: Quote) {
    if (!quote.previous) return
    val cursor = quote.points.last().bar.date
    val savedAt = quote.savedAt ?: quote.restored?.savedAt
    if (savedAt == null) {
        Caption("Свечи по $cursor")
        return
    }

    fun elapsedMs() = (System.currentTimeMillis() - savedAt).coerceAtLeast(0L)
    var minutes by remember(savedAt) { mutableLongStateOf(elapsedMs() / minuteMs) }
    LaunchedEffect(savedAt) {
        while (true) {
            val elapsed = elapsedMs()
            minutes = elapsed / minuteMs
            delay(minuteMs - elapsed % minuteMs)
        }
    }
    val age = if (minutes < 60) "$minutes мин" else "${minutes / 60} ч ${minutes % 60} мин"
    Caption("Свечи по $cursor · сохранено $age назад", Modifier.startupDraw(StartupStep.CACHED))
}

// The cursor's identity also scopes the viewport. Taking over a linked cursor
// must not restart a long press or discard an ongoing pan.
private class ChartCursor(initial: Int = -1) {
    var index by mutableIntStateOf(initial)
}

@Composable
internal fun ChartPanel(
    model: TerminalSession, market: Market, chartHeight: Dp,
    search: () -> Unit, back: () -> Unit, scenarios: () -> Unit,
) {
    val colors = ink
    var expanded by rememberSaveable { mutableStateOf(false) }
    val height = if (expanded) chartHeight * 1.7f else chartHeight
    val frame = model.frame
    val quote = market.study(frame) ?: Quote()
    val months = if (frame == "d1") model.months else 0
    val link = model.focus?.takeIf { it.matches(market, frame) }
    val window = remember(quote.points, months, link) {
        val last = quote.points.lastOrNull()?.bar?.date
        if (last == null || months == 0) quote.points else {
            val preferred = LocalDate.parse(last).minusMonths(months.toLong()).toString()
            if (link != null && link.time.date < preferred) quote.points
            else quote.points.dropWhile { it.bar.date < preferred }
        }
    }
    val linkedIndex = remember(window, link) {
        link?.let { window.binarySearchBy(it.time) { point -> point.bar.time } }
    }
    var cursor by remember(frame, months, window, model.matrix, link) {
        mutableStateOf(ChartCursor(linkedIndex?.coerceAtLeast(-1) ?: -1))
    }
    val selected = window.getOrNull(cursor.index)
    fun inspect(next: Int) {
        cursor.index = next
    }
    fun reset() {
        cursor = ChartCursor()
        model.clearFocus()
    }
    InstrumentStrip(market, frame, search, back, selected)
    if (!model.matrix) {
        FramePicker(frame, model::openChart)
        if (frame != "d1" && window.isEmpty()) {
            market.study("d1")?.takeIf { it.previous }?.let { daily ->
                ChartCard {
                    Caption("Прошлый снимок · 1Д · ${market.selected.quotePrice(daily.points.last().bar.close)}",
                        color = colors.warning)
                    PreviousQuoteCaption(daily)
                }
            }
        }
        ChartCard {
            QuoteNotice(quote)
            if (link != null && linkedIndex != null && linkedIndex < 0 && selected == null &&
                !quote.pending && quote.error == null) {
                Caption("Свеча ${link.time.timestamp(frame)} отсутствует в истории", color = ink.warning)
            }
            if (window.isEmpty() && quote.pending) {
                Column(Modifier.fillMaxWidth().semantics { contentDescription = "Загрузка графика" }) {
                    Row(Modifier.height(48.dp), verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        repeat(2) { Bone(Modifier.weight(1f).height(14.dp)) }
                    }
                    Bone(Modifier.fillMaxWidth().height(height))
                }
            } else if (window.isEmpty()) {
                Column(Modifier.fillMaxWidth().padding(vertical = 24.dp),
                    horizontalAlignment = Alignment.CenterHorizontally) {
                    if (quote.error == null) Text("Нет свечей", color = colors.muted)
                    OutlinedButton(onClick = model::refresh) { Text("Повторить загрузку") }
                }
            } else {
                key(cursor) {
                    ChartContent(model, window, frame, height, quote, cursor.index, ::inspect, ::reset, expanded) {
                        expanded = !expanded
                    }
                }
                val localIndex = cursor.index.takeIf { it in window.indices } ?: window.lastIndex
                TechnicalStudy(model, quote, window[localIndex], frame, quote.points.size - window.size + localIndex)
            }
        }
    }
    ChartContext(market, model, selected, ::reset, scenarios)
}

@Composable
private fun ChartContent(
    model: TerminalSession, points: List<PointV2>, frame: String, height: Dp, quote: Quote,
    index: Int, inspect: (Int) -> Unit, reset: () -> Unit, expanded: Boolean, onExpand: () -> Unit,
) {
    val colors = ink
    val layers = model.chartLayers
    val brief = quote.usableBrief.takeIf { ChartLayer.DONCHIAN in layers && index !in points.indices }
    val point = points.getOrNull(index) ?: points.last()
    var settings by rememberSaveable { mutableStateOf(false) }
    val enabled = if (ChartLayer.EMA in layers) model.enabled else emptySet()
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        EmaLegend(point, enabled, Modifier.weight(1f)) { settings = true }
        ExpandChart(expanded, onExpand)
    }
    if (settings) {
        AlertDialog(
            onDismissRequest = { settings = false }, containerColor = colors.surface,
            shape = RoundedCornerShape(16.dp), tonalElevation = 0.dp,
            title = { Text("Настройки графика", color = colors.text, fontSize = 20.sp) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    if (ChartLayer.EMA !in layers) {
                        Caption("Линии скрыты. Включить их можно в «Ещё → Правила разбора».")
                    }
                    EmaPicker(point, model.enabled, model::toggle)
                    if (frame == "d1") {
                        HorizontalDivider(Modifier.padding(vertical = 12.dp), color = colors.line)
                        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                            Text("Глубина истории", Modifier.weight(1f), color = colors.muted,
                                fontSize = 13.sp, lineHeight = 18.sp)
                            DepthMenu(model.months, model::interval)
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { settings = false }) { Text("Готово") } },
        )
    }
    PriceChart(points, frame, enabled, index, brief, onInspect = inspect,
        modifier = Modifier.fillMaxWidth().height(height), onReset = reset,
        gridColor = if (ChartLayer.GRID in layers) colors.grid else colors.surface,
        imageModifier = if (quote.previous) Modifier else Modifier.startupDraw(StartupStep.CHART))
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun TechnicalStudy(model: TerminalSession, quote: Quote, point: PointV2, frame: String, index: Int) {
    val chain = model.indicatorChain
    val choices by produceState(emptyList<ChartModel.Choice>()) { value = ChartModel.indicators() }
    // Hashing an entire history as a composition key costs O(bars) per cursor move.
    key(remember(chain, quote.points, quote.previous) { Any() }) {
        var menu by remember { mutableStateOf(false) }
        var outputMenu by remember { mutableStateOf(false) }
        var append by remember { mutableStateOf(false) }
        var input by remember { mutableStateOf<String?>(null) }
        var inputLine by remember { mutableStateOf<Int?>(null) }
        var editPeriod by remember { mutableStateOf(false) }
        val study by produceState<ChartModel.Study?>(null) {
            if (chain.isNotEmpty() && !quote.previous) value = ChartModel.study(chain, quote.points)
        }
        Box {
            Row(verticalAlignment = Alignment.CenterVertically) {
                TextButton(onClick = { append = false; menu = true }, enabled = model.indicatorReady && choices.isNotEmpty()) {
                    val tint = if (!model.indicatorReady || choices.isEmpty()) ink.muted else ink.accent
                    Text("Индикаторы", color = tint)
                    Icon(Icons.Default.KeyboardArrowDown, null, tint = tint)
                }
                if (chain.isNotEmpty()) {
                    TextButton(
                        onClick = {
                            val outputs = study?.outputs.orEmpty()
                            if (outputs.size == 1) {
                                input = outputs.single()
                                inputLine = null
                                append = true
                                menu = true
                            } else outputMenu = true
                        },
                        enabled = chain.size < 8 && !quote.previous && !study?.outputs.isNullOrEmpty(),
                    ) { Text("+ шаг") }
                }
            }
            DropdownMenu(expanded = outputMenu, onDismissRequest = { outputMenu = false }) {
                study?.outputs?.forEachIndexed { i, name ->
                    DropdownMenuItem(text = { Text("Линия ${i + 1}") }, onClick = {
                        input = name
                        inputLine = i + 1
                        outputMenu = false
                        append = true
                        menu = true
                    })
                }
            }
            DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                for (choice in choices) {
                    DropdownMenuItem(
                        text = {
                            Column {
                                Text(choice.name.uppercase())
                                if (append && choice.needsVolume) {
                                    Text("Требуются свечи с объёмом", fontSize = 12.sp)
                                }
                            }
                        },
                        enabled = !append || !choice.needsVolume,
                        onClick = {
                            val step = ChartModel.Step(choice.name, if (append) input else null,
                                inputLine = if (append) inputLine else null)
                            model.updateIndicatorChain(if (append) chain + step else listOf(step))
                            menu = false
                        },
                    )
                }
            }
        }
        if (chain.isNotEmpty()) {
            Caption("Цепочка: " + chain.joinToString(" → ") {
                (it.inputLine?.let { line -> "линия $line → " } ?: "") +
                    it.name.uppercase() + (it.period?.let { period -> " ($period)" } ?: "")
            })
            FlowRow(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                if (choices.firstOrNull { it.name == chain.last().name }?.acceptsPeriod == true) {
                    TextButton(onClick = { editPeriod = true }) { Text("Период") }
                }
                TextButton(onClick = { model.updateIndicatorChain(chain.dropLast(1)) }) { Text("Отменить шаг") }
                TextButton(onClick = { model.updateIndicatorChain(emptyList()) },
                    modifier = Modifier.semantics { contentDescription = "Сбросить индикаторы" }) {
                    Text("Сбросить")
                }
            }
            if (quote.previous) Caption("Индикатор недоступен · прошлый снимок", color = ink.warning)
            else Caption("FerroChart · ${point.bar.timestamp(frame)} · ${study?.at(index) ?: "Расчёт…"}")
        }
        if (editPeriod) {
            var text by remember { mutableStateOf(chain.last().period?.toString().orEmpty()) }
            val number = text.trim().toIntOrNull()
            val valid = text.isBlank() || (number != null && number in 1..4096)
            AlertDialog(
                onDismissRequest = { editPeriod = false },
                title = { Text("Период · ${chain.last().name.uppercase()}") },
                text = {
                    OutlinedTextField(text, { text = it }, singleLine = true,
                        label = { Text("Период") },
                        supportingText = { Text("От 1 до 4096; пустое поле — по умолчанию") },
                        isError = !valid, keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number))
                },
                confirmButton = {
                    TextButton(enabled = valid, onClick = {
                        model.updateIndicatorChain(chain.dropLast(1) + chain.last().copy(period = number))
                        editPeriod = false
                    }) { Text("Применить") }
                },
                dismissButton = { TextButton(onClick = { editPeriod = false }) { Text("Отмена") } },
            )
        }
    }
}

// Balance short, bounded rows using the actual pane
// and the widest unbroken child, including the user's font scaling.
@Composable
private fun BalancedRows(modifier: Modifier = Modifier, gap: Dp = 4.dp, content: @Composable () -> Unit) {
    Layout(content, modifier.fillMaxWidth()) { cells, bounds ->
        val width = bounds.maxWidth
        val space = gap.roundToPx()
        val minimum = maxOf(48.dp.roundToPx(), cells.maxOf { it.maxIntrinsicWidth(Constraints.Infinity) })
        val capacity = ((width + space) / (minimum + space)).coerceAtLeast(1)
        val rows = (cells.size + capacity - 1) / capacity
        val placed = ArrayList<Placeable>(cells.size)
        val xs = IntArray(cells.size)
        val ys = IntArray(cells.size)
        var top = 0
        repeat(rows) { row ->
            val columns = cells.size / rows + if (row < cells.size % rows) 1 else 0
            var tallest = 0
            repeat(columns) { col ->
                val i = placed.size
                val x = col * (width + space) / columns
                val end = (col + 1) * (width + space) / columns - space
                val child = cells[i].measure(Constraints.fixedWidth(end - x))
                placed.add(child)
                xs[i] = x
                ys[i] = top
                tallest = maxOf(tallest, child.height)
            }
            top += tallest + space
        }
        layout(width, top - space) {
            for (i in placed.indices) placed[i].placeRelative(xs[i], ys[i])
        }
    }
}

internal fun frameDescription(label: String) = when (label.last()) {
    'М' -> "${label.dropLast(1)} месяц"
    'Н' -> "${label.dropLast(1)} неделя"
    'Д' -> "${label.dropLast(1)} день"
    'ч' -> when (label) { "1ч" -> "1 час"; "4ч" -> "4 часа"; else -> "${label.dropLast(1)} часов" }
    'м' -> "${label.dropLast(1)} минут"
    else -> label
}

internal fun Modifier.frameTile(active: Boolean, colors: TerminalInk): Modifier {
    val tile = clip(controlShape).background(if (active) colors.tint else colors.inset)
    return if (active) tile.border(1.dp, colors.accent.copy(alpha = .46f), controlShape) else tile
}

@Composable
internal fun FramePicker(current: String, select: (String) -> Unit) {
    val colors = ink
    val other = current !in quickFrames
    var menu by remember { mutableStateOf(false) }
    val height = with(LocalDensity.current) { maxOf(42.dp, 20.sp.toDp() + 6.dp) }
    Row(Modifier.fillMaxWidth().padding(horizontal = 14.dp).height(height).clip(stripShape)
        .background(colors.surface).border(1.dp, colors.line, stripShape).selectableGroup()) {
        for (id in quickFrames) {
            val title = frames.getValue(id)
            val active = id == current
            Text(title, Modifier.weight(1f).fillMaxHeight()
                .background(if (active) colors.accent else colors.surface)
                .selectable(active, role = Role.RadioButton) { select(id) }
                .semantics { contentDescription = frameDescription(title) }
                .wrapContentHeight(),
                textAlign = TextAlign.Center, fontSize = 14.sp, lineHeight = 20.sp,
                color = if (active) colors.background else colors.text,
                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium)
            VerticalDivider(color = colors.line)
        }
        Box(Modifier.weight(if (other) 1.28f else .85f).fillMaxHeight()) {
            val tint = if (other) colors.background else colors.text
            Row(Modifier.fillMaxSize().background(if (other) colors.accent else colors.surface)
                .clickable(role = Role.Button, onClickLabel = "Выбрать другой интервал") { menu = true }
                .semantics {
                    selected = other
                    contentDescription = if (other) frameDescription(frames.getValue(current)) else "Другие интервалы"
                }, horizontalArrangement = Arrangement.Center, verticalAlignment = Alignment.CenterVertically) {
                if (other) Text(frames.getValue(current), color = tint,
                    fontSize = 14.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold)
                Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(if (other) 16.dp else 20.dp), tint = tint)
            }
            DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                for ((id, title) in frames) {
                    if (id in quickFrames) continue
                    DropdownMenuItem(
                        text = { Text(title, color = if (id == current) colors.accent else colors.text) },
                        modifier = Modifier.semantics {
                            selected = id == current
                            contentDescription = frameDescription(title)
                        },
                        onClick = { menu = false; select(id) },
                    )
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun EmaLegend(point: PointV2, enabled: Set<Int>, modifier: Modifier, open: () -> Unit) {
    val colors = ink
    Row(modifier.clip(stripShape).clickable(role = Role.Button, onClickLabel = "Настроить график", onClick = open)
        .heightIn(min = 48.dp).padding(start = 5.dp, top = 5.dp, bottom = 5.dp),
        verticalAlignment = Alignment.CenterVertically) {
        FlowRow(Modifier.weight(1f), horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp)) {
            if (enabled.isEmpty()) {
                Text("Настроить EMA", color = colors.accent, fontSize = 13.sp, lineHeight = 18.sp)
            }
            periods.forEachIndexed { index, period ->
                if (period in enabled) {
                    val value = point.ema.getOrNull(index)
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                        Spacer(Modifier.size(15.dp, 2.dp).background(colors.ema[index], stripShape))
                        Text("EMA ($period)", color = colors.muted, fontSize = 12.sp, lineHeight = 17.sp)
                        Text(value?.let(::price) ?: "—", color = colors.text, fontSize = 12.sp,
                            lineHeight = 17.sp, fontWeight = FontWeight.Medium)
                    }
                }
            }
        }
        Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(16.dp), tint = colors.muted)
    }
}

@Composable
private fun ExpandChart(expanded: Boolean, toggle: () -> Unit) {
    val colors = ink
    IconButton(onClick = toggle, modifier = Modifier.semantics {
        contentDescription = if (expanded) "Свернуть график" else "Развернуть график"
    }) {
        Spacer(Modifier.size(18.dp).drawBehind {
            val near = 1.dp.toPx()
            val far = size.width * .36f
            val corner = if (expanded) far else near
            val tip = if (expanded) near else far
            val stroke = 1.7.dp.toPx()
            repeat(4) { i ->
                rotate(i * 90f) {
                    val origin = Offset(corner, corner)
                    drawLine(colors.text, origin, Offset(tip, corner), stroke, cap = StrokeCap.Round)
                    drawLine(colors.text, origin, Offset(corner, tip), stroke, cap = StrokeCap.Round)
                }
            }
        })
    }
}

@Composable
private fun EmaPicker(point: PointV2, enabled: Set<Int>, toggle: (Int) -> Unit) {
    val colors = ink
    Text("Линии EMA", color = colors.muted, fontSize = 13.sp, lineHeight = 18.sp,
        modifier = Modifier.padding(bottom = 6.dp))
    BalancedRows {
        periods.forEachIndexed { i, period ->
            val active = period in enabled
            val tint = colors.ema[i]
            val value = point.ema.getOrNull(i)
            val amount = value?.let(::price) ?: "—"
            Column(Modifier.clip(controlShape)
                .background(if (active) tint.copy(alpha = .11f) else colors.surface)
                .border(1.dp, if (active) tint.copy(alpha = .42f) else colors.line, controlShape)
                .toggleable(active, role = Role.Checkbox) { toggle(period) }
                .semantics { contentDescription = "EMA $period" + if (value == null) ", прогрев" else "" }
                .heightIn(min = 48.dp).padding(horizontal = 4.dp, vertical = 5.dp),
                horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.Center) {
                Text(if (value == null) "$period·" else "$period",
                    color = if (active) colors.text else colors.muted,
                    fontSize = 14.sp, lineHeight = 19.sp, fontWeight = FontWeight.SemiBold)
                if (active) Spacer(Modifier.padding(top = 3.dp).size(18.dp, 3.dp).background(tint, controlShape))
                Text(amount, Modifier.padding(top = 3.dp),
                    color = colors.text, fontSize = 13.sp, lineHeight = 18.sp)
            }
        }
    }
    if (point.ema.any { it == null }) {
        Text("· Недостаточно свечей для расчёта", Modifier.padding(top = 6.dp),
            color = colors.muted, fontSize = 12.sp, lineHeight = 17.sp)
    }
}

@Composable
private fun DepthMenu(months: Int, select: (Int) -> Unit) {
    val colors = ink
    var open by remember { mutableStateOf(false) }
    fun label(value: Int) = when (value) {
        0 -> "Все свечи"
        12 -> "1 год"
        else -> "$value мес."
    }
    Box {
        Row(Modifier.clip(controlShape).clickable(role = Role.Button, onClickLabel = "Глубина истории") { open = true }
            .heightIn(min = 48.dp).padding(horizontal = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(label(months), color = colors.accent, fontSize = 13.sp, fontWeight = FontWeight.Medium)
            Icon(Icons.Default.KeyboardArrowDown, null, Modifier.size(18.dp), tint = colors.accent)
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            for (value in listOf(1, 3, 6, 12, 0)) {
                DropdownMenuItem(text = {
                    Text(label(value), color = if (months == value) colors.accent else colors.text)
                }, onClick = {
                    select(value)
                    open = false
                })
            }
        }
    }
}

@Composable
internal fun CandleEvidence(quote: Quote, point: PointV2, item: Instrument, frame: String) {
    val events = quote.observationsAt(point)
    if (events.isEmpty()) return
    HorizontalDivider(color = ink.line)
    for (event in events) {
        Column {
            Text(event.kind.title, color = ink.accent, fontWeight = FontWeight.SemiBold, fontSize = 14.sp)
            Caption(event.detail(item))
        }
    }
}

@Composable
internal fun CandleValues(point: PointV2) {
    val colors = ink
    val bar = point.bar
    Column(Modifier.fillMaxWidth().background(colors.inset, controlShape).padding(10.dp)) {
        BalancedRows(gap = 8.dp) {
            CandleValue("Открытие", bar.open)
            CandleValue("Максимум", bar.high)
            CandleValue("Минимум", bar.low)
            CandleValue("Закрытие", bar.close)
        }
        Text("Объём: ${String.format(russian, "%,d", bar.volume)} шт.", Modifier.padding(top = 8.dp),
            fontSize = 13.sp, lineHeight = 18.sp, color = colors.muted)
    }
}

@Composable
private fun CandleValue(label: String, value: Long) {
    val colors = ink
    Column {
        Text(label, fontSize = 12.sp, lineHeight = 17.sp, color = colors.muted)
        Text(price(value.toDouble()), fontSize = 14.sp, lineHeight = 20.sp, color = colors.text,
            fontWeight = FontWeight.Medium)
    }
}

@Composable
internal fun Change(percent: Double?) {
    val colors = ink
    val tint = when {
        percent == null || percent == 0.0 -> colors.muted
        percent > 0 -> colors.up
        else -> colors.down
    }
    Text(
        remember(percent) { percent?.let { String.format(russian, "%+.2f%%", it) } ?: "—" },
        Modifier.background(tint.copy(alpha = .11f), RoundedCornerShape(7.dp)).padding(7.dp, 3.dp),
        color = tint, lineHeight = 18.sp, fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
    )
}
