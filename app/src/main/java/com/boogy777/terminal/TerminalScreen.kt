package com.boogy777.terminal

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.layout
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import uniffi.terminal_ffi.PointV2

@Composable
internal fun TerminalScreen(market: Market, model: TerminalSession) {
    var chooseSource by rememberSaveable { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    val listPage = model.listPage
    var discard by remember { mutableStateOf<(() -> Unit)?>(null) }
    var origin by rememberSaveable { mutableStateOf(Destination.OVERVIEW) }
    val page = model.page
    var showRules by rememberSaveable(page) { mutableStateOf(false) }
    val loading = market.loading
    val returnState = key(market.demo) { rememberSaveableStateHolder() }
    fun leave(action: () -> Unit) {
        val editor = listPage?.editor
        if (editor != null && editor.draft != editor.original) discard = action else action()
    }
    fun navigate(target: Destination) = leave {
        model.listPage = null
        showRules = false
        origin = Destination.OVERVIEW
        model.navigate(target)
    }
    fun openChart(item: Instrument, timeframe: String, time: CandleTime?) {
        origin = page
        if (time == null) model.openChart(timeframe)
        else model.inspectCandle(CandleLink(market.demo, item, timeframe, time))
    }
    fun back() {
        when {
            listPage is ListPage.Editor -> leave { model.listPage = listPage.parent }
            listPage != null -> model.listPage = listPage.parent
            showRules -> showRules = false
            page != Destination.CHART -> navigate(Destination.OVERVIEW)
            model.matrix -> model.openChart(model.frame)
            else -> navigate(origin)
        }
    }
    BackHandler(enabled = (listPage != null || page != Destination.OVERVIEW) && !chooseSource) { back() }
    Scaffold(
        modifier = Modifier.imePadding().startupDraw(StartupStep.SHELL),
        containerColor = ink.background, contentColor = ink.text,
        bottomBar = { BottomDestinations(page, ::navigate) },
        topBar = {
            Row(
                Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.safeDrawing.only(
                    WindowInsetsSides.Horizontal + WindowInsetsSides.Top))
                    .padding(horizontal = 2.dp).heightIn(min = 48.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                IconButton(onClick = { leave { model.listPage = ListPage.Lists } }) {
                    Icon(Icons.Default.Menu, "Список инструментов")
                }
                Row(Modifier.weight(1f), verticalAlignment = Alignment.CenterVertically) {
                    Text("TERMINAL", Modifier.weight(1f, fill = false).padding(end = 10.dp), fontSize = 19.sp,
                        letterSpacing = .6.sp, fontWeight = FontWeight.Bold, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    SourceButton(market.demo) { chooseSource = true }
                }
                if (loading) CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
                IconButton(onClick = model::search) { Icon(Icons.Default.Search, "Найти инструмент") }
                Box {
                    IconButton(onClick = { menu = true }) { Icon(Icons.Default.MoreVert, "Действия") }
                    DropdownMenu(menu, { menu = false }) {
                        DropdownMenuItem(text = { Text("Обновить котировки") }, enabled = !loading,
                            onClick = { model.refresh(); menu = false })
                        DropdownMenuItem(text = { Text("Матрица EMA") }, enabled = market.watchlist.isNotEmpty(),
                            onClick = {
                                menu = false
                                leave { model.listPage = null; origin = Destination.OVERVIEW; model.openMatrix() }
                            })
                        DropdownMenuItem(text = { Text("Источник данных") }, onClick = { menu = false; chooseSource = true })
                        DropdownMenuItem(text = { Text("Настройки") }, onClick = { menu = false; navigate(Destination.MORE) })
                    }
                }
            }
        },
    ) { padding ->
        BoxWithConstraints(Modifier.padding(padding).fillMaxSize(), contentAlignment = Alignment.TopCenter) {
            val wide = maxWidth >= 760.dp && page != Destination.MORE
            val chartHeight = (maxHeight * .30f).coerceIn(158.dp, 360.dp)
            if (listPage != null) ListScreens(listPage, model, market.demo, ::back)
            // Keep the chart cursor, zoom and scroll positions while picking instruments.
            val underlay = if (listPage == null) Modifier else
                Modifier.clearAndSetSemantics { }.layout { _, _ -> layout(0, 0) { } }
            if (market.watchlist.isEmpty() && page != Destination.MORE) {
                if (listPage == null) EmptyListPage(model)
            } else Row(underlay.widthIn(max = if (wide) 1220.dp else 740.dp).fillMaxWidth()) {
                // Feed filters belong to the source, even when a result opens another ticker.
                key(page, market.demo) {
                    val main = Modifier.weight(1.5f)
                    val overview: @Composable () -> Unit = {
                        PageTitle("Обзор") { Caption("по ${market.through.format(dateLabel)}") }
                        InstrumentStrip(market, "d1", model::search)
                        Overview(market, market.quotes.getValue(market.selected.key),
                            { openChart(market.selected, "d1", null) },
                            { model.selectFrame("d1"); navigate(Destination.SCENARIOS) }, model::refresh)
                    }
                    val content: @Composable () -> Unit = {
                        val scroll = key(market.selected.key.takeUnless { page == Destination.EVENTS },
                            page == Destination.CHART && model.matrix) {
                            rememberScrollState()
                        }
                        val activeScroll = if (showRules) rememberScrollState() else scroll
                        Column(
                            main.verticalScroll(activeScroll).padding(bottom = 22.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            when (page) {
                                Destination.OVERVIEW -> overview()
                                Destination.CHART -> key(market.selected.key) {
                                    ChartPanel(model, market, chartHeight, model::search, ::back) {
                                        navigate(Destination.SCENARIOS)
                                    }
                                }
                                Destination.SCENARIOS -> {
                                    val frame = model.frame
                                    PageTitle("Сценарии")
                                    InstrumentStrip(market, frame, model::search)
                                    FramePicker(frame, model::selectFrame)
                                    Scenarios(market, frame, { openChart(market.selected, frame, it) }, model::refresh)
                                }
                                Destination.EVENTS -> Events(market, model, ::openChart)
                                Destination.MORE -> if (showRules) Methodology(model, ::back)
                                    else Preferences(market, model, openRules = { showRules = true }) { chooseSource = true }
                            }
                        }
                    }
                    // Save the scroll position together with the filters and history page.
                    when {
                        !wide && page == Destination.OVERVIEW -> key(market.selected.key) {
                            Watchlist(market, model, main, header = overview)
                        }
                        page == Destination.SCENARIOS -> returnState.SaveableStateProvider("plans:${market.selected.key}", content)
                        page == Destination.EVENTS -> returnState.SaveableStateProvider("events", content)
                        else -> content()
                    }
                }
                if (wide) Watchlist(market, model, Modifier.weight(1f))
            }
        }
    }
    discard?.let { action ->
        AlertDialog(
            onDismissRequest = { discard = null }, containerColor = ink.surface,
            title = { Text("Выйти без сохранения?") },
            confirmButton = { TextButton(onClick = { discard = null; action() }) { Text("Выйти") } },
            dismissButton = { TextButton(onClick = { discard = null }) { Text("Продолжить правку") } },
        )
    }
    if (chooseSource) {
        AlertDialog(
            onDismissRequest = { chooseSource = false },
            containerColor = ink.surface,
            title = { Text("Источник данных") },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    Text("Граница истории: ${market.through.format(dateLabel)} (МСК)", color = ink.accent)
                    listOf(
                        true to ("Демо" to "Синтетические ряды для каждого масштаба. Работает без сети."),
                        false to ("Московская биржа" to "MOEX ISS · Акции TQBR и фьючерсы RFUD. История по вчерашний день (МСК), без текущей недели и месяца на 1Н и 1М. Обновление вручную."),
                    ).forEach { (demo, text) ->
                        Row(Modifier.fillMaxWidth().clickable {
                            model.switchSource(demo)
                            chooseSource = false
                        }.padding(vertical = 12.dp)) {
                            RadioButton(selected = demo == market.demo, onClick = null)
                            Column(Modifier.padding(start = 14.dp)) {
                                Text(text.first, fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
                                Text(text.second, Modifier.padding(top = 4.dp), color = ink.muted)
                            }
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { chooseSource = false }) { Text("Закрыть") } },
        )
    }
}

@Composable
private fun SourceButton(demo: Boolean, click: () -> Unit) {
    val tint = if (demo) ink.warning else ink.accent
    Text(if (demo) "ДЕМО" else "MOEX",
        Modifier.semantics { contentDescription = "Источник данных" }.clip(panelShape).clickable(onClick = click)
            .border(1.dp, tint, panelShape).padding(horizontal = 9.dp, vertical = 3.dp),
        color = tint, fontWeight = FontWeight.SemiBold, fontSize = 12.sp, lineHeight = 16.sp)
}

@Composable
private fun Watchlist(
    market: Market, model: TerminalSession, modifier: Modifier, header: @Composable () -> Unit = {},
) {
    val favorites = model.favorites
    val list = remember(market.watchlist, favorites) {
        market.watchlist.sortedByDescending { it.key in favorites }
    }
    LazyColumn(modifier, contentPadding = PaddingValues(bottom = 20.dp)) {
        item {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                header()
                Row(gutters.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                    Text(model.book.active.name, Modifier.weight(1f).clickable { model.listPage = ListPage.Lists }
                        .padding(vertical = 10.dp), fontSize = 18.sp, fontWeight = FontWeight.SemiBold,
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Caption("${list.size}")
                    IconButton(onClick = model::search) {
                        Icon(Icons.Default.Add, "Добавить инструмент", Modifier.size(28.dp)
                            .background(ink.tint, panelShape).padding(3.dp), tint = ink.accent)
                    }
                }
            }
        }
        itemsIndexed(list, key = { _, item -> item.key }) { index, item ->
            val top = if (index == 0) 9.dp else 0.dp
            val bottom = if (index == list.lastIndex) 9.dp else 0.dp
            Column(gutters.clip(RoundedCornerShape(top, top, bottom, bottom)).background(ink.surface)) {
                if (index > 0) HorizontalDivider(color = ink.line, modifier = Modifier.padding(horizontal = 14.dp))
                InstrumentRow(item, market.quotes.getValue(item.key),
                    market.selected == item, item.key in favorites, { model.star(item) }, { model.select(item) })
            }
        }
    }
}

@Composable
private fun InstrumentRow(
    item: Instrument,
    quote: Quote,
    selected: Boolean,
    favorite: Boolean,
    star: () -> Unit,
    select: () -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().background(if (selected) ink.tint.copy(alpha = .55f) else Color.Transparent)
            .clickable(onClick = select).padding(end = 12.dp).heightIn(min = 58.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton(onClick = star) {
            Icon(Icons.Default.Star,
                if (favorite) "Убрать ${item.ticker} из избранного" else "В избранное: ${item.ticker}",
                Modifier.size(20.dp), tint = if (favorite) ink.warning else ink.muted.copy(alpha = .45f))
        }
        Column(Modifier.weight(1f)) {
            Text(item.ticker, fontSize = 16.sp, fontWeight = FontWeight.SemiBold,
                color = if (selected) ink.accent else ink.text)
            Text(item.name, color = ink.muted, fontSize = 13.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        val last = quote.points.lastOrNull()
        if (last == null) {
            if (quote.pending) Bone(Modifier.width(90.dp).height(32.dp))
            else Caption(quote.error ?: "Нет свечей", color = ink.down)
        } else {
            Trend(quote.points, Modifier.weight(.85f).height(32.dp).padding(end = 12.dp))
            Column(horizontalAlignment = Alignment.End, modifier = Modifier.widthIn(min = 102.dp)) {
                Text(item.quotePrice(last.bar.close), fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                if (quote.previous) Text("Прошлый снимок", color = if (quote.pending) ink.warning else ink.down, fontSize = 12.sp)
                else Change(last.changePct)
            }
        }
    }
}

@Composable
internal fun Trend(points: List<PointV2>, modifier: Modifier) {
    val values = remember(points) { points.takeLast(24).map { it.bar.close } }
    val tint = when {
        values.last() > values.first() -> ink.up
        values.last() < values.first() -> ink.down
        else -> ink.muted
    }
    Spacer(modifier.drawWithCache {
        if (values.size < 2) return@drawWithCache onDrawBehind {}
        val min = values.min()
        val range = values.max() - min
        val line = Path()
        for ((i, value) in values.withIndex()) {
            val x = i * size.width / values.lastIndex
            val y = if (range == 0L) size.height / 2 else size.height * (.92f - .84f * (value - min) / range)
            if (i == 0) line.moveTo(x, y) else line.lineTo(x, y)
        }
        val area = Path().apply {
            addPath(line)
            lineTo(size.width, size.height)
            lineTo(0f, size.height)
            close()
        }
        val gradient = Brush.verticalGradient(listOf(tint.copy(alpha = .2f), Color.Transparent))
        val stroke = Stroke(width = 1.4.dp.toPx())
        onDrawBehind {
            drawPath(area, gradient)
            drawPath(line, tint, style = stroke)
        }
    })
}
