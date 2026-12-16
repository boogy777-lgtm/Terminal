package com.boogy777.terminal

import android.content.Context
import android.graphics.Bitmap
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.unit.dp
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.filters.SdkSuppress
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.*
import java.time.LocalDate

// Round 6. Run on a test device: gradlew connectedDebugAndroidTest
@RunWith(AndroidJUnit4::class)
class DecisionUiTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()

    private fun tab(title: String) = ui.onNode(hasText(title) and isSelectable())

    private fun withChartModel(test: (TerminalSession) -> Unit) {
        val model = ui.awaitSession()
        val item = model.market.value.selected
        val demo = model.market.value.demo
        val page = model.page
        val frame = model.frame
        val matrix = model.matrix
        val months = model.months
        try {
            test(model)
        } finally {
            ui.runOnIdle {
                model.switchSource(demo)
                model.select(item)
                model.openChart(frame)
                model.interval(months)
                if (matrix) model.openMatrix()
                model.navigate(page)
            }
        }
    }

    @Test
    fun positioningFollowsTheFutureAndNeverReplacesThePriceSeries() = withChartModel { model ->
        val original = model.book
        val si = Instrument("SiZ6", "Доллар США", InstrumentKind.FUTURE)
        val ri = Instrument("RIH7", "Индекс РТС", InstrumentKind.FUTURE)
        val fixture = SavedList("position-test", "Участники", listOf(si, ri, instruments.first()))
        try {
            ui.runOnIdle {
                model.switchSource(true)
                model.updateLists(original.save(fixture).display(fixture.id))
                model.select(si)
                model.openChart("d1")
            }
            fun open(family: String) {
                tab("Позиции").performScrollTo().performClick()
                val title = "Семейство $family · все активные серии"
                ui.waitUntil(15_000) { ui.onAllNodesWithText(title).fetchSemanticsNodes().isNotEmpty() }
                ui.onNodeWithText(title).performScrollTo().assertIsDisplayed()
            }
            open("Si")
            ui.onNodeWithText("Цена · SiZ6").assertExists()
            ui.onNodeWithText("Демо-данные").assertExists()
            ui.onNodeWithText("Контракты").performScrollTo().assertIsDisplayed()
            ui.onNodeWithText("Лица по направлениям").performScrollTo().assertIsDisplayed()
            ui.onNode((hasText("Изменение") or hasText("Δ нетто")) and isSelectable())
                .performScrollTo().performClick().assertIsSelected()
            ui.onNodeWithContentDescription("Следующее наблюдение").assertIsNotEnabled()
            ui.onNodeWithContentDescription("Предыдущее наблюдение").performScrollTo().performClick()
            ui.onNodeWithContentDescription("Следующее наблюдение").assertIsEnabled()
            tab("Дисбаланс").performScrollTo().performClick().assertIsSelected()
            ui.onNodeWithText("Позиции · %", substring = true).assertExists()
            if (InstrumentationRegistry.getArguments().getString("positionPreview") == "true") {
                ui.onNodeWithText("Лица по направлениям").performScrollTo().assertIsDisplayed()
                ui.onNodeWithText("Позиции участников").performScrollTo().assertIsDisplayed()
                ui.waitForIdle()
                val image = InstrumentationRegistry.getInstrumentation().uiAutomation.takeScreenshot()
                ui.activity.cacheDir.resolve("position-demo.png").outputStream().use {
                    check(image.compress(Bitmap.CompressFormat.PNG, 100, it))
                }
                image.recycle()
            }
            ui.runOnIdle { model.select(ri) }
            open("RI")
            ui.onNodeWithText("Цена · RIH7").assertExists()
            ui.onNodeWithText("Семейство Si", substring = true).assertDoesNotExist()
            ui.runOnIdle { model.select(instruments.first()) }
            tab("Позиции").assertDoesNotExist()
            ui.onNodeWithText("Позиции участников").assertDoesNotExist()
            assertEquals("d1", model.frame)
        } finally {
            ui.runOnIdle { model.updateLists(original) }
        }
    }

    @Test
    fun allInstrumentFilterSurvivesOpeningAnotherTickerAndReturning() = withChartModel { model ->
        val day = LocalDate.of(2026, 3, 5)
        val bar = BarV2(day.toString(), 0, 100, 120, 100, 120, 20)
        val saved = model.book
        if (saved.active.items.size < 2) ui.runOnIdle {
            model.updateLists(saved.add(saved.activeId, instruments.take(2)))
        }
        val watchlist = model.market.value.watchlist
        val target = watchlist.first { it != model.market.value.selected }
        val quotes = watchlist.associate { item ->
            val events = if (item == target) listOf(ObservationV1(0, ObservationKindV1.VOLUME, 2.0)) else emptyList()
            item.key to Quote(
                listOf(PointV2(bar, listOf(115.0, 110.0, 105.0, null, null), null)), pending = false,
                brief = BriefV1(BiasV1.UP, 115L, 95L, RangePositionV1.ABOVE, events, -4.17, -20.83),
            )
        }
        ui.activityRule.scenario.onActivity { activity ->
            model.navigate(Destination.EVENTS)
            activity.setContent {
                TerminalTheme(Appearance.DARK) {
                    val observed = model.market.collectAsState().value
                    TerminalScreen(Market(observed.demo, observed.selected, quotes, day, watchlist = watchlist), model)
                }
            }
        }
        ui.onNodeWithContentDescription("Фильтр событий").performClick()
        ui.onNodeWithText("Всплеск объёма").performClick()
        ui.onNodeWithText("Мои инструменты").performClick()
        val all = "Все · ${watchlist.size}"
        ui.onNodeWithText(all).performClick()
        ui.onNodeWithContentDescription("На график").performClick()
        ui.onNodeWithText(target.ticker).assertExists()
        tab("Свеча").assertIsSelected()
        ui.onNodeWithContentDescription("Назад").performClick()
        tab("События").assertIsSelected()
        ui.onNodeWithText(all).assertExists()
        ui.onNodeWithText("Сбросить").assertExists()
        if (saved != model.book) ui.runOnIdle { model.updateLists(saved) }
    }

    @Test
    fun selectedIntervalDrivesNativeReviewsAndSurvivesRecreation() = withChartModel { model ->
        ui.runOnIdle {
            model.switchSource(true)
            model.openChart("d1")
        }
        tab("Сценарии").performClick()
        ui.onNodeWithContentDescription("15 минут").performScrollTo().performClick()
        ui.waitUntil(20_000) { model.market.value.study("m15")?.usableBrief != null }
        ui.onNodeWithContentDescription("15 минут").assertIsSelected()
        ui.onNodeWithText("Показать на графике").performScrollTo().performClick()
        ui.onNodeWithContentDescription("Свечной график и объём, 15 минут").assertExists()
        tab("События").performClick()
        ui.onNodeWithContentDescription("15 минут").assertIsSelected()
        tab("Календарь").performClick()
        val points = checkNotNull(model.market.value.study("m15")).points
        val bar = points[points.lastIndex - 2].bar
        val stamp = bar.timestamp("m15")
        ui.onNodeWithText(stamp).performScrollTo().performClick()
        ui.activityRule.scenario.recreate()
        tab("Свеча").assertIsSelected()
        ui.onNodeWithText("15м · $stamp").assertExists()
        ui.onNodeWithContentDescription("Назад").performScrollTo().performClick()
        tab("Календарь").assertIsSelected()
        ui.onNodeWithText(stamp).assertExists()
    }

    @Test
    fun historicalLinkMovesChartHitTestingQuoteAndCandleTogether() {
        val start = LocalDate.of(2026, 1, 1)
        val points = List(96) { index ->
            val close = 1_000_000L + index * 10_000L
            val bar = BarV2(start.plusDays(index.toLong()).toString(), 0, close, close, close, close, 10)
            PointV2(bar, List(5) { null }, null)
        }
        withChartModel { model ->
            ui.waitUntil(20_000) { model.indicatorReady }
            val item = model.market.value.selected
            val market = Market(model.market.value.demo, item, mapOf(item.key to Quote(points, pending = false)),
                start.plusDays(95), watchlist = listOf(item))
            fun assertMonthlyDepth() = ui.runOnIdle {
                assertEquals(1, model.months)
                assertEquals(1, ui.activity.getSharedPreferences("viewer", Context.MODE_PRIVATE).getInt("months", 0))
            }
            ui.runOnIdle {
                model.openChart("d1")
                model.interval(1)
                model.updateIndicatorChain(emptyList())
            }
            assertMonthlyDepth()
            ui.activityRule.scenario.onActivity { activity ->
                model.inspectCandle(CandleLink(market.demo, item, "d1", points[1].bar.time))
                activity.setContent {
                    TerminalTheme(Appearance.DARK) {
                        Column(Modifier.verticalScroll(rememberScrollState())) {
                            ChartPanel(model, market, 190.dp, {}, {}, {})
                        }
                    }
                }
            }
            assertMonthlyDepth()
            tab("Свеча").assertIsSelected()
            ui.onNodeWithText("101,00 ₽").assertExists()
            ui.onNodeWithText("195,00 ₽").assertDoesNotExist()
            // Far outside the latest viewport: the first wick must belong to day one.
            ui.waitUntil(20_000) {
                ui.onAllNodesWithTag(FERROCHART_READY, useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNodeWithContentDescription("Свечной график и объём, 1 день")
                .performTouchInput { click(Offset(1f, center.y)) }
            ui.onNodeWithText("100,00 ₽").assertExists()
            ui.onNodeWithText("1Д · ${points.first().bar.timestamp("d1")}").assertExists()
            assertMonthlyDepth()
            ui.onNodeWithText("К последней").performScrollTo().performClick()
            ui.onNodeWithText("195,00 ₽").assertExists()
            ui.onNodeWithText("К последней").assertDoesNotExist()
            assertMonthlyDepth()
            // The latest date is 6 April, so the one-month window starts on 6 March.
            val firstMonthly = points.first { it.bar.date == "2026-03-06" }
            ui.waitUntil(20_000) {
                ui.onAllNodesWithTag(FERROCHART_READY, useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNodeWithContentDescription("Свечной график и объём, 1 день")
                .performScrollTo()
                .performTouchInput { click(Offset(1f, center.y)) }
            ui.onNodeWithText("164,00 ₽").assertExists()
            ui.onNodeWithText("1Д · ${firstMonthly.bar.timestamp("d1")}").assertExists()
            assertMonthlyDepth()
            // SMA20 on the first visible date needs 19 closes outside the viewport.
            ui.waitUntil(20_000) {
                ui.onAllNodes(hasText("Индикаторы") and isEnabled()).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNodeWithText("Индикаторы").performScrollTo().performClick()
            ui.onNodeWithText("SMA").performScrollTo().performClick()
            ui.waitUntil(20_000) {
                ui.onAllNodesWithText("154,50", substring = true).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNode(hasText("FerroChart", substring = true) and hasText("154,50", substring = true))
                .assertExists()
            ui.waitUntil(20_000) {
                ui.onAllNodes(hasText("+ шаг") and isEnabled()).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNodeWithText("+ шаг").performScrollTo().performClick()
            ui.onNodeWithText("SMA").performScrollTo().performClick()
            // The second SMA20 averages the preceding 20 SMA20 values, 135.50..154.50.
            ui.waitUntil(20_000) {
                ui.onAllNodesWithText("145,00", substring = true).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNode(hasText("FerroChart", substring = true) and hasText("145,00", substring = true))
                .assertExists()
            ui.onNodeWithText("Отменить шаг").performScrollTo().performClick()
            ui.waitUntil(20_000) {
                ui.onAllNodesWithText("154,50", substring = true).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNodeWithText("Период").performScrollTo().performClick()
            ui.onNode(hasSetTextAction()).performTextReplacement("0")
            ui.onNodeWithText("Применить").assertIsNotEnabled()
            ui.onNode(hasSetTextAction()).performTextReplacement("20")
            ui.onNodeWithText("Применить").performClick()
            ui.waitUntil(20_000) {
                ui.onAllNodesWithText("154,50", substring = true).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNodeWithContentDescription("Сбросить индикаторы").performScrollTo().performClick()
            ui.onNodeWithText("FerroChart", substring = true).assertDoesNotExist()
            ui.onNodeWithText("Индикаторы").performScrollTo().performClick()
            ui.onNodeWithText("BOLL").performScrollTo().performClick()
            ui.waitUntil(20_000) {
                ui.onAllNodes(hasText("+ шаг") and isEnabled()).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNodeWithText("+ шаг").performScrollTo().performClick()
            ui.onNodeWithText("Линия 2").performClick()
            ui.onNodeWithText("VWAP").performScrollTo().assertIsNotEnabled()
            ui.onNodeWithText("SMA").performScrollTo().performClick()
            ui.waitUntil(20_000) {
                ui.onAllNodesWithText("Цепочка: BOLL → линия 2 → SMA").fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNodeWithText("Цепочка: BOLL → линия 2 → SMA").assertExists()
            ui.waitUntil(20_000) {
                ui.onAllNodesWithText("145,00", substring = true).fetchSemanticsNodes().isNotEmpty()
            }
            ui.onNode(hasText("FerroChart", substring = true) and hasText("145,00", substring = true))
                .assertExists()
            ui.onNodeWithContentDescription("Сбросить индикаторы").performScrollTo().performClick()
        }
    }

    @Test
    fun indicatorDocumentSurvivesNavigationAndNewSessionButInvalidDataIsNotRestored() = withChartModel { model ->
        val prefs = ui.activity.getSharedPreferences("study-restoration-test", Context.MODE_PRIVATE)
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
        val steps = listOf(ChartModel.Step("boll", period = 20), ChartModel.Step("sma", "mid", 3, 2))
        val canonical = """{"algorithm":"ferrochart-indicators/0.8.0","steps":[{"name":"boll","period":20},{"name":"sma","input":"mid","period":3}]}"""
        lateinit var first: TerminalSession
        lateinit var restored: TerminalSession
        lateinit var invalid: TerminalSession
        try {
            ui.runOnIdle {
                prefs.edit().clear().commit()
                first = TerminalSession(ui.activity.application as TerminalApplication, scope, prefs, model.book, null)
            }
            ui.waitUntil(20_000) { first.indicatorReady }
            ui.runOnIdle { first.updateIndicatorChain(steps) }
            ui.waitUntil(20_000) { prefs.getString("indicatorStudy", null) == canonical }
            ui.runOnIdle {
                first.navigate(Destination.CHART)
                first.navigate(Destination.OVERVIEW)
                first.navigate(Destination.CHART)
                assertEquals(steps, first.indicatorChain)
                restored = TerminalSession(ui.activity.application as TerminalApplication, scope, prefs, model.book, null)
            }
            ui.waitUntil(20_000) { restored.indicatorReady }
            ui.runOnIdle {
                assertEquals(steps, restored.indicatorChain)
                prefs.edit().putString("indicatorStudy", """{"algorithm":"future","steps":[{"name":"ema"}]}""").commit()
                invalid = TerminalSession(ui.activity.application as TerminalApplication, scope, prefs, model.book, null)
            }
            ui.waitUntil(20_000) { invalid.indicatorReady }
            ui.runOnIdle { assertEquals(emptyList<ChartModel.Step>(), invalid.indicatorChain) }
        } finally {
            ui.runOnIdle { scope.cancel(); prefs.edit().clear().commit() }
        }
    }

    @Test
    fun aPreviousBreakoutIsNotPresentedAsConfirmedDuringRefreshOrFailure() {
        val bar = BarV2("2026-03-05", 0, 100, 120, 100, 120, 20)
        val ready = Quote(
            listOf(PointV2(bar, listOf(115.0, 110.0, 105.0, null, null), null)),
            pending = false, brief = BriefV1(BiasV1.UP, 115L, 95L, RangePositionV1.ABOVE, emptyList(), -4.17, -20.83),
        )
        val quote = mutableStateOf(ready)
        ui.activityRule.scenario.onActivity { activity ->
            activity.setContent {
                TerminalTheme(Appearance.LIGHT) {
                    val item = instruments.first()
                    val snapshot = Market(true, item, mapOf(item.ticker to quote.value), LocalDate.parse(bar.date))
                    Column { Scenarios(snapshot, "d1", {}, { quote.value = ready }) }
                }
            }
        }
        ui.onNodeWithText("Подтверждён").assertExists()
        ui.runOnIdle { quote.value = ready.copy(pending = true) }
        ui.onAllNodesWithContentDescription("Загрузка данных").onFirst().assertExists()
        ui.onNodeWithText("Подтверждён").assertDoesNotExist()
        ui.runOnIdle { quote.value = ready.copy(error = "Нет связи с MOEX") }
        ui.onNodeWithText("Подтверждён").assertDoesNotExist()
        ui.onNodeWithText("Повторить загрузку").performClick()
        ui.onNodeWithText("Подтверждён").assertExists()
    }

    // Round 19, API 26+ PixelCopy: every checkbox must change the rendered chart.
    @Test
    @SdkSuppress(minSdkVersion = 26)
    fun methodologyKeepsPeriodsAndScrollAndControlsEachChartLayer() = withChartModel { model ->
        val original = model.chartLayers
        val periods = model.enabled
        val book = model.book
        val prefs = ui.activity.getSharedPreferences("viewer", Context.MODE_PRIVATE)
        val rules = ui.onNode(hasText("Правила разбора") and hasText("Методика"))
        fun chart(): Bitmap {
            ui.waitUntil(20_000) {
                ui.onAllNodesWithTag(FERROCHART_READY, useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty()
            }
            return ui.onNodeWithTag(FERROCHART_READY, useUnmergedTree = true)
                .performScrollTo().captureToImage().asAndroidBitmap()
        }
        try {
            ui.runOnIdle {
                model.switchSource(true)
                if (book.active.items.isEmpty()) model.updateLists(book.add(book.activeId, instruments.take(1)))
                model.openChart("d1")
                if (21 !in periods) model.toggle(21)
                for (layer in ChartLayer.entries) model.showLayer(layer, true)
            }
            ui.waitUntil(20_000) { model.market.value.study("d1")?.usableBrief != null }
            val brief = model.market.value.study("d1")?.usableBrief
            tab("Ещё").performClick()
            rules.performScrollTo().performClick()
            Destination.entries.forEach { tab(it.title).assertIsDisplayed() }
            for (layer in ChartLayer.entries) {
                ui.onNode(hasText(layer.title) and isToggleable()).performScrollTo()
                    .assertIsOn().performClick().assertIsOff()
                assertFalse(prefs.getBoolean(layer.preference, true))
            }
            ui.onNodeWithText("RISK_UNKNOWN").performScrollTo()
            ui.activityRule.scenario.recreate()
            ui.onNodeWithText("RISK_UNKNOWN").assertIsDisplayed()
            ui.runOnIdle { ui.activity.onBackPressedDispatcher.onBackPressed() }
            rules.assertIsDisplayed()
            tab("График").performClick()
            ui.onNodeWithText("Настроить EMA").assertExists()
            var previous = chart()
            for (layer in ChartLayer.entries) {
                ui.runOnIdle { model.showLayer(layer, true) }
                val next = chart()
                assertFalse(layer.name, previous.sameAs(next))
                previous = next
            }
            ui.onNodeWithText("EMA (21)").assertExists()
            assertEquals(periods + 21, model.enabled)
            assertEquals(brief, model.market.value.study("d1")?.usableBrief)
        } finally {
            ui.runOnIdle {
                if (21 !in periods) model.toggle(21)
                for (layer in ChartLayer.entries) model.showLayer(layer, layer in original)
                model.updateLists(book)
            }
        }
    }

    @Test
    fun allFiveDestinationsStayReachableAndAppearanceSurvivesRecreation() {
        val titles = listOf("Обзор", "График", "Сценарии", "События", "Ещё")
        for (title in titles) {
            tab(title).performClick()
            tab(title).assertIsSelected()
            titles.forEach { tab(it).assertIsDisplayed() }
        }
        ui.onNodeWithText("Оформление", useUnmergedTree = true).performScrollTo().performClick()
        val themes = listOf("Системная", "Светлая", "Тёмная")
        val initial = themes.first { ui.onAllNodes(hasText(it) and isSelected()).fetchSemanticsNodes().isNotEmpty() }
        val next = if (initial == "Тёмная") "Светлая" else "Тёмная"
        try {
            tab(next).performClick()
            ui.activityRule.scenario.recreate()
            tab("Ещё").assertIsSelected()
            ui.onNodeWithText("Оформление", useUnmergedTree = true).performScrollTo().performClick()
            tab(next).assertIsSelected()
        } finally {
            tab(initial).performClick()
            tab("Обзор").performClick()
        }
    }
}
