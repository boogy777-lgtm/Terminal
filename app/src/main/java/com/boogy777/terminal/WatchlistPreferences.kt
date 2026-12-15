package com.boogy777.terminal

import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import org.json.JSONTokener

internal data class SavedList(val id: String, val name: String, val items: List<Instrument>)

internal data class ListBook(val lists: List<SavedList>, val activeId: String) {
    val active: SavedList
        get() = lists.firstOrNull { it.id == activeId } ?: lists.firstOrNull() ?: mainList(emptyList())

    fun save(list: SavedList): ListBook {
        val name = list.name.trim()
        if (list.id.isBlank() || name.isEmpty() ||
            lists.any { it.id != list.id && it.name.equals(name, ignoreCase = true) }
        ) return this

        val cleaned = list.copy(name = name, items = list.items.cleanedItems())
        val updated = if (lists.any { it.id == list.id }) {
            lists.map { if (it.id == list.id) cleaned else it }
        } else {
            lists + cleaned
        }
        return ListBook(updated, if (lists.isEmpty()) cleaned.id else active.id)
    }

    fun remove(id: String): ListBook {
        val index = lists.indexOfFirst { it.id == id }
        if (index < 0) return this
        val remaining = lists.filterNot { it.id == id }
        if (remaining.isEmpty()) return mainBook(emptyList())
        val selected = if (active.id == id) remaining[minOf(index, remaining.lastIndex)].id else active.id
        return ListBook(remaining, selected)
    }

    fun display(id: String): ListBook =
        if (lists.any { it.id == id }) copy(activeId = id) else this

    fun add(id: String, items: List<Instrument>): ListBook {
        val list = lists.firstOrNull { it.id == id } ?: return this
        return save(list.copy(items = list.items + items))
    }
}

internal fun encodeLists(book: ListBook): String {
    val normalized = restoreLists(book.lists.asSequence(), book.activeId)
    val lists = JSONArray()
    for (list in normalized.lists) {
        val items = JSONArray()
        for (item in list.items) {
            items.put(JSONObject()
                .put("ticker", item.ticker)
                .put("name", item.name)
                .put("kind", item.kind.name)
                .put("isin", item.isin))
        }
        lists.put(JSONObject().put("id", list.id).put("name", list.name).put("items", items))
    }
    return JSONObject().put("activeId", normalized.activeId).put("lists", lists).toString()
}

internal fun decodeLists(value: String?): ListBook {
    if (value == null) return mainBook(instruments)
    val root = try {
        val json = JSONTokener(value)
        val parsed = json.nextValue() as? JSONObject ?: return mainBook(instruments)
        if (json.nextClean() != '\u0000') return mainBook(instruments)
        parsed
    } catch (_: JSONException) {
        return mainBook(instruments)
    }
    val lists = root.optJSONArray("lists") ?: return mainBook(instruments)
    return restoreLists(lists.objects().mapNotNull { it.savedList() }, root.opt("activeId") as? String)
}

private fun restoreLists(lists: Sequence<SavedList>, activeId: String?): ListBook {
    val book = lists.fold(ListBook(emptyList(), "")) { book, list ->
        if (book.lists.any { it.id == list.id }) book else book.save(list)
    }
    return when {
        book.lists.isEmpty() -> mainBook(instruments)
        activeId != null -> book.display(activeId)
        else -> book
    }
}

private fun mainList(items: List<Instrument>) = SavedList("main", "Основной", items)

private fun mainBook(items: List<Instrument>): ListBook {
    val list = mainList(items)
    return ListBook(listOf(list), list.id)
}

private fun List<Instrument>.cleanedItems(): List<Instrument> =
    asSequence().map { it.copy(name = it.name.trim()) }
        .filter { it.name.isNotEmpty() && validInstrument(it) }
        .distinctBy { it.key }
        .toList()

private fun JSONArray.objects(): Sequence<JSONObject> =
    (0 until length()).asSequence().mapNotNull { optJSONObject(it) }

private fun JSONObject.savedList(): SavedList? {
    val id = opt("id") as? String ?: return null
    val name = opt("name") as? String ?: return null
    val items = optJSONArray("items") ?: return null
    return SavedList(id, name, items.objects().mapNotNull { it.instrument() }.toList())
}

private fun JSONObject.instrument(): Instrument? {
    val ticker = opt("ticker") as? String ?: return null
    val name = opt("name") as? String ?: return null
    val kindName = opt("kind") as? String ?: return null
    val kind = InstrumentKind.entries.firstOrNull { it.name == kindName } ?: return null
    val isin = opt("isin") as? String ?: return null
    return Instrument(ticker, name, kind, isin)
}
