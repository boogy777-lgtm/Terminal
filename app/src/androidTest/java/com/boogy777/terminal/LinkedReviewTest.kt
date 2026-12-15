package com.boogy777.terminal

import androidx.activity.compose.setContent
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.lifecycle.ViewModelProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.time.LocalDate
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.*

// Round 8. Android SDK 35 / Compose BOM 2024.12.01; ordinary instrumentation.
@RunWith(AndroidJUnit4::class)
class LinkedReviewTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()

    private data class InitialState(
        val selected: Instrument,
        val demo: Boolean,
        val page: Destination,
        val frame: String,
        val matrix: Boolean,
        val months: Int,
    )

    private data class ReviewFixture(
        val market: Market,
        val intraday: Quote,
        val linked: BarV2,
        val last: BarV2,
        val daily: BarV2,
    )

    private fun tab(title: String) = ui.onNode(hasText(title) and isSelectable())

    private fun withChartModel(test: (TerminalViewModel, InitialState) -> Unit) {
        val model = ui.runOnIdle { ViewModelProvider(ui.activity)[TerminalViewModel::class.java] }
        val initial = ui.runOnIdle {
            InitialState(model.market.value.selected, model.market.value.demo, model.page,
                model.frame, model.matrix, model.months)
        }
        try {
            test(model, initial)
        } finally {
            ui.runOnIdle {
                model.select(initial.selected)
                model.openChart(initial.frame)
                model.interval(initial.months)
                if (initial.matrix) model.openMatrix()
                model.navigate(initial.page)
            }
        }
    }

    private fun showTerminal(
        model: TerminalViewModel,
        destination: Destination,
        content: @Composable () -> Unit,
    ) {
        ui.activityRule.scenario.onActivity { activity ->
            model.openChart("m15")
            model.navigate(destination)
            activity.setContent {
                TerminalTheme(Appearance.DARK) { content() }
            }
        }
    }

    private fun fixture(
        selected: Instrument,
        demo: Boolean,
        kind: ObservationKindV1,
        eventIndex: Int,
    ): ReviewFixture {
        val date = "2026-03-05"
        val bars = listOf(
            BarV2(date, 555, 1_010_000, 1_080_000, 1_000_000, 1_070_000, 101),
            BarV2(date, 570, 1_210_000, 1_340_000, 1_200_000, 1_330_000, 202),
            BarV2(date, 585, 1_610_000, 1_740_000, 1_600_000, 1_730_000, 303),
        )
        val dailyBar = BarV2(date, 0, 9_000_000, 9_900_000, 8_500_000, 9_800_000, 9_999)
        fun quote(
            points: List<BarV2>,
            events: List<ObservationV1>,
            bias: BiasV1 = BiasV1.UP,
            upper: Long = 1_250_000,
            lower: Long = 1_000_000,
            position: RangePositionV1 = RangePositionV1.ABOVE,
        ) = Quote(
            points.map { PointV2(it, List(5) { null }, null) },
            pending = false,
            brief = BriefV1(bias, upper, lower, position,
                events, -4.17, -20.83),
        )

        val reference = if (kind == ObservationKindV1.VOLUME) 2.0 else 1_150_000.0
        val intraday = quote(bars, listOf(ObservationV1(eventIndex, kind, reference)))
        val daily = quote(listOf(dailyBar), listOf(
            ObservationV1(0, ObservationKindV1.BREAK_LOW, 10_000_000.0),
        ), bias = BiasV1.DOWN, upper = 10_500_000, lower = 10_000_000, position = RangePositionV1.BELOW)
        return ReviewFixture(
            Market(demo, selected, mapOf(selected.key to daily), LocalDate.parse(date),
                studies = mapOf("m15" to intraday), watchlist = listOf(selected)),
            intraday, bars[eventIndex], bars.last(), dailyBar,
        )
    }

    private fun assertLinkedBar(model: TerminalViewModel, fixture: ReviewFixture) {
        tab("Свеча").assertIsSelected()
        ui.onNodeWithText("15м · ${fixture.linked.timestamp("m15")}").assertExists()
        ui.onNodeWithText(price(fixture.linked.close.toDouble())).assertExists()
        ui.onNodeWithText("15м · ${fixture.last.timestamp("m15")}").assertDoesNotExist()
        ui.onNodeWithText(price(fixture.daily.close.toDouble())).assertDoesNotExist()
        ui.runOnIdle {
            assertEquals(
                CandleLink(fixture.market.demo, fixture.market.selected, "m15", fixture.linked.time),
                model.focus,
            )
        }
    }

    @Test
    fun intradayEventOpensItsExactCandleAndBackReturnsToEvents() = withChartModel { model, initial ->
        val fixture = fixture(initial.selected, initial.demo, ObservationKindV1.VOLUME, eventIndex = 0)
        showTerminal(model, Destination.EVENTS) { TerminalScreen(fixture.market, model) }

        tab("5м").performClick()
        ui.runOnIdle { assertEquals("m5", model.frame) }
        tab("15м").performClick()
        ui.runOnIdle { assertEquals("m15", model.frame) }
        ui.onNodeWithContentDescription("На график").performScrollTo().performClick()
        assertLinkedBar(model, fixture)
        val candle = ui.onNodeWithText("15м · ${fixture.linked.timestamp("m15")}")
        val evidence = ui.onNodeWithText("Всплеск объёма")
        evidence.performScrollTo().assertIsDisplayed()
        assertTrue(evidence.fetchSemanticsNode().positionInRoot.y > candle.fetchSemanticsNode().positionInRoot.y)
        ui.onNodeWithText("К последней").performScrollTo().performClick()
        tab("Свеча").performScrollTo().performClick()
        ui.onNodeWithText("15м · ${fixture.last.timestamp("m15")}").assertExists()
        ui.onNodeWithText("Всплеск объёма").assertDoesNotExist()
        ui.onNodeWithContentDescription("Назад").performScrollTo().performClick()

        tab("События").assertIsSelected()
        tab("15м").assertIsSelected()
        ui.onNodeWithContentDescription("На график").assertExists()
        ui.runOnIdle {
            assertEquals(Destination.EVENTS, model.page)
            assertEquals("m15", model.frame)
        }
    }

    @Test
    fun scenarioHistoryLinksTheIntradayBreakoutAndRejectsStaleOrMissingReview() =
        withChartModel { model, initial ->
            val fixture = fixture(initial.selected, initial.demo, ObservationKindV1.BREAK_HIGH, eventIndex = 1)
            val market = mutableStateOf(fixture.market)
            showTerminal(model, Destination.SCENARIOS) { TerminalScreen(market.value, model) }

            ui.onNodeWithText("История").performClick()
            ui.onNodeWithText("Выход вверх").performScrollTo().performClick()
            assertLinkedBar(model, fixture)
            ui.onNodeWithContentDescription("Назад").performClick()
            tab("Сценарии").assertIsSelected()
            ui.onNode(hasText("История") and isSelected()).assertExists()

            ui.runOnIdle {
                market.value = market.value.copy(
                    studies = mapOf("m15" to fixture.intraday.copy(pending = true)),
                )
            }
            ui.onNodeWithText("Выход вверх").assertDoesNotExist()
            ui.onNodeWithText("Выход вниз").assertDoesNotExist()

            ui.runOnIdle { market.value = market.value.copy(studies = emptyMap()) }
            ui.onNodeWithText("Выход вверх").assertDoesNotExist()
            ui.onNodeWithText("Выход вниз").assertDoesNotExist()
        }
}
