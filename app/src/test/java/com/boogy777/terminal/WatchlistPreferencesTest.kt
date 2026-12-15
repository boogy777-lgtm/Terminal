package com.boogy777.terminal

import org.junit.Assert.assertEquals
import org.junit.Test

class WatchlistPreferencesTest {
    private val share = Instrument("SBER", "Сбербанк", isin = "RU0009029540")
    private val preferred = Instrument("SBERP", "Сбербанк-п", InstrumentKind.PREFERRED, "RU0009029557")
    private val future = Instrument("SBER", "«Сбер», \"фьючерс\" / RFUD\\MOEX", InstrumentKind.FUTURE)

    @Test
    fun roundTripsListOrderSelectionAndInstrumentMetadata() {
        val first = SavedList("first", "Избранные", listOf(future, share, preferred))
        val empty = SavedList("empty", "Пустой", emptyList())
        val book = ListBook(listOf(first, empty), empty.id)

        val restored = decodeLists(encodeLists(book))

        assertEquals(book, restored)
        assertEquals(empty, restored.active)
        assertEquals(first, restored.display(first.id).active)
    }

    @Test
    fun savesByStableIdWithoutSwitchingSelectionOrAllowingDuplicateNames() {
        val first = SavedList("first", "Первый", listOf(share))
        val original = ListBook(listOf(first), first.id)
        val second = SavedList("second", " Второй ", emptyList())
        val added = original.save(second)
        val updated = added.save(second.copy(
            name = " Переименован ",
            items = listOf(share.copy(name = " "), share.copy(name = " Сбербанк "), share.copy(name = "Дубль")),
        ))

        assertEquals(first, updated.active)
        assertEquals(listOf("first", "second"), updated.lists.map { it.id })
        assertEquals(SavedList("second", "Переименован", listOf(share)), updated.lists.last())
        assertEquals(updated, updated.save(SavedList("third", " первый ", emptyList())))
        assertEquals(updated, updated.save(second.copy(name = " ")))
        assertEquals(updated, updated.display("unknown"))
    }

    @Test
    fun appendsOnlyNewKeysAndKeepsOverlappingEquityAndFuture() {
        val first = SavedList("first", "Первый", listOf(share))
        val second = SavedList("second", "Второй", emptyList())
        val book = ListBook(listOf(first, second), second.id)
        val updated = book.add(
            first.id,
            listOf(share.copy(name = "Дубль"), future, future.copy(name = "Дубль"), preferred),
        )

        assertEquals(listOf(share, future, preferred), updated.lists.first().items)
        assertEquals(second, updated.active)
        assertEquals(updated, updated.add("unknown", listOf(share)))
    }

    @Test
    fun deletionSelectsTheNextListThenResetsToAnEmptyMainList() {
        val first = SavedList("first", "Первый", listOf(share))
        val second = SavedList("second", "Второй", emptyList())
        val third = SavedList("third", "Третий", listOf(future))
        val book = ListBook(listOf(first, second, third), second.id)

        assertEquals(second, book.remove(first.id).active)
        val next = book.remove(second.id)
        assertEquals(third, next.active)
        val previous = next.remove(third.id)
        assertEquals(first, previous.active)
        val reset = previous.remove(first.id)
        assertEquals(listOf(SavedList(decodeLists(null).activeId, "Основной", emptyList())), reset.lists)
        assertEquals(reset, decodeLists(encodeLists(reset)))
    }

    @Test
    fun restoresValidRecordsAndFallsBackToFirstListWhenActiveIdIsStale() {
        val stored = """
            {"activeId":"stale","lists":[
              {"id":"bad","name":"Missing items"},
              {"id":"a","name":" Избранные ","items":[
                {"ticker":123,"name":"Wrong ticker","kind":"COMMON","isin":""},
                {"ticker":"GAZP","name":"Wrong kind","kind":"OTHER","isin":""},
                {"ticker":"BAD/ROW","name":"Bad ticker","kind":"COMMON","isin":""},
                {"ticker":"SBER","name":" Сбербанк ","kind":"COMMON","isin":"RU0009029540"},
                {"ticker":"SBER","name":"Duplicate","kind":"COMMON","isin":""}
              ]},
              {"id":"a","name":"Duplicate id","items":[]},
              {"id":"b","name":"Избранные","items":[]},
              {"id":"c","name":"Пустой","items":[]}
            ]}
        """.trimIndent()
        val first = SavedList("a", "Избранные", listOf(share))

        assertEquals(ListBook(listOf(first, SavedList("c", "Пустой", emptyList())), first.id), decodeLists(stored))
    }

    @Test
    fun initializesWithStartersOnlyWhenNoUsableSavedListExists() {
        val default = decodeLists(null)
        assertEquals("Основной", default.active.name)
        assertEquals(instruments, default.active.items)
        assertEquals(listOf(default.active), default.lists)
        listOf("", "{", "[]", "{}", """{"lists":[]}""", """{"lists":[{"id":"a","name":" ","items":[]}]}""")
            .forEach { invalid -> assertEquals("Stored list book: $invalid", default, decodeLists(invalid)) }
        val empty = decodeLists("""{"activeId":"a","lists":[{"id":"a","name":"Empty","items":[]}]}""")
        assertEquals(SavedList("a", "Empty", emptyList()), empty.active)
    }
}
