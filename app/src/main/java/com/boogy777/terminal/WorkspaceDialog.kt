package com.boogy777.terminal

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle

internal val workspaceIcon = glyph("Workspace", "M3 3H21V8H3ZM3 10H11V21H3ZM13 10H21V21H13Z")

@Composable
internal fun WorkspaceDialog(model: WorkspaceModel, close: () -> Unit) {
    val view by model.view.collectAsStateWithLifecycle()
    val open = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        uri?.let(model::open)
    }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/json")) { uri ->
        uri?.let(model::export)
    }
    Dialog(onDismissRequest = close, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Surface(
            Modifier.padding(12.dp).widthIn(max = 760.dp).fillMaxWidth(),
            shape = MaterialTheme.shapes.large, color = ink.surface,
        ) {
            Column(
                Modifier.verticalScroll(rememberScrollState()).padding(14.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Heading("Рабочая область")
                Row(Modifier.horizontalScroll(rememberScrollState())) {
                    TextButton(onClick = { open.launch(arrayOf("application/json", "text/plain")) },
                        enabled = !view.busy) { Text("Открыть файл") }
                    TextButton(onClick = { save.launch("workspace.json") },
                        enabled = !view.busy && view.document != null) { Text("Сохранить") }
                    TextButton(onClick = close) { Text("Закрыть") }
                }
                view.notice?.let { Caption(it) }
                if (view.busy) LinearProgressIndicator(Modifier.fillMaxWidth())
                if (view.document == null && !view.busy) {
                    Caption("Откройте JSON из Terminal на компьютере. Вкладки и закреплённые инструменты сохранятся на устройстве.")
                }
                WorkspaceContent(view, model)
            }
        }
    }
}

@Composable
private fun WorkspaceContent(view: WorkspaceView, model: WorkspaceModel) {
    val document = view.document ?: return
    val tab = view.tab ?: return
    val widget = view.widget ?: return
    Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        document.tabs.forEachIndexed { index, item ->
            FilterChip(selected = index == document.active.toInt(), enabled = !view.busy,
                onClick = { model.selectTab(index) }, label = { Text(item.name) })
        }
    }
    key(document.active) {
        Row(Modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            tab.widgets.forEachIndexed { index, item ->
                val label = view.titles.getOrNull(index) ?: item.id
                FilterChip(selected = index == view.index, enabled = !view.busy,
                    onClick = { model.selectWidget(index) }, label = { Text(label) })
            }
        }
    }
    val binding = widget.binding
    val mode = widget.group?.let { "Группа: $it" } ?: "Закреплён"
    Heading("${binding.instrument} · ${binding.timeframe}")
    Caption("$mode · ${binding.namespace} / ${binding.instance}")
    when (val preview = view.preview) {
        WorkspacePreview.Loading -> Caption("Загрузка графика…")
        WorkspacePreview.Missing -> Caption("Нет данных для этого ряда. Привязка сохранена.")
        WorkspacePreview.Unsupported -> Caption(
            "Виджет ${widget.renderer} недоступен на Android. Привязка сохранена · UNSUPPORTED_RENDERER"
        )
        is WorkspacePreview.Chart -> key(binding, widget.group ?: widget.id) {
            var cursor by remember { mutableIntStateOf(-1) }
            val points = preview.series.points
            val bar = (points.getOrNull(cursor) ?: points.last()).bar
            Caption("Демо · ${bar.date} · ${price(bar.close.toDouble())}", color = ink.accent)
            PriceChart(points, binding.timeframe, preview.overlays, cursor, preview.series.brief,
                onInspect = { cursor = it }, modifier = Modifier.fillMaxWidth().height(270.dp))
        }
        is WorkspacePreview.Spread -> WorkspaceSpread(preview)
    }
    Caption("${document.id} · ${binding.series}")
}

@Composable
internal fun WorkspaceSpread(preview: WorkspacePreview.Spread) {
    val date = preview.series.points.lastOrNull()?.bar?.date
    val value = preview.value?.let { "${price(it)} ₽" } ?: "Прогрев"
    Caption(listOfNotNull("Демо", date, value).joinToString(" · "), color = ink.accent)
}
