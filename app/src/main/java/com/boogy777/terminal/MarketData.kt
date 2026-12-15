package com.boogy777.terminal

import java.io.IOException
import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.ResolverStyle
import java.util.Locale
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.roundToLong
import kotlin.math.sin
import kotlin.random.Random
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import okhttp3.Call
import okhttp3.Callback
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import org.json.JSONArray
import org.json.JSONObject
import uniffi.terminal_ffi.BarV2

enum class InstrumentKind { COMMON, PREFERRED, FUTURE }

data class Instrument(
    val ticker: String,
    val name: String,
    val kind: InstrumentKind = InstrumentKind.COMMON,
    val isin: String = "",
) {
    val key: String get() = if (kind == InstrumentKind.FUTURE) "RFUD:$ticker" else ticker
}

private val demoRubles = linkedMapOf(
    Instrument("SBER", "Сбербанк") to 300,
    Instrument("GAZP", "Газпром") to 135,
    Instrument("LKOH", "ЛУКОЙЛ") to 6_200,
    Instrument("YDEX", "Яндекс") to 4_000,
    Instrument("GMKN", "Норникель") to 140,
    Instrument("ROSN", "Роснефть") to 480,
    Instrument("TATN", "Татнефть") to 620,
    Instrument("NVTK", "НОВАТЭК") to 1_150,
    Instrument("VTBR", "ВТБ") to 85,
)
val instruments: List<Instrument> = demoRubles.keys.toList()

private const val PRICE_SCALE = 4
private const val MINUTES_PER_DAY = 1_440
private const val MAX_NATIVE_ROWS = 16_384
private const val MAX_PAGE_BYTES = 1_048_576L
private val tqbrBase = "https://iss.moex.com/iss/engines/stock/markets/shares/boards/TQBR/".toHttpUrl()
private val rfudBase = "https://iss.moex.com/iss/engines/futures/markets/forts/boards/RFUD/".toHttpUrl()
private val catalogUrl = tqbrBase.directoryUrl(stockCatalogColumns)
private val futuresUrl = rfudBase.directoryUrl(futuresCatalogColumns)

private fun HttpUrl.directoryUrl(columns: List<String>) = newBuilder()
    .addPathSegment("securities.json")
    .addQueryParameter("iss.meta", "off")
    .addQueryParameter("iss.only", "securities")
    .addQueryParameter("securities.columns", columns.joinToString(","))
    .build()

internal val client by lazy {
    OkHttpClient.Builder()
        .connectTimeout(6, TimeUnit.SECONDS)
        .callTimeout(10, TimeUnit.SECONDS)
        .followRedirects(false)
        .build()
}

internal enum class CandleSource(
    val key: String,
    val interval: Int,
    val maxPages: Int = 8,
    val timeoutMs: Long = 25_000L,
) {
    D1("d1", 24),
    W1("w1", 7),
    MO1("mo1", 31),
    H1("h1", 60, maxPages = 12, timeoutMs = 35_000L),
    M1("m1", 1, maxPages = 40, timeoutMs = 60_000L);

    val minuteStep: Int?
        get() = when (this) {
            D1, W1, MO1 -> null
            H1, M1 -> interval
        }

    fun window(yesterday: LocalDate): ClosedRange<LocalDate> {
        val today = yesterday.plusDays(1)
        return when (this) {
            D1 -> yesterday.minusDays(499)..yesterday
            W1 -> {
                val monday = today.minusDays((today.dayOfWeek.value - 1).toLong())
                monday.minusWeeks(520)..monday.minusDays(1)
            }
            MO1 -> {
                val monthStart = today.withDayOfMonth(1)
                monthStart.minusYears(25)..monthStart.minusDays(1)
            }
            H1 -> yesterday.minusDays(184)..yesterday
            M1 -> yesterday.minusDays(9)..yesterday
        }
    }

    companion object {
        fun fromKey(key: String) = requireNotNull(entries.find { it.key == key }) {
            "Unknown native candle source: $key"
        }
    }
}

class MarketData {
    internal suspend fun loadCatalog(): List<CatalogEntry> =
        parseCatalog(client.newCall(Request.Builder().url(catalogUrl).build()).readPage())

    internal suspend fun loadFutures(): List<CatalogEntry> =
        parseFutures(client.newCall(Request.Builder().url(futuresUrl).build()).readPage())

    suspend fun load(instrument: Instrument, demo: Boolean, source: String, through: LocalDate): List<BarV2> {
        val native = CandleSource.fromKey(source)
        if (demo) return demoBars(instrument, native, through)
        require(validInstrument(instrument))
        val window = native.window(through)
        val base = when (instrument.kind) {
            InstrumentKind.COMMON, InstrumentKind.PREFERRED -> tqbrBase
            InstrumentKind.FUTURE -> rfudBase
        }
        val url = base.newBuilder()
            .addPathSegment("securities")
            .addPathSegment(instrument.ticker)
            .addPathSegment("candles.json")
            .addQueryParameter("from", window.start.toString())
            .addQueryParameter("till", window.endInclusive.toString())
            .addQueryParameter("interval", native.interval.toString())
            .addQueryParameter("iss.meta", "off")
            .build()
        return withTimeoutOrNull(native.timeoutMs) {
            loadMoexBars(native, window) { start ->
                val page = url.newBuilder().addQueryParameter("start", start.toString()).build()
                client.newCall(Request.Builder().url(page).build()).readPage()
            }
        } ?: throw IOException("ISS history request timed out")
    }
}

internal suspend fun Call.readPage(): String = readResponse { response ->
    if (!response.isSuccessful) throw IOException("ISS request failed: HTTP ${response.code}")
    val source = response.body?.source() ?: throw IOException("Missing ISS response body")
    if (source.request(MAX_PAGE_BYTES + 1)) throw IOException("ISS page exceeds size limit")
    source.readUtf8()
}

internal suspend fun <T> Call.readResponse(read: (Response) -> T): T = suspendCancellableCoroutine { continuation ->
    continuation.invokeOnCancellation { cancel() }
    enqueue(object : Callback {
        override fun onFailure(call: Call, e: IOException) = continuation.resumeWithException(e)

        override fun onResponse(call: Call, response: Response) {
            val result = try {
                response.use(read)
            } catch (e: Exception) {
                continuation.resumeWithException(e)
                return
            }
            continuation.resume(result)
        }
    })
}

private val moscow = ZoneId.of("Europe/Moscow")
private val issTimestamp = DateTimeFormatter.ofPattern("uuuu-MM-dd HH:mm:ss", Locale.ROOT)
    .withResolverStyle(ResolverStyle.STRICT)
// Quote JSON numbers before Android's JSONObject can round decimal literals through Double.
private val issJsonToken = Regex("""(?:"(?:[^"\\]++|\\.)*+")|(-?(?:0|[1-9][0-9]*+)(?:\.[0-9]++)?(?:[eE][+-]?[0-9]++)?)""")

internal fun exactIssJson(text: String, numberPrefix: String = "") = JSONObject(issJsonToken.replace(text) { token ->
    token.groups[1]?.value?.let { "\"$numberPrefix$it\"" } ?: token.value
})

internal fun lastCompletedMoscowDay(now: Instant = Instant.now()): LocalDate =
    now.atZone(moscow).toLocalDate().minusDays(1)

private fun JSONArray.scaledLong(index: Int, scale: Int) =
    get(index).toString().toBigDecimal().scaleByPowerOfTen(scale).longValueExact()

internal suspend fun loadMoexBars(
    source: CandleSource,
    window: ClosedRange<LocalDate>,
    fetchPage: suspend (start: Int) -> String,
): List<BarV2> {
    val context = currentCoroutineContext()
    val bars = sortedMapOf<Long, BarV2>()
    val minuteStep = source.minuteStep
    var start = 0
    // Exhaustion is an empty page, not a short page or a page of overlapping rows.
    repeat(source.maxPages) {
        context.ensureActive()
        val text = fetchPage(start)
        context.ensureActive()
        val table = exactIssJson(text).getJSONObject("candles")
        val fields = table.getJSONArray("columns")
        val columns = (0 until fields.length()).associateBy { fields.getString(it) }
        fun index(name: String) = requireNotNull(columns[name]) { "Missing ISS column $name" }
        val begin = index("begin")
        val open = index("open")
        val high = index("high")
        val low = index("low")
        val close = index("close")
        val volume = index("volume")
        val rows = table.getJSONArray("data")
        context.ensureActive()
        if (rows.length() == 0) return bars.values.toList()
        for (i in 0 until rows.length()) {
            context.ensureActive()
            val row = rows.getJSONArray(i)
            val time = LocalDateTime.parse(row.getString(begin), issTimestamp)
            val date = time.toLocalDate()
            if (date !in window) continue
            val minute = if (minuteStep != null) {
                val value = time.hour * 60 + time.minute
                require(time.second == 0 && value % minuteStep == 0) { "Unaligned ISS candle: $time" }
                value
            } else 0
            val bar = BarV2(
                date.toString(), minute, row.scaledLong(open, PRICE_SCALE), row.scaledLong(high, PRICE_SCALE),
                row.scaledLong(low, PRICE_SCALE), row.scaledLong(close, PRICE_SCALE), row.scaledLong(volume, 0),
            )
            require(bar.low > 0 && bar.low <= minOf(bar.open, bar.close) &&
                bar.high >= maxOf(bar.open, bar.close) && bar.volume >= 0) { "Invalid ISS candle" }
            val key = date.toEpochDay() * MINUTES_PER_DAY + minute
            val existing = bars[key]
            require(existing == null || existing == bar) { "Conflicting ISS candles for $date minute=$minute" }
            if (existing == null) {
                if (bars.size == MAX_NATIVE_ROWS) throw IOException("ISS history exceeds $MAX_NATIVE_ROWS candles")
                bars[key] = bar
            }
        }
        start += rows.length()
    }
    throw IOException("ISS history did not finish paging")
}

private fun weekday(date: LocalDate): LocalDate =
    date.minusDays((date.dayOfWeek.value - 5).coerceAtLeast(0).toLong())

private fun fixtureTradingDays(till: LocalDate, count: Int): List<LocalDate> =
    generateSequence(weekday(till)) { weekday(it.minusDays(1)) }.take(count).toList().asReversed()

// Synthetic fixtures only, not exchange records or reconstructions of missing live candles.
internal suspend fun demoBars(instrument: Instrument, source: CandleSource, yesterday: LocalDate): List<BarV2> {
    val context = currentCoroutineContext()
    require(validInstrument(instrument))
    val key = instrument.key
    val fixtureRubles = demoRubles.entries.firstOrNull { it.key.key == key }?.value
    val fixture = if (fixtureRubles != null) {
        DemoCandles(fixtureRubles, key.hashCode() * 1_000_003L)
    } else {
        // FNV-1a uses the board-qualified key, so stocks and futures do not share a seed.
        val seed = key.fold(0xcbf29ce484222325UL.toLong()) { hash, char ->
            (hash xor char.code.toLong()) * 0x100000001b3L
        }
        DemoCandles(50 + (seed.toULong() % 5_951UL).toInt(), seed)
    }
    return when (source) {
        CandleSource.D1 -> fixtureTradingDays(yesterday, 360).map { date ->
            context.ensureActive()
            fixture.daily(date)
        }
        CandleSource.W1, CandleSource.MO1 -> {
            val window = source.window(yesterday)
            val weekly = source == CandleSource.W1
            fun next(start: LocalDate) = if (weekly) start.plusWeeks(1) else start.plusMonths(1)
            generateSequence(window.start, ::next).takeWhile { it in window }.map { start ->
                context.ensureActive()
                fixture.period(start, next(start), if (weekly) 5 else 21)
            }.toList()
        }
        CandleSource.H1, CandleSource.M1 -> {
            val step = checkNotNull(source.minuteStep)
            // Enough independent sessions for h12 warm-up, and enough m30 buckets under the native row cap.
            val days = if (source == CandleSource.H1) 240 else 18
            fixtureTradingDays(yesterday, days).flatMap { date ->
                context.ensureActive()
                fixture.intraday(date, step)
            }
        }
    }
}

private const val DEMO_OPEN = 10 * 60
private const val DEMO_END = 24 * 60 // Clock boundary, not a bar timestamp.

private class DemoCandles(private val rubles: Int, private val seed: Long) {
    private val base = rubles * 10_000L
    private fun random(date: LocalDate) = Random(seed xor (date.toEpochDay() * 2_654_435_761L))
    private fun kopecks(scaled: Double): Long = (scaled / 100).roundToLong() * 100

    private fun closeAt(date: LocalDate): Long {
        val phase = date.toEpochDay() + seed % 365
        return kopecks(base * (1 + 0.10 * sin(phase / 42.0) + 0.045 * sin(phase / 13.0) +
            random(date).nextDouble(-0.02, 0.02)))
    }
    fun daily(date: LocalDate): BarV2 {
        // Same per-day values and RNG draw order as the 1.1 daily fixture.
        val previous = weekday(date.minusDays(1))
        val rng = random(date).apply { nextDouble() } // Close and the other fields use distinct draws.
        val open = kopecks(closeAt(previous) * rng.nextDouble(0.994, 1.006))
        val close = closeAt(date)
        val high = kopecks(maxOf(open, close) * rng.nextDouble(1.001, 1.012))
        val low = kopecks(minOf(open, close) * rng.nextDouble(0.988, 0.999))
        val volume = rng.nextLong(150_000_000L, 7_000_000_000L) / rubles
        return BarV2(date.toString(), 0, open, high, low, close, volume)
    }

    fun period(start: LocalDate, next: LocalDate, typicalSessions: Int): BarV2 {
        val open = closeAt(weekday(start.minusDays(1)))
        val close = closeAt(weekday(next.minusDays(1)))
        val rng = random(start)
        val high = kopecks(maxOf(open, close) * rng.nextDouble(1.015, 1.07))
        val low = kopecks(minOf(open, close) * rng.nextDouble(0.93, 0.985))
        val volume = rng.nextLong(150_000_000L, 7_000_000_000L) / rubles * typicalSessions
        return BarV2(start.toString(), 0, open, high, low, close, volume)
    }

    fun intraday(date: LocalDate, step: Int): List<BarV2> {
        val day = daily(date)
        val phase = random(date).nextDouble(0.0, 2 * PI)
        val sessionMinutes = DEMO_END - DEMO_OPEN
        fun priceAt(minute: Int): Long {
            val elapsed = (minute - DEMO_OPEN).toDouble() / sessionMinutes
            val wave = sin(PI * elapsed) * (0.0022 * sin(phase + elapsed * 8 * PI) +
                0.0008 * sin(phase + elapsed * 34 * PI))
            return kopecks(day.open + (day.close - day.open) * elapsed + day.open * wave)
                .coerceIn(day.low, day.high)
        }
        var open = day.open
        return (DEMO_OPEN until DEMO_END step step).map { minute ->
            val rng = Random(seed xor ((date.toEpochDay() * MINUTES_PER_DAY + minute) * 2_654_435_761L))
            val close = priceAt(minute + step)
            val wick = if (step == 1) 0.0004 else 0.0015
            val high = kopecks(maxOf(open, close) * (1 + rng.nextDouble() * wick)).coerceAtMost(day.high)
            val low = kopecks(minOf(open, close) * (1 - rng.nextDouble() * wick)).coerceAtLeast(day.low)
            val elapsed = (minute + step / 2.0 - DEMO_OPEN) / sessionMinutes
            val flow = 0.6 + 0.8 * abs(2 * elapsed - 1) + rng.nextDouble(0.0, 0.15)
            val volume = (day.volume * step * flow / sessionMinutes).roundToLong().coerceAtLeast(1)
            BarV2(day.date, minute, open, high, low, close, volume).also { open = close }
        }
    }
}
