package com.boogy777.terminal

import android.app.Application
import android.net.Uri
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.terminal_ffi.ReviewedSeriesV1
import uniffi.terminal_ffi.WorkspaceV1

internal sealed interface WorkspacePreview {
    data object Loading : WorkspacePreview
    data object Unsupported : WorkspacePreview
    data object Missing : WorkspacePreview
    data class Chart(val series: ReviewedSeriesV1, val overlays: Set<Int>) : WorkspacePreview
    data class Spread(val series: ReviewedSeriesV1, val value: Double?) : WorkspacePreview
}

internal data class WorkspaceView(
    val document: WorkspaceV1? = null,
    val index: Int = 0,
    val busy: Boolean = false,
    val notice: String? = null,
    val preview: WorkspacePreview = WorkspacePreview.Loading,
    val titles: List<String> = emptyList(),
) {
    val tab get() = document?.let { it.tabs[it.active.toInt()] }
    val widget get() = tab?.widgets?.get(index)
}

internal class WorkspaceModel(
    private val app: Application,
    private val scope: CoroutineScope,
    storage: Lazy<WorkspaceStore> = lazy { WorkspaceStore(app.filesDir.resolve("workspace.v1.json")) },
) {
    private val store by storage
    private val edits = MutableStateFlow(WorkspaceView())
    val view = edits.asStateFlow()
    private var render: Job? = null

    init { change { store.restore() } }

    fun open(uri: Uri) = change {
        require(uri.scheme == "content")
        store.importDocument(checkNotNull(app.contentResolver.openInputStream(uri)))
    }

    fun export(uri: Uri) = change("Файл сохранён") { document ->
        require(uri.scheme == "content")
        val current = checkNotNull(document)
        store.export(current, checkNotNull(app.contentResolver.openOutputStream(uri, "wt")))
        current
    }

    fun selectTab(index: Int) = change { document ->
        store.save(checkNotNull(document).copy(active = index.toUInt()))
    }

    fun selectWidget(index: Int) {
        val current = edits.value
        if (current.busy || current.tab?.widgets?.getOrNull(index) == null) return
        present(current.copy(index = index, notice = null))
    }

    private fun change(notice: String? = null, operation: (WorkspaceV1?) -> WorkspaceV1?) {
        val current = edits.value
        if (current.busy) return
        edits.value = current.copy(busy = true, notice = null)
        scope.launch {
            val document = try {
                withContext(Dispatchers.IO) { operation(current.document) }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                edits.value = edits.value.copy(busy = false, notice = "Не удалось открыть или сохранить рабочую область. Проверьте файл и права доступа.")
                return@launch
            }
            if (document === current.document) edits.value = edits.value.copy(busy = false, notice = notice)
            else present(WorkspaceView(document, notice = notice))
        }
    }

    private fun present(next: WorkspaceView) {
        val widget = next.widget
        val previous = edits.value
        edits.value = next.copy(preview = WorkspacePreview.Loading)
        render?.cancel()
        if (widget == null) return
        val reusable = if (previous.widget?.binding == widget.binding) {
            when (val previousPreview = previous.preview) {
                is WorkspacePreview.Chart -> previousPreview.series
                is WorkspacePreview.Spread -> previousPreview.series
                else -> null
            }
        } else null
        render = scope.launch {
            val result = try {
                if (next.titles.isEmpty()) {
                    val titles = withContext(Dispatchers.Default) { workspaceTitles(checkNotNull(next.tab).widgets) }
                    edits.value = edits.value.copy(titles = titles)
                }
                withContext(Dispatchers.Default) { preview(widget, reusable) }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                WorkspacePreview.Missing
            }
            edits.value = edits.value.copy(preview = result)
        }
    }
}
