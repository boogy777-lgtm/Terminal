package com.boogy777.terminal

import java.time.LocalDate
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class InstrumentCatalogTest {
    @Test
    fun tickerAllowsOnlyUppercaseAlphanumericWithInteriorHyphensUpToSixteenCharacters() {
        for (ticker in listOf("A", "A1", "VEON-RX", "A12345678901234Z")) {
            assertTrue(ticker, validTicker(ticker))
        }
        for (ticker in listOf("", "a", "A-", "-A", "А", "A/B", "A_B", " A", "A\n", "A123456789012345Z")) {
            assertFalse(ticker, validTicker(ticker))
        }
        val future = Instrument("SiZ6", "Доллар США", InstrumentKind.FUTURE)
        assertTrue(validInstrument(future))
        assertFalse(validInstrument(future.copy(kind = InstrumentKind.PREFERRED)))
        assertFalse(validInstrument(future.copy(ticker = "SI-Z6")))
        assertFalse(validInstrument(future.copy(ticker = "S123456789012345Z")))
    }

    @Test
    fun parsesReorderedColumnsAndKeepsOnlyFirstEligibleRowPerTicker() {
        val catalog = parseCatalog(table(
            row("VEON-RX", "Wrong board", board = "TQTF"),
            row("VEON-RX", " Веон ", full = "Веон ПАО", latin = "Veon"),
            row("SBERP", "Сбер преф", currency = "RUB", type = 2, full = null, latin = null, isin = "RU0009029557"),
            row("VEON-RX", "Duplicate"),
            row("PAUSE", "Inactive", status = "S"),
            row("USD", "Wrong currency", currency = "USD"),
            row("FUND", "Wrong type", type = "3"),
            row("bad", "Wrong ticker"),
            row("EMPTY", "  "),
            row("MALFORMED", latin = 1),
            JSONArray().put("truncated"),
            "not a row",
        ))
        assertEquals(
            listOf(
                CatalogEntry(Instrument("VEON-RX", "Веон"), "Веон ПАО", "Veon"),
                CatalogEntry(Instrument("SBERP", "Сбер преф", InstrumentKind.PREFERRED, "RU0009029557"), "", ""),
            ),
            catalog,
        )
    }

    @Test
    fun rejectsInvalidOrEmptyResponses() {
        assertThrows(JSONException::class.java) { parseCatalog("not JSON") }
        assertThrows(IllegalArgumentException::class.java) { parseCatalog(table(columns = columns.drop(1))) }
        assertThrows(IllegalArgumentException::class.java) { parseCatalog(table()) }
        assertThrows(IllegalArgumentException::class.java) { parseCatalog(table(row("FUND", type = 3))) }
    }

    @Test
    fun parsesRfudWithoutStockFieldsAndKeepsCaseSensitiveContractKey() {
        val fields = listOf("LASTTRADEDATE", "LATNAME", "SECID", "SHORTNAME", "BOARDID", "ASSETCODE", "SECNAME")
        fun contract(code: String, name: String = "Доллар", board: String = "RFUD") =
            JSONArray(listOf("2026-12-17", "US dollar", code, name, board, "Si", "Доллар США"))
        val catalog = parseFutures(table(
            contract("SiZ6", board = "TQBR"), contract("SiZ6"), contract("SiZ6", "Duplicate"),
            contract("Si-Z6"), contract("SiH7", " "), columns = fields,
        ))
        val future = Instrument("SiZ6", "Доллар", InstrumentKind.FUTURE)
        assertEquals("RFUD:SiZ6", future.key)
        assertEquals(listOf(CatalogEntry(future, "Доллар США", "US dollar")), catalog)
        for (query in listOf("  SIZ6 ", "si", "доллар сша", "US DOLLAR")) {
            assertEquals(listOf(future), searchCatalog(catalog, emptyList(), query))
        }
        assertThrows(IllegalArgumentException::class.java) { parseFutures(table(columns = fields)) }
    }

    @Test
    fun ranksExactTickerThenPrefixThenNameOrTickerContains() {
        val exact = Instrument("SBER", "Сбербанк")
        val prefix = Instrument("SBERP", "Привилегированная акция")
        val contains = Instrument("1SBER", "Другой тикер")
        val name = Instrument("ALIAS", "Sber competitor")
        val catalog = listOf(name, contains, prefix, exact).map { CatalogEntry(it, "", "") }
        assertEquals(listOf(exact, prefix, contains, name), searchCatalog(catalog, emptyList(), "  sbEr  "))
        assertEquals(emptyList<Instrument>(), searchCatalog(catalog, emptyList(), "no match"))
    }

    @Test
    fun searchesCatalogAliasesAndSavedOnlyNamesWithoutReplacingMemberNames() {
        val member = Instrument("ZETA", "Моё имя")
        val enriched = member.copy(kind = InstrumentKind.PREFERRED, isin = "RU0009029557")
        val future = Instrument("ZETA", "Фьючерс Зета", InstrumentKind.FUTURE)
        val savedOnly = Instrument("LOCAL", "Частный список")
        val newA = Instrument("AAA", "Новый A")
        val newB = Instrument("BBB", "Новый Б")
        val catalog = listOf(
            CatalogEntry(newB, "", ""),
            CatalogEntry(enriched.copy(name = "Зелёный берег"), "ПАО Ёлка", "Green Shore"),
            CatalogEntry(newA, "", ""),
            CatalogEntry(member, "", ""),
            CatalogEntry(future, "", ""),
        )
        val watchlist = listOf(member, savedOnly, member.copy(name = "Duplicate"))
        for (query in listOf("  ЗЕЛЕНЫЙ  ", "ПАО елка", "green SHORE", "МОЕ ИМЯ", "ru0009029557", "9029557")) {
            assertEquals(query, listOf(enriched), searchCatalog(catalog, watchlist, query))
        }
        assertEquals(setOf(enriched, future), searchCatalog(catalog, watchlist, "zeta").toSet())
        assertEquals(listOf(savedOnly), searchCatalog(catalog, watchlist, "ЧАСТНЫЙ"))
        val blank = searchCatalog(catalog, watchlist, " ")
        assertEquals(listOf(newA, newB, savedOnly, future, enriched), blank)
        assertEquals(blank, searchCatalog(catalog, watchlist + future + newB, " "))
    }

    @Test
    fun demoUsesStableTickerSeedsForNewAndRenamedInstruments() = runBlocking {
        val date = LocalDate.parse("2025-12-07")
        val data = MarketData()
        val newInstrument = Instrument("VEON-RX", "Веон")
        val bars = data.load(newInstrument, demo = true, source = "d1", through = date)
        assertEquals(bars, data.load(newInstrument.copy(name = "Renamed"), true, "d1", date))
        assertEquals(360, bars.size)
        assertTrue(bars.all { it.low > 0 && it.low <= minOf(it.open, it.close) &&
            it.high >= maxOf(it.open, it.close) && it.volume > 0 })

        assertEquals("B0".hashCode(), "AO".hashCode())
        assertNotEquals(data.load(Instrument("B0", "Same"), true, "d1", date),
            data.load(Instrument("AO", "Same"), true, "d1", date))

        assertEquals(listOf("SBER", "GAZP", "LKOH", "YDEX", "GMKN", "ROSN", "TATN", "NVTK", "VTBR"),
            instruments.map(Instrument::key))
        for (starter in instruments) {
            assertEquals(demoBars(starter, CandleSource.D1, date),
                demoBars(starter.copy(name = "Renamed"), CandleSource.D1, date))
        }
        val stock = instruments.first()
        val future = stock.copy(kind = InstrumentKind.FUTURE)
        val futureBars = data.load(future, true, "d1", date)
        assertNotEquals(data.load(stock, true, "d1", date), futureBars)
        assertEquals(futureBars, data.load(future.copy(name = "Renamed"), true, "d1", date))
    }

    private val columns = listOf("LATNAME", "SECTYPE", "STATUS", "SECNAME", "CURRENCYID", "SHORTNAME", "BOARDID", "SECID", "ISIN")

    private fun row(
        ticker: String,
        short: String = ticker,
        full: String? = "Full name",
        latin: Any? = "Latin name",
        type: Any = "1",
        currency: String = "SUR",
        board: String = "TQBR",
        status: String = "A",
        isin: String? = null,
    ) = JSONArray(listOf(latin, type, status, full, currency, short, board, ticker, isin))

    private fun table(vararg rows: Any, columns: List<String> = this.columns): String =
        JSONObject().put("securities", JSONObject()
            .put("columns", JSONArray(columns))
            .put("data", JSONArray(rows.toList()))).toString()
}
