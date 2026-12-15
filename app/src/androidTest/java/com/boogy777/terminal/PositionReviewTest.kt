package com.boogy777.terminal

import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.time.Instant
import java.time.LocalDate
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import uniffi.terminal_ffi.PositionRowV1
import uniffi.terminal_ffi.analyzePositionsV1

// API 35. The optional -e publicFutoi true path checks the dated ISS endpoint.
@RunWith(AndroidJUnit4::class)
class PositionReviewTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()
    private val delay = 15 * 86_400L

    @Test
    fun bundledRfudCatalogUsesContractCodesNotAssetNames() {
        val resources = ui.activity.resources
        val futures = resources.openRawResource(R.raw.rfud).bufferedReader().use { parseFutures(it.readText()) }
        val byTicker = futures.associate { it.instrument.ticker to it.instrument.positionFamily?.code }
        assertEquals("RI", byTicker.getValue("RIH7"))
        assertEquals("Si", byTicker.getValue("SiZ6"))
        assertEquals("Si", byTicker.getValue("SiH7"))
        assertEquals("SBERF", byTicker.getValue("SBERF"))
        assertNull(byTicker.getValue("AAOIF"))
        val stocks = resources.openRawResource(R.raw.tqbr).bufferedReader().use { parseCatalog(it.readText()) }
        assertTrue(stocks.isNotEmpty() && stocks.none { it.instrument.positionFamily != null })
    }

    @Test
    fun delayedSiAcrossSessionsKeepsCountsGapsAndAvailability() {
        val day = LocalDate.parse("2026-01-09")
        val public = InstrumentationRegistry.getArguments().getString("publicFutoi") == "true"
        val received = Instant.now().epochSecond
        val rows = if (public) {
            runBlocking { MarketData().loadPositions("Si", day) }
        } else {
            // Same two dates as the public page, one missing pair, and its actual final values.
            fun pair(time: String, session: Long, date: String?): List<PositionRowV1> {
                val at = Instant.parse("2026-01-09T${time}Z").epochSecond
                return listOf(
                    PositionRowV1("Si", true, session, 58, at, at + 9, date, received,
                        1_301_278, 1_403_249, -101_971, 14_517, 2_426),
                    PositionRowV1("Si", false, session, 58, at, at + 9, date, received,
                        -1_301_278, 3_282_087, -4_583_365, 395, 108),
                )
            }
            pair("20:50:00", 7475, "2026-01-12") + pair("16:05:00", 7475, null) +
                pair("15:45:00", 7474, "2026-01-09")
        }
        val knownAt = rows.maxOf { it.receivedAt }
        val series = analyzePositionsV1("Si", rows, knownAt, delay, 60)
        assertTrue(analyzePositionsV1("Si", rows, knownAt - 1, delay, 60).points.isEmpty())
        assertEquals(if (public) 174 else 2, series.points.size)
        assertEquals(1, series.missing)
        assertTrue(series.stale)
        assertEquals(day.toString(), series.points.first().sessionDate)
        assertTrue(series.points.any { it.gapBefore && it.physical.delta == null })
        val last = series.points.last()
        assertEquals("2026-01-12", last.sessionDate)
        assertEquals(knownAt, last.availableAt)
        assertEquals(1_301_278L, last.physical.net)
        assertEquals(-1_301_278L, last.legal.net)
        assertEquals(101_971L, last.physical.shortContracts)
        assertEquals(14_517L, last.physical.longPersons)
        assertEquals(108L, last.legal.shortPersons)
        val item = Instrument("SiZ6", "Доллар США", InstrumentKind.FUTURE)
        ui.runOnUiThread {
            ui.activity.setContent {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    PositionPanel(item, PositionState.Ready(series, false)) {}
                }
            }
        }
        ui.onNodeWithText("MOEX · Задержка 15 дней").assertExists()
        ui.onNodeWithText("Данные устарели").assertExists()
        ui.onNodeWithText("Пропущено наблюдений: 1").assertExists()
        ui.onNodeWithText("Дата сессии: 2026-01-12").performScrollTo().assertIsDisplayed()
        ui.onNodeWithText("108").performScrollTo().assertIsDisplayed()
        ui.onNodeWithContentDescription("История:", substring = true).performScrollTo()
            .performTouchInput { click(centerLeft) }
        ui.onNodeWithText("Дата сессии: 2026-01-09").assertExists()
        ui.onNodeWithContentDescription("Предыдущее наблюдение").assertIsNotEnabled()
    }
}
