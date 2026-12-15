package com.boogy777.terminal

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.ObservationKindV1
import uniffi.terminal_ffi.ObservationV1
import java.time.LocalDate
import java.util.Locale

private val journalShape = RoundedCornerShape(8.dp)
private val ru = Locale.forLanguageTag("ru-RU")
private val funnel = glyph("Filter", "M3 4H21L14 12V19L10 21V12Z")
private val downArrow = glyph("Expand", "M6 9L12 15L18 9")
private val nextArrow = glyph("Next", "M9 5L16 12L9 19")
private val rise = glyph("Rise", "M2 18L9 11L13 15L22 6M15 6H22V13")
private val fall = glyph("Fall", "M2 6L9 13L13 9L22 18M15 18H22V11")
private val volumeBars = glyph("Volume", "M3 20H21M5 16V12M10 16V8M15 16V10M20 16V4")
private val plot = glyph("Plot", "M3 3V21H21M6 15L11 10L15 13L21 6")
private const val pageSize = 12

@Composable
private fun Modifier.journalFrame() = fillMaxWidth().clip(journalShape)
    .background(ink.surface).border(1.dp, ink.line, journalShape)

private fun observationWindow(frame: String) = "20 свечей (${frames.getValue(frame)})"

internal val ObservationKindV1.title: String get() = when (this) {
    ObservationKindV1.CROSS_UP -> "Переход выше EMA 21"
    ObservationKindV1.CROSS_DOWN -> "Переход ниже EMA 21"
    ObservationKindV1.BREAK_HIGH -> "Пробой максимума за 20 свечей"
    ObservationKindV1.BREAK_LOW -> "Пробой минимума за 20 свечей"
    ObservationKindV1.VOLUME -> "Всплеск объёма"
}

internal fun ObservationV1.detail(item: Instrument): String =
    if (kind == ObservationKindV1.VOLUME) {
        "%.2f × среднего за 20 свечей".format(ru, reference)
    } else {
        "Уровень ${item.quotePrice(reference)}"
    }

private data class Entry(val item: Instrument, val bar: BarV2, val event: ObservationV1) {
    val time = bar.time
    val date = bar.date
}

private data class CalendarCandle(val time: CandleTime, val items: List<Instrument>)

private val Market.issues get() = quotes.values.count { it.error != null } + studies.values.count { it.error != null }
private val Market.sourceLabel get() = if (demo) "Демо" else "MOEX"

@Composable
private fun JournalMenu(
    labels: List<String>, index: Int, choose: (Int) -> Unit, trigger: @Composable (() -> Unit) -> Unit,
) {
    var open by remember { mutableStateOf(false) }
    Box {
        trigger { open = true }
        DropdownMenu(open, { open = false }) {
            labels.forEachIndexed { i, label ->
                DropdownMenuItem(text = { Text(label, color = if (i == index) ink.accent else ink.text,
                    fontWeight = if (i == index) FontWeight.Bold else FontWeight.Normal) },
                    onClick = { open = false; choose(i) })
            }
        }
    }
}

@Composable
internal fun Events(
    market: Market,
    model: TerminalViewModel,
    inspect: (Instrument, String, CandleTime) -> Unit,
) {
    var tab by rememberSaveable { mutableIntStateOf(0) }
    var scope by rememberSaveable { mutableIntStateOf(0) }
    var filter by rememberSaveable { mutableIntStateOf(0) }
    var errorsOnly by rememberSaveable { mutableStateOf(false) }
    val issues = market.issues
    val data = tab == 2
    val frame = if (scope == 0) model.frame else "d1"
    val eventFilters = remember {
        listOf("Все типы событий") + ObservationKindV1.entries.map { it.title }
    }
    PageTitle("События") {
        val selected = if (data) (if (errorsOnly) 1 else 0) else filter
        JournalMenu(if (data) listOf("Все статусы", "Только ошибки") else eventFilters, selected,
            { if (data) errorsOnly = it == 1 else filter = it }) { open ->
            IconButton(open, Modifier.size(38.dp).background(if (selected == 0) ink.background else ink.tint, journalShape)) {
                Icon(funnel, if (data) "Фильтр данных" else "Фильтр событий", Modifier.size(22.dp),
                    tint = if (selected == 0) ink.text else ink.accent)
            }
        }
    }
    LineTabs(listOf("Рынок", "Календарь", if (issues == 0) "Данные" else "Данные · $issues"), tab, gutters) { tab = it }
    if (data) {
        DataStatus(market, errorsOnly, model::refresh)
        return
    }
    val favorites = model.favorites.intersect(market.quotes.keys)
    val selected = market.selected
    val list = market.watchlist
    val options = listOf(selected.ticker, "Избранное · ${favorites.size}", "Все · ${list.size}")
    JournalMenu(options, scope, { scope = it }) { open ->
        Row(gutters.journalFrame().clickable(role = Role.Button, onClick = open)
            .heightIn(min = 38.dp).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            Text("Мои инструменты", Modifier.weight(1f), fontSize = 14.sp, fontWeight = FontWeight.Medium)
            Caption(options[scope], color = ink.accent)
            Icon(downArrow, null, Modifier.padding(start = 8.dp).size(18.dp), tint = ink.muted)
        }
    }
    if (scope == 0) {
        FramePicker(model.frame, model::selectFrame)
    } else {
        Caption("Интервал · 1Д", gutters, ink.muted)
    }
    val quotes = market.quotes
    val selectedQuote = market.study(frame) ?: Quote()
    val series = remember(scope, selected, favorites, quotes, list, frame, selectedQuote) {
        when (scope) {
            0 -> mapOf(selected to selectedQuote)
            else -> {
                val items = if (scope == 1) list.filter { it.key in favorites } else list
                items.associateWith { quotes.getValue(it.key) }
            }
        }
    }
    if (series.isEmpty()) {
        Caption("В избранном пока нет инструментов. Отметьте звёздочкой бумаги в списке.", gutters)
        return
    }
    val calendar = tab == 1
    val kind = ObservationKindV1.entries.getOrNull(filter - 1)
    if (kind != null) {
        Row(gutters.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Caption(kind.title, Modifier.weight(1f), ink.accent)
            Text("Сбросить", Modifier.clickable { filter = 0 }.padding(6.dp), color = ink.accent, fontSize = 13.sp)
        }
    }
    val rows = series.values
    val single = rows.singleOrNull()
    val needBrief = !calendar || kind != null
    if (single != null && (single.pending || single.error != null || single.points.isEmpty() ||
            (needBrief && single.usableBrief == null))) {
        Sheet(gutters) { Unavailable(single, model::refresh) }
        return
    }
    val loading = rows.any { it.pending }
    val missing = rows.count { !it.pending && (it.error != null || it.points.isEmpty() || (needBrief && it.usableBrief == null)) }
    if (missing > 0 || rows.any { it.previous }) {
        val warning = if (rows.any { it.previous }) "Прошлые снимки скрыты" else "Нет данных для $missing из ${rows.size}"
        Row(gutters.fillMaxWidth().clickable { tab = 2 }.padding(vertical = 6.dp)) {
            Caption(warning, Modifier.weight(1f), ink.warning)
            Caption("Проверить данные", color = ink.accent)
        }
    }
    if (missing == rows.size) return
    val entries = remember(series, kind, frame) {
        buildList {
            for ((item, quote) in series) {
                val brief = quote.usableBrief ?: continue
                for (event in brief.events) if (kind == null || event.kind == kind) {
                    val bar = quote.points.getOrNull(event.index)?.bar ?: continue
                    add(Entry(item, bar, event))
                }
            }
        }.sortedByDescending { it.time }
    }
    if (loading) {
        if (rows.all { it.pending }) {
            Column(gutters.padding(top = 8.dp)) { LoadingRows(4) }
            return
        }
        Caption("Загружаются остальные инструменты…", gutters)
    }
    if (calendar && (kind == null || entries.isNotEmpty())) {
        HistoryCalendar(series, entries, kind, frame, inspect)
    } else if (entries.isEmpty()) {
        if (!loading) Caption("За последние ${observationWindow(frame)} подходящих событий нет.", gutters)
    } else {
        var count by rememberSaveable(scope, selected.key, kind, frame) { mutableIntStateOf(pageSize) }
        for (i in 0 until minOf(count, entries.size)) {
            val entry = entries[i]
            if (i == 0 || entries[i - 1].date != entry.date) {
                Text(remember(entry.date) { LocalDate.parse(entry.date).format(dateLabel) }, gutters,
                    color = ink.text, fontSize = 15.sp, lineHeight = 19.sp, fontWeight = FontWeight.SemiBold)
            }
            key(frame, entry.time, entry.event.kind, entry.item.key) {
                EventRow(entry, market.sourceLabel, frame) { inspect(entry.item, frame, entry.time) }
            }
        }
        if (entries.size > count) OutlinedButton({ count += pageSize }, gutters.fillMaxWidth(), shape = journalShape) {
            Text("Ещё события")
        }
    }
}

@Composable
private fun EventRow(entry: Entry, source: String, frame: String, inspect: () -> Unit) {
    val event = entry.event
    val volume = event.kind == ObservationKindV1.VOLUME
    val up = event.kind == ObservationKindV1.CROSS_UP || event.kind == ObservationKindV1.BREAK_HIGH
    val color = when { volume -> ink.warning; up -> ink.up; else -> ink.down }
    val tag = when (event.kind) {
        ObservationKindV1.CROSS_UP, ObservationKindV1.CROSS_DOWN -> "EMA 21"
        ObservationKindV1.BREAK_LOW, ObservationKindV1.BREAK_HIGH -> "Пробой"
        ObservationKindV1.VOLUME -> "Объём"
    }
    val time = entry.time.clockLabel(frame)?.let { " · $it" }.orEmpty()
    Row(gutters.journalFrame().clickable(role = Role.Button, onClickLabel = "Открыть свечу события", onClick = inspect)
        .heightIn(min = 80.dp).padding(horizontal = 11.dp, vertical = 7.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Icon(when { volume -> volumeBars; up -> rise; else -> fall }, null,
            Modifier.size(32.dp).background(color.copy(alpha = .10f), journalShape).padding(5.dp), tint = color)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(1.dp)) {
            Text("${entry.item.ticker}$time · Закрытие ${entry.item.quotePrice(entry.bar.close)}",
                color = ink.muted, fontSize = 12.sp, lineHeight = 15.sp)
            Text(event.kind.title, fontWeight = FontWeight.Bold, fontSize = 15.sp, lineHeight = 18.sp)
            Text(event.detail(entry.item), color = ink.muted, fontSize = 13.sp, lineHeight = 16.sp)
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(tag, Modifier.border(1.dp, color.copy(alpha = .55f), RoundedCornerShape(4.dp)).padding(5.dp, 1.dp),
                    color = color, fontSize = 10.sp, lineHeight = 13.sp, fontWeight = FontWeight.Medium)
                Text("  ·  $source · ${frames.getValue(frame)}", color = ink.muted, fontSize = 11.sp, lineHeight = 14.sp)
            }
        }
        Icon(plot, "На график", Modifier.size(34.dp).border(1.dp, ink.line, journalShape).padding(7.dp), tint = ink.accent)
    }
}

@Composable
private fun HistoryCalendar(
    series: Map<Instrument, Quote>,
    entries: List<Entry>,
    kind: ObservationKindV1?,
    frame: String,
    inspect: (Instrument, String, CandleTime) -> Unit,
) {
    val eventCounts = remember(entries) { entries.groupingBy { it.time }.eachCount() }
    val single = series.entries.singleOrNull()
    val direct = single?.takeIf { kind == null && !it.value.pending && it.value.error == null }
    val candles = remember(series, entries, kind, frame) {
        if (direct != null) emptyList()
        else {
            val byTime = sortedMapOf<CandleTime, MutableSet<Instrument>>(reverseOrder())
            fun add(time: CandleTime, item: Instrument) {
                byTime.getOrPut(time) { linkedSetOf() }.add(item)
            }
            if (kind == null) {
                for ((item, quote) in series) if (!quote.pending && quote.error == null) {
                    for (point in quote.points) add(point.bar.time, item)
                }
            } else {
                for (entry in entries) add(entry.time, entry.item)
            }
            byTime.map { (time, items) -> CalendarCandle(time, items.toList()) }
        }
    }
    val total = direct?.value?.points?.size ?: candles.size
    var offset by rememberSaveable(series.keys, kind, frame) { mutableIntStateOf(0) }
    val start = offset.coerceAtMost((total - 1).coerceAtLeast(0) / pageSize * pageSize)
    val end = minOf(start + pageSize, total)
    val visible = if (direct == null) {
        candles.subList(start, end)
    } else {
        // Reviewed points preserve the source's ascending CandleTime order; read the tail first.
        buildList {
            for (index in start until end) {
                val point = direct.value.points[direct.value.points.lastIndex - index]
                add(CalendarCandle(point.bar.time, listOf(direct.key)))
            }
        }
    }
    Row(gutters.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text(if (frame == "d1") "История дневных свечей" else "История свечей · ${frames.getValue(frame)}",
            Modifier.weight(1f), fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
        TextButton({ offset = start - pageSize }, enabled = start > 0) { Text("Новее") }
        TextButton({ offset = start + pageSize }, enabled = end < total) { Text("Раньше") }
    }
    Column(gutters.journalFrame()) {
        visible.forEachIndexed { index, candle ->
            val count = eventCounts[candle.time] ?: 0
            if (index > 0) HorizontalDivider(color = ink.line)
            key(frame, candle.time) {
                JournalMenu(candle.items.map { "${it.ticker} · ${it.name}" }, -1,
                    { inspect(candle.items[it], frame, candle.time) }) { open ->
                    Row(Modifier.fillMaxWidth().clickable(role = Role.Button) {
                        if (candle.items.size == 1) inspect(candle.items.first(), frame, candle.time) else open()
                    }.heightIn(min = 48.dp).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text(remember(candle.time, frame) { candle.time.timestamp(frame) }, Modifier.weight(1f),
                            fontSize = 14.sp, fontWeight = FontWeight.Medium)
                        Caption(if (candle.items.size == 1) candle.items.first().ticker else "Свечей: ${candle.items.size}")
                        if (count > 0) Caption("  ·  Событий: $count", color = ink.accent)
                        Icon(nextArrow, null, Modifier.padding(start = 6.dp).size(16.dp), tint = ink.muted)
                    }
                }
            }
        }
    }
}

@Composable
private fun StatusRow(label: String, quote: Quote?, frame: String) {
    Row(Modifier.fillMaxWidth().heightIn(min = 34.dp).padding(vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(label, Modifier.width(60.dp), fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
        val stamp = remember(quote, frame) { quote?.points?.lastOrNull()?.bar?.timestamp(frame) }
        when {
            quote == null -> Caption("Загрузка при выборе")
            quote.previous -> Caption("${quote.error ?: "Обновление"} · прошлый снимок: $stamp", color = ink.warning)
            quote.pending -> Bone(Modifier.fillMaxWidth(.7f).height(14.dp))
            quote.error != null -> Caption(quote.error, color = ink.down)
            else -> Caption(stamp ?: "Нет свечей", color = ink.text)
        }
    }
}

@Composable
private fun DataStatus(market: Market, errorsOnly: Boolean, refresh: () -> Unit) {
    val issues = market.issues
    Caption("${market.sourceLabel} · по ${market.through.format(dateLabel)} включительно, МСК", gutters)
    if (issues > 0) Caption("Ошибок загрузки: $issues. Проверьте источник или повторите запрос.", gutters, ink.warning)
    else if (errorsOnly) Caption("Ошибок загрузки нет", gutters)
    OutlinedButton(refresh, gutters.fillMaxWidth(), enabled = !market.loading, shape = journalShape) {
        Text(when { market.loading -> "Загрузка данных…"; issues > 0 -> "Повторить загрузку"; else -> "Обновить данные" })
    }
    if (!errorsOnly || market.quotes.values.any { it.error != null }) {
        Caption("Дневные свечи · последняя дата", gutters)
        Column(gutters.journalFrame().padding(horizontal = 12.dp, vertical = 4.dp)) {
            for ((ticker, quote) in market.quotes) if (!errorsOnly || quote.error != null) StatusRow(ticker, quote, "d1")
        }
    }
    if (!errorsOnly || market.studies.values.any { it.error != null }) {
        Caption("Другие интервалы · ${market.selected.ticker}", gutters)
        Column(gutters.journalFrame().padding(horizontal = 12.dp, vertical = 4.dp)) {
            for ((key, label) in frames) if (key != "d1" && (!errorsOnly || market.study(key)?.error != null)) {
                StatusRow(label, market.study(key), key)
            }
        }
    }
}

private val exchange = glyph("Exchange", "M2 9L12 3L22 9H2ZM5 12V18M10 12V18M14 12V18M19 12V18M3 21H21")
private val demoIcon = glyph("Demo", "M4 4H20V17H4ZM8 21H16M12 17V21M7 13L10 10L13 12L17 8")
private val reload = glyph("Reload", "M20 4V10H14M4 20V14H10M20 10A8 8 0 0 0 5 7M4 14A8 8 0 0 0 19 17")
private val history = glyph("History", "M3 5H21V21H3ZM7 3V7M17 3V7M3 10H21M7 14H9M13 14H16M7 17H9")
private val matrixIcon = glyph("Matrix", "M3 4H21V20H3ZM3 10H21M3 15H21M9 4V20M15 4V20")
private val rules = glyph("Rules", "M4 3H20V21H4ZM8 8H16M8 12H16M8 16H13")
private val themeIcon = glyph("Appearance", "M12 3A9 9 0 1 1 12 21A9 9 0 1 1 12 3ZM12 3V21M15 7V17M18 10V14")
private val aboutIcon = glyph("Info", "M12 3A9 9 0 1 1 12 21A9 9 0 1 1 12 3ZM12 11V16M12 7.5V8")
private enum class Detail(val title: String) {
    HISTORY("История котировок"), RULES("Правила разбора"), THEME("Оформление"), ABOUT("О приложении")
}

@Composable
private fun SettingsGroup(title: String, content: @Composable ColumnScope.() -> Unit) {
    val colors = ink
    Text(title, gutters.fillMaxWidth().drawBehind {
        val y = size.height - 1.dp.toPx()
        drawLine(colors.line, Offset(0f, y), Offset(size.width, y), 1.dp.toPx())
        drawLine(colors.accent, Offset(0f, y), Offset(36.dp.toPx(), y), 2.dp.toPx())
    }.padding(bottom = 6.dp), fontSize = 15.sp, lineHeight = 19.sp, fontWeight = FontWeight.SemiBold)
    Column(gutters.journalFrame(), content = content)
}

@Composable
private fun Setting(
    icon: ImageVector, title: String, status: String, enabled: Boolean = true,
    trailing: @Composable () -> Unit = {}, click: () -> Unit,
) {
    Row(Modifier.fillMaxWidth().clickable(enabled = enabled, role = Role.Button, onClick = click)
        .heightIn(min = 50.dp).padding(horizontal = 12.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Icon(icon, null, Modifier.size(21.dp), tint = ink.accent)
        Column(Modifier.weight(1f)) {
            Text(title, fontSize = 15.sp, lineHeight = 19.sp, fontWeight = FontWeight.Medium)
            Text(status, fontSize = 12.sp, lineHeight = 16.sp, color = ink.muted)
        }
        trailing()
        Icon(nextArrow, null, Modifier.size(16.dp), tint = ink.muted)
    }
}

@Composable
internal fun Preferences(market: Market, model: TerminalViewModel, source: () -> Unit) {
    var detail by rememberSaveable { mutableStateOf<Detail?>(null) }
    var ownerOpen by rememberSaveable { mutableStateOf(false) }
    var workspaceOpen by rememberSaveable { mutableStateOf(false) }
    val separator = Modifier.padding(start = 43.dp)
    val cutoff = "По ${market.through.format(dateLabel)} · МСК"
    PageTitle("Ещё")
    Caption("На устройстве — история закрытых свечей. Фонового наблюдения нет.", gutters)
    SettingsGroup("Источники") {
        Setting(exchange, "MOEX", "Московская биржа · TQBR и RFUD", trailing = {
            if (!market.demo) Badge("Выбран", ink.accent)
        }) { if (market.demo) model.switchSource(false) else source() }
        HorizontalDivider(separator, color = ink.line)
        Setting(demoIcon, "Демо", "Синтетические данные · без сети", trailing = {
            if (market.demo) Badge("Выбран", ink.accent)
        }) { if (!market.demo) model.switchSource(true) else source() }
        HorizontalDivider(separator, color = ink.line)
        val supported = android.os.Build.VERSION.SDK_INT >= 24
        Setting(
            ownerIcon, "Снимок сервера",
            if (supported) "Котировки и накопленные тревоги · чтение" else "Требуется Android 7 или новее",
            enabled = supported,
        ) { ownerOpen = true }
    }
    SettingsGroup("История и данные") {
        val ready = market.quotes.values.count { !it.pending && it.error == null && it.points.isNotEmpty() }
        val status = when {
            market.loading -> "Загрузка данных…"
            market.issues > 0 -> "Ошибок загрузки: ${market.issues}"
            else -> "Дневные ряды: $ready из ${market.quotes.size}"
        }
        Setting(reload, "Обновить данные", status, enabled = !market.loading, click = model::refresh)
        HorizontalDivider(separator, color = ink.line)
        Setting(history, Detail.HISTORY.title, cutoff, enabled = market.watchlist.isNotEmpty()) { detail = Detail.HISTORY }
        market.study("d1")?.let { daily ->
            daily.storageError?.let { Caption(it, color = ink.warning) }
            daily.restored?.let { saved ->
                val stage = when {
                    daily.pending -> "сверяем с источником"
                    daily.previous -> "обновить не удалось"
                    else -> "история обновлена"
                }
                Caption("${market.selected.ticker} · восстановлено по ${saved.cursor} · $stage")
            }
            if (daily.restored == null && daily.savedCursor != null) {
                Caption("${market.selected.ticker} · сохранено по ${daily.savedCursor}")
            }
        }
    }
    SettingsGroup("Локальный анализ") {
        Setting(matrixIcon, "Матрица EMA", if (market.watchlist.isEmpty()) "Список пуст"
            else "${market.selected.ticker} · ${frames.size} интервалов",
            enabled = market.watchlist.isNotEmpty(), click = model::openMatrix)
        HorizontalDivider(separator, color = ink.line)
        Setting(rules, Detail.RULES.title, "EMA, диапазон и объём", trailing = {
            Text("Методика", Modifier.border(1.dp, ink.accent, journalShape).padding(9.dp, 5.dp),
                fontSize = 12.sp, lineHeight = 16.sp, color = ink.accent)
        }) { detail = Detail.RULES }
    }
    SettingsGroup("Приложение") {
        Setting(workspaceIcon, "Рабочая область", "Вкладки и графики с компьютера") { workspaceOpen = true }
        HorizontalDivider(separator, color = ink.line)
        Setting(themeIcon, Detail.THEME.title, model.appearance.title) { detail = Detail.THEME }
        HorizontalDivider(separator, color = ink.line)
        Setting(aboutIcon, Detail.ABOUT.title, "Terminal для Android") { detail = Detail.ABOUT }
    }
    if (ownerOpen) OwnerDialog(model) {
        model.disconnectOwner()
        ownerOpen = false
    }
    if (workspaceOpen) WorkspaceDialog(model.workspace) { workspaceOpen = false }
    val active = detail ?: return
    AlertDialog(
        onDismissRequest = { detail = null }, containerColor = ink.surface, title = { Text(active.title) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                when (active) {
                    Detail.HISTORY -> {
                        Caption("${market.selected.ticker} · ${market.sourceLabel} · $cutoff", color = ink.accent)
                        for ((key, label) in frames) StatusRow(label, market.study(key), key)
                        Caption("Недели и месяцы — только завершённые. При обновлении история загружается заново.")
                    }
                    Detail.RULES -> {
                        Text("Контекст интервала зависит от закрытия и взаимного положения EMA 21 и EMA 50.")
                        Text("Диапазон — максимум и минимум предыдущих 20 свечей. Пробой отмечается по закрытию.",
                            Modifier.padding(vertical = 10.dp))
                        Text("Интервал ${frames.getValue(model.frame)}: за последние 20 свечей отмечаются пробои, пересечения EMA 21 и объём от 1,5 среднего за предыдущие 20 свечей.")
                    }
                    Detail.THEME -> Column(Modifier.selectableGroup()) {
                        for (theme in Appearance.entries) {
                            val selected = theme == model.appearance
                            Row(Modifier.fillMaxWidth().selectable(selected, role = Role.Tab) {
                                model.theme(theme)
                                detail = null
                            }.heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
                                RadioButton(selected, onClick = null)
                                Text(theme.title, Modifier.padding(start = 12.dp))
                            }
                        }
                    }
                    Detail.ABOUT -> Text(
                        "Terminal показывает историю котировок MOEX или демоданные. " +
                            "Расчёты выполняются на устройстве и прекращаются при остановке приложения.\n\n" +
                            "ИИ-аналитик DSH на этом устройстве не подключён. " +
                            "Графики и сценарии работают без него. Торговые заявки не отправляются."
                    )
                }
            }
        },
        confirmButton = { TextButton({ detail = null }) { Text("Закрыть") } },
    )
}
