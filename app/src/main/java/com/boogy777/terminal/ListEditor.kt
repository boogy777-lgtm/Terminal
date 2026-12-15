package com.boogy777.terminal

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.zIndex
import kotlin.math.abs

@Composable
private fun ListAction(icon: ImageVector, label: String, click: () -> Unit) {
    OutlinedButton(click, Modifier.fillMaxWidth().heightIn(min = 50.dp), shape = panelShape,
        border = BorderStroke(1.dp, ink.accent)) {
        Icon(icon, null, Modifier.size(22.dp))
        Spacer(Modifier.width(9.dp))
        Text(label, fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
    }
}

@Composable
internal fun MyLists(
    book: ListBook, create: () -> Unit, edit: (SavedList) -> Unit, display: (String) -> Unit,
    delete: (String) -> Unit, search: () -> Unit,
) {
    Column(Modifier.fillMaxSize().padding(horizontal = 14.dp).padding(bottom = 10.dp)) {
        ListAction(Icons.Default.Add, "Создать список", create)
        Caption("Мои списки", Modifier.padding(top = 18.dp, bottom = 8.dp))
        LazyColumn(Modifier.weight(1f).fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            items(book.lists, key = { it.id }) { list ->
                val active = book.activeId == list.id
                val show = { display(list.id) }
                Surface(show, Modifier.fillMaxWidth().semantics { selected = active },
                    shape = panelShape, color = ink.surface,
                    border = BorderStroke(if (active) 1.5.dp else 1.dp, if (active) ink.accent else ink.line)) {
                    Row(Modifier.padding(start = 13.dp, end = 3.dp, top = 12.dp, bottom = 12.dp),
                        verticalAlignment = Alignment.CenterVertically) {
                        Icon(Icons.AutoMirrored.Filled.List, null, Modifier.size(26.dp),
                            tint = if (active) ink.accent else ink.muted)
                        Column(Modifier.weight(1f).padding(start = 12.dp)) {
                            ListTitle(list.name)
                            Row(Modifier.padding(top = 5.dp).heightIn(min = 22.dp),
                                verticalAlignment = Alignment.CenterVertically) {
                                Caption(if (list.items.isEmpty()) "Пустой список" else countLabel(list.items.size),
                                    Modifier.weight(1f, fill = false))
                                if (active) {
                                    Spacer(Modifier.width(9.dp))
                                    Row(Modifier.background(ink.tint, CircleShape).padding(8.dp, 3.dp),
                                        verticalAlignment = Alignment.CenterVertically) {
                                        Icon(Icons.Default.Check, null, Modifier.size(15.dp), tint = ink.accent)
                                        Text("В Обзоре", Modifier.padding(start = 4.dp), color = ink.accent,
                                            fontSize = 12.sp, lineHeight = 16.sp, fontWeight = FontWeight.SemiBold)
                                    }
                                }
                            }
                        }
                        Box {
                            var expanded by remember { mutableStateOf(false) }
                            IconButton({ expanded = true }) {
                                Icon(Destination.MORE.icon, "Действия: ${list.name}", tint = ink.muted)
                            }
                            DropdownMenu(expanded, { expanded = false }) {
                                DropdownMenuItem({ Text("Редактировать") }, { expanded = false; edit(list) })
                                DropdownMenuItem({ Text("Показать в Обзоре") }, { expanded = false; show() },
                                    enabled = !active)
                                DropdownMenuItem({ Text("Удалить список", color = ink.down) },
                                    { expanded = false; delete(list.id) })
                            }
                        }
                    }
                }
            }
            item { Caption("Выбранный список отображается в Обзоре", Modifier.padding(vertical = 4.dp)) }
        }
        Spacer(Modifier.height(10.dp))
        ListAction(Icons.Default.Search, "Поиск инструментов", search)
    }
}

@Composable
private fun ListTitle(text: String) {
    Text(text, fontSize = 18.sp, lineHeight = 23.sp, fontWeight = FontWeight.Bold,
        color = ink.text, maxLines = 1, overflow = TextOverflow.Ellipsis)
}

@Composable
internal fun ListEditor(
    draft: SavedList, namesTaken: Set<String>, existing: Boolean, change: (SavedList) -> Unit,
    search: () -> Unit, save: () -> Unit, delete: () -> Unit,
) {
    val name = draft.name.trim()
    // The caller excludes the edited ID, even after returning from instrument search.
    val duplicate = namesTaken.any { it.trim().equals(name, ignoreCase = true) }
    val state = rememberLazyListState()
    val drag = remember(draft.id, state) { InstrumentDrag(state) }
    val current by rememberUpdatedState(draft.items)
    val move by rememberUpdatedState { from: Int, to: Int ->
        val reordered = draft.items.toMutableList()
        reordered.add(to, reordered.removeAt(from))
        change(draft.copy(items = reordered))
    }
    LaunchedEffect(drag, drag.key) {
        var last = 0L
        while (drag.key != null) {
            val now = withFrameNanos { it }
            val velocity = drag.advance(current, move)
            if (last != 0L && velocity != 0f) {
                state.scrollBy(velocity * ((now - last) / 1e9f).coerceAtMost(.05f))
            }
            last = now
        }
    }

    Column(Modifier.fillMaxSize().padding(horizontal = 14.dp)) {
        LazyColumn(Modifier.weight(1f).fillMaxWidth(), state = state,
            verticalArrangement = Arrangement.spacedBy(10.dp)) {
            item {
                Column {
                    Caption("Название", Modifier.padding(bottom = 6.dp))
                    val focus = remember { FocusRequester() }
                    val keyboard = LocalSoftwareKeyboardController.current
                    OutlinedTextField(draft.name, { change(draft.copy(name = it)) },
                        Modifier.fillMaxWidth().focusRequester(focus).semantics { contentDescription = "Название" },
                        singleLine = true, shape = panelShape, isError = duplicate,
                        colors = OutlinedTextFieldDefaults.colors(unfocusedBorderColor = ink.line,
                            unfocusedContainerColor = ink.surface, focusedContainerColor = ink.surface),
                        trailingIcon = {
                            IconButton({ focus.requestFocus(); keyboard?.show() }) {
                                Icon(Icons.Default.Edit, "Изменить название", Modifier.size(20.dp))
                            }
                        })
                    if (duplicate) Caption("Список с таким названием уже есть", color = ink.down)
                    Row(Modifier.padding(top = 18.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text("Инструменты", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = ink.text)
                        Text("${draft.items.size}", Modifier.padding(start = 9.dp)
                            .background(ink.tint, CircleShape).padding(9.dp, 2.dp),
                            color = ink.accent, fontSize = 13.sp, lineHeight = 18.sp, fontWeight = FontWeight.Bold)
                    }
                }
            }
            itemsIndexed(draft.items, key = { _, item -> item.key }) { index, item ->
                val moving = drag.key == item.key
                val card = if (moving) Modifier.zIndex(1f).graphicsLayer {
                    translationY = drag.translation
                } else Modifier
                Surface(card.fillMaxWidth().semantics(mergeDescendants = true) {
                    customActions = buildList {
                        if (index > 0) add(CustomAccessibilityAction("Переместить вверх") {
                            move(index, index - 1); true
                        })
                        if (index < draft.items.lastIndex) add(CustomAccessibilityAction("Переместить вниз") {
                            move(index, index + 1); true
                        })
                    }
                }, shape = panelShape, color = ink.surface,
                    border = BorderStroke(1.dp, if (moving) ink.accent else ink.line),
                    shadowElevation = if (moving) 4.dp else 0.dp) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        val dots = if (moving) ink.accent else ink.muted
                        Canvas(Modifier.size(48.dp, 76.dp).pointerInput(drag, item.key) {
                            drag.handle(this, item.key) { drag.advance(current, move) }
                        }) {
                            for (x in listOf(-4, 4)) for (y in -1..1) {
                                drawCircle(dots, 1.8.dp.toPx(), center + Offset(x.dp.toPx(), (8 * y).dp.toPx()))
                            }
                        }
                        VerticalDivider(Modifier.height(52.dp), color = ink.line)
                        Column(Modifier.weight(1f).padding(horizontal = 12.dp, vertical = 10.dp)) {
                            ListTitle(item.ticker)
                            Text(item.name, color = ink.text, fontSize = 14.sp, lineHeight = 19.sp,
                                maxLines = 1, overflow = TextOverflow.Ellipsis)
                            Text("${item.typeLabel} · MOEX", color = ink.muted, fontSize = 12.sp, lineHeight = 17.sp)
                        }
                        VerticalDivider(Modifier.height(52.dp), color = ink.line)
                        Column(Modifier.width(72.dp).heightIn(min = 76.dp)
                            .clickable(role = Role.Button) {
                                change(draft.copy(items = draft.items.filterNot { it.key == item.key }))
                            }.semantics { contentDescription = "Убрать ${item.ticker} из списка" },
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.Center) {
                            Icon(Icons.Default.Close, null, Modifier.size(21.dp), tint = ink.muted)
                            Text("Убрать", color = ink.muted, fontSize = 12.sp, lineHeight = 18.sp)
                        }
                    }
                }
            }
            item { ListAction(Icons.Default.Search, "+ Добавить инструменты", search) }
            item { Caption("Порядок можно менять перетаскиванием", Modifier.padding(bottom = 4.dp)) }
        }
        Spacer(Modifier.height(10.dp))
        Button(save, Modifier.fillMaxWidth().heightIn(min = 50.dp), shape = panelShape,
            enabled = name.isNotEmpty() && !duplicate) {
            Text("Сохранить", fontSize = 16.sp, fontWeight = FontWeight.SemiBold)
        }
        if (existing) TextButton(delete, Modifier.fillMaxWidth()) {
            Text("Удалить список", color = ink.down, fontSize = 15.sp)
        } else Spacer(Modifier.height(10.dp))
    }
}

// Keep the grabbed card in viewport coordinates as the underlying lazy slots move.
private class InstrumentDrag(private val state: LazyListState) {
    var key by mutableStateOf<String?>(null)
        private set
    private var top by mutableFloatStateOf(0f)
    private val row get() = state.layoutInfo.visibleItemsInfo.firstOrNull { it.key == key }
    val translation get() = row?.let { top - it.offset } ?: 0f

    suspend fun handle(scope: PointerInputScope, id: String, drop: () -> Unit) = with(scope) {
        detectDragGestures(
            onDragStart = {
                key = id
                top = row?.offset?.toFloat() ?: 0f
            },
            onDragCancel = { key = null },
            // A quick drag may end before the next animation frame.
            onDragEnd = { drop(); key = null },
        ) { event, delta ->
            event.consume()
            top += delta.y
        }
    }

    // Apply the nearest eligible slot and return edge-scroll velocity in pixels per second.
    fun advance(items: List<Instrument>, move: (Int, Int) -> Unit): Float {
        val source = row ?: return 0f
        val info = state.layoutInfo
        // Slot zero holds the name and heading; exclude both trailing actions.
        val from = source.index - 1
        if (items.getOrNull(from)?.key != key) return 0f
        val center = top + source.size / 2f
        val target = info.visibleItemsInfo.filter { it.index in 1..items.size }
            .minByOrNull { abs(it.offset + it.size / 2f - center) } ?: return 0f
        if (target.index != source.index) {
            // Otherwise LazyColumn keeps the first visible key anchored and jumps on a swap.
            if (state.firstVisibleItemIndex == minOf(source.index, target.index)) {
                state.requestScrollToItem(state.firstVisibleItemIndex, state.firstVisibleItemScrollOffset)
            }
            move(from, target.index - 1)
            return 0f
        }
        val edge = source.size * .8f
        val pressure = when {
            from > 0 && center < info.viewportStartOffset + edge -> center - info.viewportStartOffset - edge
            from < items.lastIndex && center > info.viewportEndOffset - edge -> center - info.viewportEndOffset + edge
            else -> 0f
        }
        return pressure.coerceIn(-edge, edge) * 9f
    }
}
