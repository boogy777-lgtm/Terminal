package com.boogy777.terminal

import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.time.format.ResolverStyle
import java.util.UUID
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.Request
import org.json.JSONArray
import org.json.JSONObject
import uniffi.terminal_ffi.PositionRowV1

// Observed in public FUTOI securities.json?date=2026-11-27; not a coverage claim.
private val positionFamilies = """
    AF AK AL AU BM BR BT CC CE CNYRUBF CR DX ED EH EURRUBF Eu FF GAZPF GD GK GL GLDRUBF
    GZ HS HY IB IMOEXF KC LK MC ME MG MM MN MT MX MY NA NG NM NR NV OJ ON PD PT PX RB RI
    RL RM RN SBERF SE SF SN SO SP SR SS SV Si TN TT UC USDRUBF VB VI VK W4 X5 YD
""".trim().split(Regex("\\s+")).toSet()
private val expiryTicker = Regex("^(.{2})[FGHJKMNQUVXZ][0-9]$")

/** All active RFUD expiries of one observed FUTOI family, never the asset code. */
@JvmInline
internal value class PositionFamily private constructor(val code: String) {
    companion object {
        fun forContract(item: Instrument): PositionFamily? {
            if (item.kind != InstrumentKind.FUTURE) return null
            val code = expiryTicker.matchEntire(item.ticker)?.groupValues?.get(1)
                ?: item.ticker.takeIf { it.length > 2 }
            return code?.takeIf { it in positionFamilies }?.let(::PositionFamily)
        }
    }
}

internal val Instrument.positionFamily get() = PositionFamily.forContract(this)

private val futoiBase = "https://iss.moex.com/iss/analyticalproducts/futoi/securities/".toHttpUrl()

internal suspend fun MarketData.loadPositions(family: String, day: LocalDate): List<PositionRowV1> {
    require(family in positionFamilies) { "Unknown FUTOI family" }
    val url = futoiBase.newBuilder().addPathSegment("$family.json")
        .addQueryParameter("from", day.toString()).addQueryParameter("till", day.toString()).build()
    val text = client.newCall(Request.Builder().url(url).build()).readPage()
    return parsePositions(text, family, day, Instant.now().epochSecond)
}

private val positionFields = linkedMapOf(
    "sess_id" to "int32", "seqnum" to "int32", "tradedate" to "date", "tradetime" to "time",
    "ticker" to "string", "clgroup" to "string", "pos" to "int64", "pos_long" to "int64",
    "pos_short" to "int64", "pos_long_num" to "int64", "pos_short_num" to "int64",
    "systime" to "datetime", "trade_session_date" to "date",
)
private val dateFields = linkedMapOf("from" to "date", "till" to "date")
private val timestampFormat = DateTimeFormatter.ofPattern("uuuu-MM-dd HH:mm:ss")
    .withResolverStyle(ResolverStyle.STRICT)
private val earliestMoscowDate = LocalDate.of(2014, 10, 27)
private val integerToken = Regex("-?(0|[1-9][0-9]*)")
private val dateToken = Regex("[0-9]{4}-[0-9]{2}-[0-9]{2}")
private val timeToken = Regex("[0-9]{2}:[0-9]{2}:[0-9]{2}")

private fun strictDate(value: String): LocalDate {
    require(dateToken.matches(value)) { "Invalid FUTOI date" }
    return LocalDate.parse(value)
}

private fun timestamp(value: String): Long {
    require(value.length == 19 && value[10] == ' ' &&
        dateToken.matches(value.substring(0, 10)) && timeToken.matches(value.substring(11))) {
        "Invalid FUTOI timestamp"
    }
    val local = LocalDateTime.parse(value, timestampFormat)
    require(local.toLocalDate() >= earliestMoscowDate) { "Unsupported historical Moscow offset" }
    return local.toEpochSecond(ZoneOffset.ofHours(3))
}

private class IssTable(section: JSONObject, fields: Map<String, String>, limit: Int, marker: String) {
    private val indexes: Map<String, Int>
    private val width: Int
    val rows: JSONArray
    init {
        val columns = section.getJSONArray("columns")
        require(columns.length() <= 128) { "Too many ISS columns" }
        val names = (0 until columns.length()).map {
            (columns.get(it) as? String)?.takeUnless { name -> name.startsWith(marker) }
                ?: throw IllegalArgumentException("Invalid ISS column")
        }
        require(names.distinct().size == names.size) { "Duplicate ISS column" }
        indexes = names.withIndex().associate { it.value to it.index }
        require(fields.keys.all { it in indexes }) { "Missing ISS column" }
        if (section.has("metadata")) {
            val metadata = section.getJSONObject("metadata")
            fields.forEach { (name, type) ->
                require(metadata.getJSONObject(name).get("type") == type) { "Invalid ISS metadata" }
            }
        }
        width = names.size
        rows = section.getJSONArray("data")
        require(rows.length() <= limit) { "ISS row limit exceeded" }
    }
    fun row(index: Int): JSONArray = rows.getJSONArray(index).also {
        require(it.length() == width) { "Invalid ISS row width" }
    }
    fun value(row: JSONArray, name: String): Any = row.get(indexes.getValue(name))
    fun string(row: JSONArray, name: String): String =
        value(row, name) as? String ?: throw IllegalArgumentException("Invalid ISS $name")
}

internal fun parsePositions(text: String, family: String, day: LocalDate, receivedAt: Long): List<PositionRowV1> {
    require(family in positionFamilies) { "Unknown FUTOI family" }
    // A per-parse marker distinguishes number tokens from JSON strings after exactIssJson.
    // The marker is chosen after input arrives, so provider strings cannot impersonate numbers.
    StrictJson(text).validate()
    val marker = UUID.randomUUID().toString() + ":"
    val root = exactIssJson(text, marker)
    val section = root.getJSONObject("futoi")
    val columns = section.getJSONArray("columns")
    require(!(0 until columns.length()).any { columns.get(it) == "ERROR_MESSAGE" }) {
        "MOEX FUTOI returned an ERROR_MESSAGE envelope"
    }
    val table = IssTable(section, positionFields, 999, marker)
    if (root.has("futoi.dates")) {
        val dates = IssTable(root.getJSONObject("futoi.dates"), dateFields, 1, marker)
        if (dates.rows.length() == 1) {
            val row = dates.row(0)
            val from = strictDate(dates.string(row, "from"))
            val till = strictDate(dates.string(row, "till"))
            require(from <= till && day in from..till) { "FUTOI date bounds exclude request" }
        }
    }
    // seqnum is local to the provider context, not a global event id.
    data class RowKey(val session: Long, val sequence: Long, val physical: Boolean, val tradedAt: Long)
    val seen = mutableSetOf<RowKey>()
    return (0 until table.rows.length()).map { i ->
        val row = table.row(i)
        fun textField(name: String): String = table.string(row, name).also {
            require(!it.startsWith(marker)) { "Invalid ISS $name" }
        }
        fun number(name: String): Long {
            val token = table.string(row, name)
            require(token.startsWith(marker)) { "Expected ISS integer $name" }
            val value = token.removePrefix(marker)
            require(integerToken.matches(value)) { "Invalid ISS integer $name" }
            return value.toLong()
        }
        val session = number("sess_id")
        val sequence = number("seqnum")
        require(session in Int.MIN_VALUE.toLong()..Int.MAX_VALUE.toLong() &&
            sequence in Int.MIN_VALUE.toLong()..Int.MAX_VALUE.toLong()) { "Invalid FUTOI session or sequence" }
        require(textField("ticker") == family && strictDate(textField("tradedate")) == day) {
            "FUTOI family or trading day mismatch"
        }
        val physical = when (textField("clgroup")) {
            "FIZ" -> true
            "YUR" -> false
            else -> throw IllegalArgumentException("Unknown FUTOI cohort")
        }
        val tradedAt = timestamp("${textField("tradedate")} ${textField("tradetime")}")
        require(seen.add(RowKey(session, sequence, physical, tradedAt))) { "Duplicate FUTOI row" }
        val publishedAt = timestamp(textField("systime"))
        val sessionDate = if (table.value(row, "trade_session_date") == JSONObject.NULL) null else
            textField("trade_session_date").also { strictDate(it) }
        PositionRowV1(
            family, physical, session, sequence, tradedAt, publishedAt, sessionDate, receivedAt,
            number("pos"), number("pos_long"), number("pos_short"),
            number("pos_long_num"), number("pos_short_num"),
        )
    }
}

// JSONObject is permissive on Android; check JSON grammar and duplicate object keys first.
private class StrictJson(private val input: String) {
    private var at = 0
    private fun space() { while (at < input.length && input[at] in " \t\r\n") at++ }
    private fun take(c: Char): Boolean {
        space()
        if (at < input.length && input[at] == c) { at++; return true }
        return false
    }
    private fun string(): String {
        space()
        require(at < input.length && input[at] == '"') { "Invalid JSON string" }
        val start = at++
        while (at < input.length) {
            val c = input[at++]
            if (c == '"') return JSONArray("[${input.substring(start, at)}]").getString(0)
            require(c >= ' ') { "Invalid JSON string" }
            if (c == '\\') {
                require(at < input.length) { "Invalid JSON escape" }
                val escaped = input[at++]
                require(escaped in "\"\\/bfnrtu") { "Invalid JSON escape" }
                if (escaped == 'u') {
                    require(at + 4 <= input.length && input.substring(at, at + 4).all {
                        it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F'
                    }) { "Invalid JSON escape" }
                    at += 4
                }
            }
        }
        throw IllegalArgumentException("Unterminated JSON string")
    }
    private fun value(depth: Int) {
        require(depth <= 128) { "JSON nesting limit exceeded" }
        space()
        require(at < input.length) { "Missing JSON value" }
        when (input[at]) {
            '{' -> {
                at++
                val keys = mutableSetOf<String>()
                if (take('}')) return
                do {
                    require(keys.add(string())) { "Duplicate JSON key" }
                    require(take(':')) { "Missing JSON colon" }
                    value(depth + 1)
                } while (take(','))
                require(take('}')) { "Invalid JSON object" }
            }
            '[' -> {
                at++
                if (take(']')) return
                do { value(depth + 1) } while (take(','))
                require(take(']')) { "Invalid JSON array" }
            }
            '"' -> string()
            else -> {
                val start = at
                while (at < input.length && input[at] !in " \t\r\n,]}") at++
                val token = input.substring(start, at)
                require(token == "true" || token == "false" || token == "null" ||
                    JSON_NUMBER.matches(token)) { "Invalid JSON token" }
            }
        }
    }
    fun validate() {
        value(0)
        space()
        require(at == input.length) { "Trailing JSON data" }
    }
    companion object {
        private val JSON_NUMBER = Regex("-?(0|[1-9][0-9]*)(\\.[0-9]+)?([eE][+-]?[0-9]+)?")
    }
}
