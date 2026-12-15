package com.boogy777.terminal

import java.time.Instant
import java.time.LocalDate
import java.time.ZoneOffset
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.buffer
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filterNot
import kotlinx.coroutines.flow.flatMapLatest
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.withContext
import uniffi.terminal_ffi.PositionRowV1
import uniffi.terminal_ffi.PositionSeriesV1
import uniffi.terminal_ffi.LoadClassV1
import uniffi.terminal_ffi.analyzePositionsV1

internal sealed interface PositionState {
    data object Loading : PositionState
    data class Unavailable(val message: String) : PositionState
    data class Ready(val series: PositionSeriesV1, val demo: Boolean) : PositionState
}

private const val DAY_SECONDS = 86_400L
private const val PUBLIC_DELAY = 15 * DAY_SECONDS

private data class PositionRequest(
    val ticker: String,
    val family: PositionFamily,
    val demo: Boolean,
    val through: LocalDate,
    val day: LocalDate,
    val generation: Long,
)

private sealed interface PositionInput {
    data object Loading : PositionInput
    data class Unavailable(val message: String) : PositionInput
    data class Request(val value: PositionRequest) : PositionInput
}

private data class PositionResult(val input: PositionInput, val state: PositionState)

// Like the ViewModel scope, observe/retry are called on Main.
internal class PositionRepository(
    scope: CoroutineScope,
    private val market: StateFlow<Market>,
    private val load: suspend (String, LocalDate) -> List<PositionRowV1> = { family, day ->
        MarketData().loadPositions(family, day)
    },
    private val review: suspend (String, List<PositionRowV1>, Long, Long, Long) -> PositionSeriesV1 =
        { family, rows, knownAt, delay, maxAge ->
            analyzePositionsV1(family, rows, knownAt, delay, maxAge)
        },
    private val now: () -> Long = { Instant.now().epochSecond },
    private val io: CoroutineDispatcher = Dispatchers.IO,
    private val cpu: CoroutineDispatcher = Dispatchers.Default,
    private val admission: LoadAdmission? = null,
) {
    private val generation = MutableStateFlow(0L)

    fun retry() {
        generation.value += 1
    }

    // One active selection, not one sharing coroutine and retained series per visited contract.
    // Cancel I/O immediately on close. Only a finished review may bridge Activity recreation.
    @OptIn(ExperimentalCoroutinesApi::class)
    private val results: StateFlow<PositionResult?> = combine(market, generation, ::input).distinctUntilChanged()
        .filterNot(::retained)
        .flatMapLatest { input ->
            when (input) {
                PositionInput.Loading -> flowOf(PositionResult(input, PositionState.Loading))
                is PositionInput.Unavailable -> flowOf(PositionResult(input, PositionState.Unavailable(input.message)))
                is PositionInput.Request -> flow {
                    emit(PositionResult(input, PositionState.Loading))
                    emit(PositionResult(input, fetch(input.value)))
                }
            }
        }.buffer(0).stateIn(scope, SharingStarted.WhileSubscribed(replayExpirationMillis = 2_000), null)

    private fun retained(input: PositionInput): Boolean {
        val last = results.value ?: return false
        return last.input == input && last.state is PositionState.Ready
    }

    fun observe(item: Instrument, demo: Boolean): Flow<PositionState> = results.map { result ->
        val current = market.value
        if (result != null && current.selected.key == item.key && current.demo == demo &&
            result.input == input(current, generation.value)
        ) result.state else PositionState.Loading
    }.distinctUntilChanged()

    private suspend fun fetch(request: PositionRequest): PositionState {
        return try {
            val loads = admission
            if (loads == null) fetchAdmitted(request)
            else loads.run(LoadClassV1.POSITIONS, request.ticker) { fetchAdmitted(request) }
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            currentCoroutineContext().ensureActive()
            PositionState.Unavailable("Не удалось загрузить позиции")
        }
    }

    private suspend fun fetchAdmitted(request: PositionRequest): PositionState {
        val family = request.family.code
        val rows = if (request.demo) demoPositions(family, request.day, now())
            else withContext(io) { load(family, request.day) }
        if (rows.isEmpty()) return PositionState.Unavailable("Нет данных о позициях за выбранный день")
        val series = withContext(cpu) {
            review(
                family, rows, now(), if (request.demo) 0 else PUBLIC_DELAY,
                (if (request.demo) 5 else 20) * DAY_SECONDS,
            )
        }
        return if (series.family != family || series.points.isEmpty()) {
            PositionState.Unavailable("Нет согласованных данных о позициях")
        } else PositionState.Ready(series, request.demo)
    }

    private fun input(current: Market, revision: Long): PositionInput {
        val item = current.selected
        val family = item.positionFamily
            ?: return PositionInput.Unavailable("Позиции для этого инструмента недоступны")
        if (current.demo) {
            return PositionInput.Request(PositionRequest(item.key, family, true, current.through, current.through, revision))
        }
        val daily = current.study("d1") ?: return PositionInput.Loading
        if (daily.pending) return PositionInput.Loading
        if (daily.error != null) return PositionInput.Unavailable("Дневные цены недоступны")
        // The reviewed daily series is strictly chronological. Compare ISO dates before parsing.
        if (daily.points.lastOrNull()?.bar?.date.orEmpty() > current.through.toString()) {
            return PositionInput.Unavailable("Дневные цены не соответствуют отсечке")
        }
        val cutoff = current.through.minusDays(PUBLIC_DELAY / DAY_SECONDS).toString()
        val date = daily.points.lastOrNull { it.bar.date <= cutoff }?.bar?.date
            ?: return PositionInput.Unavailable("Нет дневной цены до отложенной отсечки")
        val day = runCatching { LocalDate.parse(date) }.getOrNull()
            ?: return PositionInput.Unavailable("Некорректная дата дневной цены")
        return PositionInput.Request(PositionRequest(item.key, family, false, current.through, day, revision))
    }
}

// Synthetic paired rows have their own date and do not use or describe the user's price history.
private fun demoPositions(family: String, day: LocalDate, knownAt: Long): List<PositionRowV1> {
    val start = day.atTime(10, 0).toEpochSecond(ZoneOffset.ofHours(3))
    val changes = listOf(0L, 80L, 230L, 170L, 350L, 410L, 330L, 250L, 460L, 510L, 480L, 600L)
    return buildList {
        for ((i, amount) in changes.withIndex()) {
            val time = start + i * 300L
            if (time > knownAt) break
            val sequence = i + 1L
            add(PositionRowV1(family, true, start, sequence, time, time, day.toString(), time,
                2_000 + amount, 12_000 + amount, -10_000, 2_400 + sequence, 1_900))
            add(PositionRowV1(family, false, start, sequence, time, time, day.toString(), time,
                -2_000 - amount, 8_000, -10_000 - amount, 220, 260 + sequence))
        }
    }
}
