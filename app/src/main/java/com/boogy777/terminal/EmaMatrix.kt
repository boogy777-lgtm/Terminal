package com.boogy777.terminal

import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.layout.layout
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.*

private enum class Relation(val sign: String, val label: String) {
    Above("↑", "выше"), Below("↓", "ниже"), Equal("=", "равно"), Warming("—", "прогрев");

    fun tint(colors: TerminalInk) = when (this) {
        Above -> colors.up
        Below -> colors.down
        Equal -> colors.accent
        Warming -> colors.muted
    }
}

private val tile = RoundedCornerShape(9.dp)
private val cellGap = 3.dp

private val Quote?.loadingCells get() = this == null || (pending && error == null && points.isEmpty())

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun EmaMatrix(market: Market, selectedFrame: String, onPick: (String) -> Unit, modifier: Modifier = Modifier) {
    val colors = ink
    val instrument = market.selected
    var inspected by rememberSaveable(instrument.key, market.demo, selectedFrame) { mutableStateOf<String?>(null) }
    var focus by rememberSaveable { mutableIntStateOf(0) }
    ChartCard(modifier) {
        FlowRow(Modifier.fillMaxWidth().padding(horizontal = 4.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp)) {
            for (relation in Relation.entries) {
                Text("${relation.sign} ${relation.label}", color = relation.tint(colors),
                    fontSize = 13.sp, lineHeight = 18.sp, fontWeight = FontWeight.Medium)
            }
        }
        if (frames.keys.any { market.study(it)?.previous == true }) {
            Text("* Предыдущий снимок", color = colors.warning, fontSize = 13.sp, lineHeight = 18.sp)
        }
        HorizontalDivider(color = colors.line)
        // Keep all headers and rows on one scroll axis. At normal phone widths
        // the grid fills the pane; on narrower panes no touch target shrinks.
        Column(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).layout { measurable, bounds ->
            val cell = maxOf(48.dp.roundToPx(), 34.sp.roundToPx())
            val minimum = cell * (periods.size + 1) + cellGap.roundToPx() * periods.size
            val child = measurable.measure(Constraints.fixedWidth(maxOf(bounds.minWidth, minimum)))
            layout(child.width, child.height) { child.placeRelative(0, 0) }
        }, verticalArrangement = Arrangement.spacedBy(cellGap)) {
            Row(Modifier.fillMaxWidth().padding(vertical = 8.dp),
                horizontalArrangement = Arrangement.spacedBy(cellGap)) {
                Text("ТФ", Modifier.weight(1f), color = colors.muted, textAlign = TextAlign.Center, fontSize = 13.sp)
                for (period in periods) Text("$period", Modifier.weight(1f), color = emaColor(period),
                    textAlign = TextAlign.Center, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
            }
            for ((frame, label) in frames) {
                val quote = market.study(frame)
                MatrixRow(label, frame == selectedFrame, quote, open = { onPick(frame) }) { period ->
                    focus = period
                    inspected = frame
                }
                if (quote?.previous == true && quote.error != null) QuoteNotice(quote)
            }
        }
        Text("Интервал открывает график, ячейка — значения EMA.",
            Modifier.padding(horizontal = 4.dp, vertical = 8.dp), color = colors.muted,
            fontSize = 13.sp, lineHeight = 18.sp)
    }
    inspected?.let { frame ->
        val quote = market.study(frame)
        AlertDialog(onDismissRequest = { inspected = null }, containerColor = colors.surface,
            shape = RoundedCornerShape(16.dp), tonalElevation = 0.dp,
            title = { Text("${instrument.ticker} · EMA $focus", color = colors.text, fontSize = 20.sp) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState()), Arrangement.spacedBy(8.dp)) {
                    SnapshotLine(frame, quote, instrument)
                    quote?.points?.lastOrNull()?.let { point ->
                        periods.forEachIndexed { i, period ->
                            val fill = if (period == focus) colors.tint else colors.surface
                            FlowRow(Modifier.fillMaxWidth().background(fill, tile).padding(8.dp),
                                horizontalArrangement = Arrangement.SpaceBetween) {
                                Text("EMA $period", Modifier.padding(end = 8.dp), color = emaColor(period),
                                    fontWeight = FontWeight.SemiBold)
                                Text(point.ema.getOrNull(i)?.let { instrument.quotePrice(it) } ?: "Прогрев",
                                    color = colors.text, fontWeight = FontWeight.Medium)
                            }
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { inspected = null; onPick(frame) }) { Text("На график") } },
            dismissButton = { TextButton(onClick = { inspected = null }) { Text("Закрыть") } })
    }
}

@Composable
private fun MatrixRow(label: String, active: Boolean, quote: Quote?, open: () -> Unit, inspect: (Int) -> Unit) {
    val colors = ink
    val point = quote?.points?.lastOrNull()
    val old = quote?.previous == true
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(cellGap),
        verticalAlignment = Alignment.CenterVertically) {
        Text(if (old) "$label*" else label, Modifier.weight(1f).frameTile(active, colors)
            .clickable(role = Role.Button, onClickLabel = "Открыть график $label", onClick = open)
            .semantics { selected = active; contentDescription = frameDescription(label) }
            .heightIn(min = 48.dp).wrapContentHeight(),
            color = if (old) colors.warning else if (active) colors.accent else colors.text,
            textAlign = TextAlign.Center, fontSize = 14.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold)
        when {
            quote.loadingCells -> repeat(periods.size) { i ->
                val loading = if (i == 0) Modifier.semantics { contentDescription = "$label, загрузка" } else Modifier
                Bone(Modifier.weight(1f).height(48.dp).then(loading))
            }
            point == null -> Text(quote?.error ?: "Нет свечей", Modifier.weight(periods.size.toFloat()),
                textAlign = TextAlign.Center, color = if (quote?.error != null) colors.down else colors.muted,
                fontSize = 13.sp, lineHeight = 18.sp)
            else -> periods.forEachIndexed { index, period ->
                val value = point.ema.getOrNull(index)
                val relation = when {
                    value == null -> Relation.Warming
                    point.bar.close > value -> Relation.Above
                    point.bar.close < value -> Relation.Below
                    else -> Relation.Equal
                }
                MatrixCell(value, relation, "$label, EMA $period" + if (old) ", прошлый снимок" else "",
                    Modifier.weight(1f)) { inspect(period) }
            }
        }
    }
}

@Composable
private fun MatrixCell(value: Double?, relation: Relation, label: String, modifier: Modifier, inspect: () -> Unit) {
    val amount = remember(value) { value?.let(::price) }
    val tint = relation.tint(ink)
    Column(modifier.clip(tile).background(tint.copy(alpha = if (value == null) .06f else .11f))
        .clickable(role = Role.Button, onClickLabel = "Показать значения EMA", onClick = inspect)
        .clearAndSetSemantics { contentDescription = "$label, ${relation.label} ${amount.orEmpty()}" }
        .heightIn(min = 48.dp), verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally) {
        Text(relation.sign, color = tint, fontWeight = FontWeight.SemiBold, fontSize = 20.sp, lineHeight = 23.sp)
        // Only place a second line when the entire formatted price fits the actual pane.
        if (amount != null) Text(amount, Modifier.layout { measurable, bounds ->
            if (bounds.maxWidth < 66.sp.toPx()) return@layout layout(0, 0) {}
            val full = measurable.measure(bounds.copy(maxWidth = Constraints.Infinity))
            if (full.width + 4.dp.roundToPx() <= bounds.maxWidth)
                layout(full.width, full.height) { full.place(0, 0) }
            else layout(0, 0) {}
        }, color = tint, fontSize = 12.sp, lineHeight = 16.sp)
    }
}

@Composable
private fun SnapshotLine(frame: String, quote: Quote?, instrument: Instrument) {
    val colors = ink
    val bar = quote?.points?.lastOrNull()?.bar
    val label = frames.getValue(frame)
    if (quote.loadingCells) {
        Bone(Modifier.fillMaxWidth(.8f).height(18.dp).semantics { contentDescription = "$label, загрузка" })
        return
    }
    if (quote == null || bar == null) {
        Text("$label · ${quote?.error ?: "Нет свечей"}",
            color = if (quote?.error != null) colors.down else colors.muted, fontSize = 13.sp, lineHeight = 18.sp)
        return
    }
    Text("$label · ${bar.timestamp(frame)} · Закрытие ${instrument.quotePrice(bar.close)}",
        color = colors.text, fontSize = 13.sp, lineHeight = 18.sp)
    QuoteNotice(quote)
}
