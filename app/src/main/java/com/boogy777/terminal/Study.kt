package com.boogy777.terminal

import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.BriefV1
import uniffi.terminal_ffi.ObservationV1
import uniffi.terminal_ffi.PointV2
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.util.Locale

internal val periods = listOf(9, 21, 50, 100, 200)
internal val frames = linkedMapOf(
    "mo1" to "1М", "w1" to "1Н", "d1" to "1Д", "h12" to "12ч", "h4" to "4ч",
    "h1" to "1ч", "m30" to "30м", "m15" to "15м", "m5" to "5м",
)

internal fun comparisonFrame(frame: String) = if (frame == "d1") "h1" else "d1"

internal data class RestoredDay(val cursor: String, val savedAt: Long)

internal data class Quote(
    val points: List<PointV2> = emptyList(),
    val pending: Boolean = true,
    val error: String? = null,
    val brief: BriefV1? = null,
    val restored: RestoredDay? = null,
    val savedAt: Long? = null,
    val storageError: String? = null,
) {
    val savedCursor: String? get() = if (savedAt != null) points.lastOrNull()?.bar?.date else null
    val previous get() = points.isNotEmpty() && (pending || error != null)
    val usableBrief: BriefV1?
        get() = if (pending || error != null || points.isEmpty()) null else brief

    // Chart windows may omit older points. Resolve events against the original batch.
    fun observationsAt(point: PointV2): List<ObservationV1> =
        usableBrief?.events?.filter { points.getOrNull(it.index) == point }.orEmpty()
}

internal val dateLabel = DateTimeFormatter.ofPattern("d MMM yyyy", Locale.forLanguageTag("ru-RU"))

// A position in a reviewed series. An observation index is local to one batch;
// date alone cannot identify a candle in an intraday series.
internal data class CandleTime(val date: String, val minute: Int) : Comparable<CandleTime> {
    override fun compareTo(other: CandleTime): Int {
        val day = date.compareTo(other.date)
        return if (day != 0) day else minute.compareTo(other.minute)
    }
}

internal val BarV2.time get() = CandleTime(date, minute)
internal fun BarV2.timestamp(frame: String) = time.timestamp(frame)

internal fun CandleTime.clockLabel(frame: String): String? = when (frame) {
    "mo1", "w1", "d1" -> null
    else -> "%02d:%02d МСК".format(Locale.ROOT, minute / 60, minute % 60)
}

internal fun CandleTime.timestamp(frame: String): String {
    val day = LocalDate.parse(date).format(dateLabel)
    val clock = clockLabel(frame)
    return if (clock != null) "$day · $clock"
    else if (frame == "mo1" || frame == "w1") "с $day"
    else day
}

internal data class CandleLink(
    val demo: Boolean, val item: Instrument, val frame: String, val time: CandleTime,
) {
    fun matches(market: Market, timeframe: String) =
        demo == market.demo && item.key == market.selected.key && frame == timeframe
}

internal data class Market(
    val demo: Boolean,
    val selected: Instrument,
    val quotes: Map<String, Quote>,
    val through: LocalDate,
    val studies: Map<String, Quote> = emptyMap(),
    val watchlist: List<Instrument> = instruments.filter { it.key in quotes },
) {
    val loading get() = quotes.values.any { it.pending } || studies.values.any { it.pending }
    fun study(frame: String) = if (frame == "d1") quotes[selected.key] else studies[frame]
}
