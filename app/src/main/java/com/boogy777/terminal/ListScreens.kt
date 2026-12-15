package com.boogy777.terminal

import android.widget.Toast
import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.util.UUID

internal sealed class ListPage(val title: String, val parent: ListPage?) {
    data object Lists : ListPage("Мои списки", null)
    class Editor(val original: SavedList) : ListPage("Редактор списка", Lists) {
        var draft by mutableStateOf(original)
    }
    class Search(from: ListPage?) : ListPage("Поиск инструментов", from)

    val editor: Editor? get() = this as? Editor ?: parent as? Editor
}

@Composable
internal fun ListScreens(
    page: ListPage, model: TerminalViewModel, demo: Boolean, back: () -> Unit,
) {
    val book = model.book
    var deletion by remember { mutableStateOf<SavedList?>(null) }
    Column(Modifier.widthIn(max = 660.dp).fillMaxSize()) {
        Row(Modifier.fillMaxWidth().padding(bottom = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            IconButton(onClick = back) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Назад") }
            Text(page.title, fontSize = 23.sp, lineHeight = 28.sp, fontWeight = FontWeight.Bold)
        }
        when (page) {
            ListPage.Lists -> MyLists(
                book,
                create = { model.listPage = ListPage.Editor(SavedList(UUID.randomUUID().toString(), "", emptyList())) },
                edit = { model.listPage = ListPage.Editor(it) },
                display = {
                    model.updateLists(book.display(it))
                    model.listPage = null
                    model.navigate(Destination.OVERVIEW)
                },
                delete = { id -> deletion = book.lists.first { it.id == id } },
                search = model::search,
            )
            is ListPage.Editor -> {
                val draft = page.draft
                val existing = book.lists.any { it.id == draft.id }
                ListEditor(
                    draft, book.lists.filterNot { it.id == draft.id }.map { it.name }.toSet(), existing,
                    change = { page.draft = it }, search = model::search,
                    save = {
                        model.updateLists(book.save(draft))
                        model.listPage = ListPage.Lists
                    },
                    delete = { deletion = page.original },
                )
            }
            is ListPage.Search -> {
                val editor = page.editor
                val context = LocalContext.current
                val draft = editor?.draft
                val destinations = if (draft == null) book.lists
                    else listOf(draft) + book.lists.filterNot { it.id == draft.id }
                InstrumentSearch(
                    model.directory, demo, destinations, draft?.id ?: book.activeId,
                    add = { id, items ->
                        if (editor != null && id == editor.draft.id) {
                            editor.draft = editor.draft.copy(items = (editor.draft.items + items).distinctBy { it.key })
                        } else {
                            model.updateLists(book.add(id, items))
                            val name = book.lists.first { it.id == id }.name
                            Toast.makeText(context, "Добавлено в «$name»: ${items.size}", Toast.LENGTH_SHORT).show()
                        }
                        model.listPage = page.parent
                    },
                    open = if (editor != null) null else { item ->
                        model.select(item)
                        model.listPage = null
                    },
                )
            }
        }
    }
    deletion?.let { list ->
        AlertDialog(
            onDismissRequest = { deletion = null }, containerColor = ink.surface,
            title = { Text("Удалить «${list.name}»?") },
            text = { Text("В списке ${countLabel(list.items.size)}. Другие списки сохранятся.") },
            confirmButton = {
                TextButton(onClick = {
                    model.updateLists(book.remove(list.id))
                    model.listPage = ListPage.Lists
                    deletion = null
                }) { Text("Удалить", color = ink.down) }
            },
            dismissButton = { TextButton(onClick = { deletion = null }) { Text("Отмена") } },
        )
    }
}

@Composable
internal fun EmptyListPage(model: TerminalViewModel) {
    Column(gutters.fillMaxSize(), verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally) {
        Heading(model.book.active.name)
        Text("В этом списке пока нет инструментов", Modifier.padding(vertical = 14.dp), color = ink.muted)
        Button(onClick = model::search, shape = panelShape) {
            Icon(Icons.Default.Search, null)
            Text("Добавить инструменты", Modifier.padding(start = 8.dp))
        }
        TextButton(onClick = { model.listPage = ListPage.Lists }) { Text("Мои списки") }
    }
}
