package com.boogy777.terminal

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

internal val Instrument.typeLabel: String
    get() = when (kind) {
        InstrumentKind.COMMON -> "Обыкновенная акция"
        InstrumentKind.PREFERRED -> "Привилегированная акция"
        InstrumentKind.FUTURE -> "Фьючерс"
    }

internal fun countLabel(n: Int): String = when {
    n % 100 in 11..14 -> "$n инструментов"
    n % 10 == 1 -> "$n инструмент"
    n % 10 in 2..4 -> "$n инструмента"
    else -> "$n инструментов"
}

@Composable
internal fun InstrumentSearch(
    directory: InstrumentDirectory, demo: Boolean, destinations: List<SavedList>, initialId: String,
    add: (String, List<Instrument>) -> Unit, open: ((Instrument) -> Unit)?,
) {
    LaunchedEffect(demo) { directory.refresh(demo) }
    val focus = LocalFocusManager.current
    var query by rememberSaveable { mutableStateOf("") }
    var filter by rememberSaveable { mutableIntStateOf(0) }
    var targetId by rememberSaveable { mutableStateOf(initialId) }
    val target = destinations.first { it.id == targetId }
    val members = remember(target.items) { target.items.mapTo(hashSetOf()) { it.key } }
    var picked by rememberSaveable { mutableStateOf(emptyList<String>()) }
    val entries = directory.entries
    val available = remember(entries, destinations) {
        (destinations.flatMap { it.items } + entries.map { it.instrument }).associateBy { it.key }
    }
    val chosen = remember(picked, members, available) {
        picked.filterNot { it in members }.mapNotNull { available[it] }
    }
    val matches = remember(entries, target.items, filter, query) {
        searchCatalog(entries, target.items, query).filter {
            when (filter) {
                1 -> it.kind != InstrumentKind.FUTURE
                2 -> it.kind == InstrumentKind.FUTURE
                else -> true
            }
        }
    }
    BoxWithConstraints(Modifier.fillMaxSize().padding(horizontal = 14.dp)) {
        val compact = maxHeight < 350.dp
        val narrow = maxWidth < 480.dp
        val showStatus = maxHeight >= 300.dp
        Column {
            OutlinedTextField(
                query, { query = it }, Modifier.fillMaxWidth(), singleLine = true,
                shape = panelShape, placeholder = { Text("Тикер, название или ISIN", fontSize = 15.sp) },
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                keyboardActions = KeyboardActions(onSearch = { focus.clearFocus() }),
                leadingIcon = { Icon(Icons.Default.Search, null) },
                trailingIcon = {
                    if (query.isNotEmpty()) IconButton(onClick = { query = "" }) {
                        Icon(Icons.Default.Clear, "Очистить поиск")
                    }
                },
            )
            LineTabs(listOf("Все", "Акции", "Фьючерсы"), filter, Modifier.padding(top = 5.dp)) { filter = it }
            if (showStatus) Row(Modifier.fillMaxWidth().padding(vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically) {
                Text("Найдено: ${matches.size}", fontSize = 14.sp, fontWeight = FontWeight.Medium)
                Spacer(Modifier.weight(1f))
                Caption(directory.status)
            }
            key(query, filter) {
                LazyVerticalGrid(GridCells.Adaptive(295.dp), Modifier.weight(1f),
                    horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp),
                    contentPadding = PaddingValues(vertical = if (compact) 6.dp else 2.dp)) {
                    if (matches.isEmpty()) item(span = { GridItemSpan(maxLineSpan) }) {
                        Column(Modifier.fillMaxWidth().padding(vertical = 14.dp),
                            horizontalAlignment = Alignment.CenterHorizontally) {
                            if (entries.isEmpty()) CircularProgressIndicator()
                            else {
                                Heading("Совпадений нет")
                                Caption("Проверьте запрос или смените фильтр")
                            }
                        }
                    }
                    items(matches, key = { it.key }) { item ->
                        val included = item.key in members
                        val checked = item.key in picked
                        val canOpen = included && target.id == initialId && open != null && picked.isEmpty()
                        val action = when {
                            canOpen -> Modifier.clickable(onClickLabel = "Открыть ${item.ticker}") {
                                open?.invoke(item)
                            }
                            included -> Modifier
                            else -> Modifier.toggleable(checked, role = Role.Checkbox) { on ->
                                focus.clearFocus()
                                picked = if (on) picked + item.key else picked - item.key
                            }
                        }
                        Surface(
                            Modifier.fillMaxWidth(), shape = panelShape,
                            color = if (checked && !included) ink.tint else ink.surface,
                            border = BorderStroke(1.dp, if (checked && !included) ink.accent else ink.line),
                        ) {
                            Row(action.padding(start = 13.dp, end = 10.dp, top = 10.dp, bottom = 10.dp),
                                verticalAlignment = Alignment.CenterVertically) {
                                Column(Modifier.weight(1f)) {
                                    Row(verticalAlignment = Alignment.CenterVertically) {
                                        Text(item.ticker, color = ink.text, fontSize = 17.sp, fontWeight = FontWeight.Bold)
                                        Text(item.name, Modifier.padding(start = 10.dp), fontSize = 15.sp,
                                            color = ink.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    }
                                    Caption("${item.typeLabel} · MOEX")
                                }
                                if (included) {
                                    Icon(Icons.Default.Check, "${item.ticker} в списке", tint = ink.up)
                                } else Checkbox(checked, onCheckedChange = null, modifier = Modifier.padding(4.dp))
                            }
                        }
                    }
                }
            }
            val confirm: @Composable (Modifier) -> Unit = { modifier ->
                Button(onClick = { add(target.id, chosen) }, enabled = chosen.isNotEmpty(),
                    modifier = modifier.heightIn(min = 48.dp), shape = panelShape,
                    contentPadding = PaddingValues(horizontal = 8.dp)) {
                    if (!compact) Icon(Icons.Default.Add, null)
                    val label = if (compact && narrow) "Добавить" else "Добавить в список"
                    Text("$label (${chosen.size})", Modifier.padding(horizontal = 4.dp),
                        fontSize = if (compact) 14.sp else 16.sp, fontWeight = FontWeight.SemiBold)
                }
            }
            HorizontalDivider(Modifier.padding(top = 6.dp), color = ink.line)
            var expand by remember { mutableStateOf(false) }
            Row(Modifier.fillMaxWidth().padding(vertical = 6.dp), horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically) {
                if (!compact || !narrow) Caption("В список")
                Box(Modifier.weight(1f)) {
                    OutlinedButton(onClick = { expand = true }, modifier = Modifier.fillMaxWidth()
                        .semantics { contentDescription = "Выбрать список" }, shape = panelShape,
                        contentPadding = PaddingValues(horizontal = 12.dp)) {
                        Text(target.name.ifBlank { "Новый список" }, Modifier.weight(1f), color = ink.text,
                            maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Icon(Icons.Default.ArrowDropDown, null)
                    }
                    DropdownMenu(expand, { expand = false }) {
                        destinations.forEach { list ->
                            DropdownMenuItem(text = { Text(list.name.ifBlank { "Новый список" }) },
                                onClick = { targetId = list.id; expand = false })
                        }
                    }
                }
                if (compact) confirm(Modifier.weight(1f))
            }
            if (!compact) confirm(Modifier.fillMaxWidth().padding(bottom = 10.dp))
        }
    }
}
