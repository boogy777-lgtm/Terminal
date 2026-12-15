package com.boogy777.terminal

import java.util.Locale
import org.json.JSONObject

private val tickerPattern = Regex("[A-Z0-9](?:[A-Z0-9-]{0,14}[A-Z0-9])?")
private val futureTickerPattern = Regex("[A-Za-z0-9]{1,16}")

internal fun validTicker(ticker: String): Boolean = tickerPattern.matches(ticker)

internal fun validInstrument(item: Instrument): Boolean = when (item.kind) {
    InstrumentKind.COMMON, InstrumentKind.PREFERRED -> validTicker(item.ticker)
    InstrumentKind.FUTURE -> futureTickerPattern.matches(item.ticker)
}

internal data class CatalogEntry(val instrument: Instrument, val fullName: String, val latinName: String)

private val nameColumns = listOf("SECID", "BOARDID", "SHORTNAME", "SECNAME", "LATNAME")
internal val stockCatalogColumns = nameColumns + listOf("CURRENCYID", "STATUS", "SECTYPE", "ISIN")
internal val futuresCatalogColumns = nameColumns + listOf("ASSETCODE", "LASTTRADEDATE")

internal fun parseCatalog(json: String): List<CatalogEntry> =
    parseDirectory(json, "TQBR", stockCatalogColumns) { ticker, name, field ->
        val currency = field("CURRENCYID")
        if (field("STATUS") != "A" || (currency != "SUR" && currency != "RUB")) return@parseDirectory null
        val kind = when (field("SECTYPE")?.toString()) {
            "1" -> InstrumentKind.COMMON
            "2" -> InstrumentKind.PREFERRED
            else -> return@parseDirectory null
        }
        val isin = text(field("ISIN")) ?: return@parseDirectory null
        Instrument(ticker, name, kind, isin)
    }

internal fun parseFutures(json: String): List<CatalogEntry> =
    parseDirectory(json, "RFUD", futuresCatalogColumns) { ticker, name, _ ->
        Instrument(ticker, name, InstrumentKind.FUTURE)
    }

private fun parseDirectory(
    json: String,
    board: String,
    projection: List<String>,
    readInstrument: (ticker: String, name: String, field: (String) -> Any?) -> Instrument?,
): List<CatalogEntry> {
    val table = JSONObject(json).getJSONObject("securities")
    val fields = table.getJSONArray("columns")
    val columns = (0 until fields.length()).associateBy { fields.getString(it) }
    require(columns.size == fields.length()) { "Duplicate ISS securities column" }
    for (name in projection) require(name in columns) { "Missing ISS securities column $name" }
    val rows = table.getJSONArray("data")
    val catalog = linkedMapOf<String, CatalogEntry>()
    for (i in 0 until rows.length()) {
        val row = rows.optJSONArray(i) ?: continue
        if (row.length() != fields.length()) continue
        fun field(name: String): Any? = row.opt(columns.getValue(name))
        if (field("BOARDID") != board) continue
        val ticker = field("SECID") as? String ?: continue
        val name = text(field("SHORTNAME"))?.takeIf(String::isNotEmpty) ?: continue
        val full = text(field("SECNAME")) ?: continue
        val latin = text(field("LATNAME")) ?: continue
        val instrument = readInstrument(ticker, name, ::field)?.takeIf(::validInstrument) ?: continue
        catalog.getOrPut(instrument.key) { CatalogEntry(instrument, full, latin) }
    }
    require(catalog.isNotEmpty()) { "ISS $board catalog contains no eligible instruments" }
    return catalog.values.toList()
}

private fun text(value: Any?): String? =
    if (value == null || value === JSONObject.NULL) "" else (value as? String)?.trim()

private fun searchKey(text: String): String = text.trim().lowercase(Locale.ROOT).replace('ё', 'е')

internal fun searchCatalog(catalog: List<CatalogEntry>, watchlist: List<Instrument>, query: String): List<Instrument> {
    val entries = catalog.distinctBy { it.instrument.key }.associateBy { it.instrument.key }
    val saved = watchlist.distinctBy(Instrument::key).associateBy(Instrument::key)
    val needle = searchKey(query)
    return (entries.keys + saved.keys).mapNotNull { key ->
        val entry = entries[key]
        val member = saved[key]
        val listed = entry?.instrument
        val instrument = when {
            member == null -> checkNotNull(listed)
            listed == null -> member
            else -> listed.copy(name = member.name, isin = member.isin.ifBlank { listed.isin })
        }
        val tickerKey = searchKey(instrument.ticker)
        val rank = when {
            // A new check mark must not move the row under the user's finger.
            needle.isEmpty() || tickerKey == needle -> 0
            tickerKey.startsWith(needle) -> 1
            searchKey(instrument.isin) == needle || listed?.isin?.let(::searchKey) == needle -> 2
            tickerKey.contains(needle) ||
                sequenceOf(instrument.name, instrument.isin, listed?.name, listed?.isin, entry?.fullName, entry?.latinName)
                    .filterNotNull().any { searchKey(it).contains(needle) } -> 3
            else -> return@mapNotNull null
        }
        rank to instrument
    }.sortedWith(compareBy({ it.first }, { searchKey(it.second.ticker) }, { it.second.key })).map { it.second }
}
