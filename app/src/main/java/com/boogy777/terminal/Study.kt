package com.boogy777.terminal

import uniffi.terminal_ffi.BarV2
import uniffi.terminal_ffi.BriefV1
import uniffi.terminal_ffi.PointV2
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.util.Locale

internal val periods = listOf(9, 21, 50, 100, 200)
internal val frames = linkedMapOf(
    "mo1" to "1М", "w1" to "1Н", "d1" to "1Д", "h12" to "12ч", "h4" to "4ч",
    "h1" to "1ч", "m30" to "30м", "m15" to "15м", "m5" to "5м",
)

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
}

internal val dateLabel = DateTimeFormatter.ofPattern("d MMM yyyy", Locale.forLanguageTag("ru-RU"))

internal fun BarV2.timestamp(frame: String): String {
    val day = LocalDate.parse(date).format(dateLabel)
    return when (frame) {
        "mo1", "w1" -> "с $day"
        "d1" -> day
        else -> "$day · %02d:%02d МСК".format(Locale.ROOT, minute / 60, minute % 60)
    }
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
