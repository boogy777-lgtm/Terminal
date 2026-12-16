package com.boogy777.terminal

import android.app.Application
import android.content.SharedPreferences
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.core.view.WindowCompat
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.coroutines.yield

class TerminalApplication : Application() {
    internal val days by lazy { DailyStore(this) }
}

class MainActivity : ComponentActivity() {
    private val model: TerminalViewModel by viewModels()
    internal val startup = StartupDraws()

    override fun onStart() {
        super.onStart()
        model.session.value?.resumeHistory()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge(SystemBarStyle.dark(0), SystemBarStyle.dark(0))
        setContent {
            val viewer by model.session.collectAsStateWithLifecycle()
            TerminalTheme(viewer?.appearance ?: Appearance.DARK) { dark ->
                val controller = remember { WindowCompat.getInsetsController(window, window.decorView) }
                SideEffect {
                    controller.isAppearanceLightStatusBars = !dark
                    controller.isAppearanceLightNavigationBars = !dark
                }
                CompositionLocalProvider(LocalStartupDraws provides startup) {
                    val active = viewer
                    if (active == null) {
                        StartupPane(model)
                    } else {
                        val market by active.market.collectAsStateWithLifecycle()
                        TerminalScreen(market, active)
                    }
                }
            }
        }
    }
}

internal class TerminalViewModel(application: Application) : AndroidViewModel(application) {
    private val current = MutableStateFlow<TerminalSession?>(null)
    val session = current.asStateFlow()
    private val shell = CompletableDeferred<Unit>()
    private var opening: Job? = null
    var failed by mutableStateOf(false)
        private set
    var destination by mutableStateOf<Destination?>(null)
        private set

    init { open() }

    fun shellDrawn() { shell.complete(Unit) }
    fun navigate(page: Destination) {
        current.value?.let { it.navigate(page); return }
        destination = page
    }

    fun open() {
        if (opening?.isActive == true || current.value != null) return
        failed = false
        opening = viewModelScope.launch {
            val app = getApplication<TerminalApplication>()
            val loaded = try {
                withTimeoutOrNull(10_000) {
                    withContext(Dispatchers.IO) {
                        val prefs = app.getSharedPreferences("viewer", Application.MODE_PRIVATE)
                        prefs to decodeLists(prefs.getString("watchlists", null))
                    }
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                null
            }
            if (loaded == null) {
                failed = true
                return@launch
            }
            // Read preferences in parallel with composition. Only the displayed shell
            // can start recovery; recreation keeps the same owner and in-flight work.
            shell.await()
            yield() // Leave the draw callback before mutating Compose state.
            current.value = TerminalSession(app, viewModelScope, loaded.first, loaded.second, destination)
        }
    }
}

internal class TerminalSession(
    application: TerminalApplication,
    private val viewModelScope: CoroutineScope,
    private val prefs: SharedPreferences,
    initialBook: ListBook,
    destination: Destination?,
) {
    var book by mutableStateOf(initialBook)
        private set
    var listPage by mutableStateOf<ListPage?>(null)
    val directory = InstrumentDirectory(application.resources)
    private val repository = run {
        val saved = book.active.items
        val ticker = prefs.getString("ticker", null)
        val selected = saved.find { it.key == ticker } ?: saved.firstOrNull() ?: instruments.first()
        val recovery = DailyRecovery(application.days)
        marketRepository(viewModelScope, prefs.getBoolean("demo", true), selected, saved, recovery)
    }
    val market = repository.market
    private val positioning by lazy { PositionRepository(viewModelScope, market, admission = NativeLoads) }
    fun positions(item: Instrument, demo: Boolean) = positioning.observe(item, demo)
    fun retryPositions() = positioning.retry()

    val workspace by lazy { WorkspaceModel(application, viewModelScope) }
    private var connection: Job? = null
    var owner by mutableStateOf<StateFlow<OwnerView>?>(null)
        private set

    fun connectOwner(port: Int, token: String): Boolean {
        val source = try {
            repository.observeOwner(port, token)
        } catch (_: IllegalArgumentException) {
            return false
        }
        disconnectOwner()
        val parent = viewModelScope.coroutineContext
        val lifetime = Job(parent[Job])
        connection = lifetime
        owner = source.stateIn(
            CoroutineScope(parent + lifetime),
            SharingStarted.WhileSubscribed(replayExpirationMillis = 0),
            OwnerView(OwnerStatus.CONNECTING),
        )
        return true
    }

    fun disconnectOwner() {
        connection?.cancel()
        connection = null
        owner = null
    }

    var appearance by mutableStateOf(
        Appearance.entries.find { it.name == prefs.getString("theme", null) } ?: Appearance.DARK
    )
        private set
    var page by mutableStateOf(
        destination ?: Destination.entries.find { it.name == prefs.getString("page", null) } ?: Destination.OVERVIEW
    )
        private set
    var focus by mutableStateOf<CandleLink?>(null)
        private set
    var frame by mutableStateOf(prefs.getString("frame", null)?.takeIf(frames::containsKey) ?: "d1")
        private set
    var matrix by mutableStateOf(prefs.getBoolean("matrix", false))
        private set
    var chartLayers by mutableStateOf(
        ChartLayer.entries.filter { prefs.getBoolean(it.preference, true) }.toSet()
    )
        private set
    var indicatorChain by mutableStateOf(emptyList<ChartModel.Step>())
        private set
    var indicatorReady by mutableStateOf(false)
        private set
    private var indicatorRevision = 0
    var enabled by mutableStateOf(
        prefs.getStringSet("overlays", null)?.mapNotNull { it.toIntOrNull() }?.intersect(periods.toSet())
            ?: buildSet {
                if (prefs.getBoolean("ema20", true)) add(21)
                if (prefs.getBoolean("ema50", true)) add(50)
            }
    )
        private set
    var favorites by mutableStateOf(
        prefs.getStringSet("stars", emptySet()).orEmpty().intersect(book.instrumentKeys())
    )
        private set
    var months by mutableIntStateOf(prefs.getInt("months", 0))
        private set

    init {
        if (destination != null) prefs.edit().putString("page", destination.name).apply()
        val savedStudy = try {
            prefs.getString("indicatorStudy", null)
        } catch (_: ClassCastException) {
            null
        }
        viewModelScope.launch {
            indicatorChain = savedStudy?.let { ChartModel.decodeStudy(it) }.orEmpty()
            indicatorReady = true
        }
        requestVisible()
    }

    fun updateIndicatorChain(chain: List<ChartModel.Step>) {
        if (!indicatorReady) return
        val revision = ++indicatorRevision
        if (chain.isEmpty()) {
            indicatorChain = emptyList()
            prefs.edit().remove("indicatorStudy").apply()
            return
        }
        viewModelScope.launch {
            val document = ChartModel.encodeStudy(chain) ?: return@launch
            if (revision == indicatorRevision) {
                indicatorChain = chain
                prefs.edit().putString("indicatorStudy", document).apply()
            }
        }
    }

    private fun requestVisible() {
        if (market.value.watchlist.isEmpty()) return
        when (page) {
            Destination.OVERVIEW -> requestAnalysis("d1")
            Destination.SCENARIOS -> requestAnalysis(frame)
            Destination.CHART -> if (matrix) repository.requestAll() else requestAnalysis(frame)
            Destination.EVENTS -> repository.request(frame)
            Destination.MORE -> Unit
        }
    }

    private fun requestAnalysis(timeframe: String) {
        repository.request(timeframe)
        repository.request(comparisonFrame(timeframe))
    }

    fun theme(value: Appearance) {
        appearance = value
        prefs.edit().putString("theme", value.name).apply()
    }

    fun navigate(target: Destination) {
        if (target != Destination.CHART) clearFocus()
        page = target
        prefs.edit().putString("page", target.name).apply()
        requestVisible()
    }

    fun clearFocus() { focus = null }

    fun refresh() {
        clearFocus()
        repository.reload()
    }

    fun resumeHistory() {
        if (market.value.through != lastCompletedMoscowDay()) refresh()
    }

    fun switchSource(demo: Boolean) {
        if (demo == market.value.demo) return
        clearFocus()
        prefs.edit().putBoolean("demo", demo).apply()
        repository.reload(demo)
    }

    fun select(item: Instrument) {
        if (market.value.selected.key == item.key || item.key !in market.value.quotes) return
        clearFocus()
        repository.select(item)
        requestVisible()
        prefs.edit().putString("ticker", item.key).apply()
    }

    fun search() {
        if (listPage !is ListPage.Search) listPage = ListPage.Search(listPage)
    }

    private fun ListBook.instrumentKeys() = lists.flatMap { it.items }.mapTo(mutableSetOf()) { it.key }

    fun updateLists(next: ListBook) {
        if (next == book) return
        val before = market.value
        if (before.watchlist != next.active.items) {
            repository.replaceWatchlist(next.active.items)
            if (before.selected.key != market.value.selected.key ||
                before.watchlist.isEmpty() != next.active.items.isEmpty()) {
                clearFocus()
                requestVisible()
            }
        }
        book = next
        favorites = favorites.intersect(next.instrumentKeys())
        prefs.edit()
            .putString("watchlists", encodeLists(next))
            .putString("ticker", market.value.selected.key.takeIf { next.active.items.isNotEmpty() })
            .putStringSet("stars", favorites)
            .apply()
    }

    fun star(item: Instrument) {
        val id = item.key
        if (id !in market.value.quotes) return
        favorites = if (id in favorites) favorites - id else favorites + id
        prefs.edit().putStringSet("stars", favorites).apply()
    }

    fun interval(value: Int) {
        clearFocus()
        months = value
        prefs.edit().putInt("months", value).apply()
    }

    private fun useFrame(timeframe: String) {
        require(timeframe in frames)
        clearFocus()
        frame = timeframe
        matrix = false
        prefs.edit().putString("frame", frame).putBoolean("matrix", false).apply()
    }

    fun selectFrame(timeframe: String) {
        if (timeframe == frame && !matrix) return
        useFrame(timeframe)
        requestVisible()
    }

    fun openChart(timeframe: String) {
        useFrame(timeframe)
        navigate(Destination.CHART)
    }

    fun inspectCandle(link: CandleLink) {
        val current = market.value
        if (link.demo != current.demo || link.item.key !in current.quotes) return
        useFrame(link.frame)
        select(link.item)
        focus = link
        navigate(Destination.CHART)
    }

    fun openMatrix() {
        clearFocus()
        matrix = true
        navigate(Destination.CHART)
        prefs.edit().putBoolean("matrix", true).apply()
    }

    fun showLayer(layer: ChartLayer, visible: Boolean) {
        chartLayers = if (visible) chartLayers + layer else chartLayers - layer
        prefs.edit().putBoolean(layer.preference, visible).apply()
    }

    fun toggle(period: Int) {
        enabled = if (period in enabled) enabled - period else enabled + period
        prefs.edit().putStringSet("overlays", enabled.map(Int::toString).toSet()).apply()
    }
}
