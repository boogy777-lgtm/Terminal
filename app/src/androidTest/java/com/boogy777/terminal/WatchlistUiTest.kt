package com.boogy777.terminal

import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModelProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith

// Round 7. API 35 emulator: gradlew connectedDebugAndroidTest
@RunWith(AndroidJUnit4::class)
class WatchlistUiTest {
    @get:Rule val ui = createAndroidComposeRule<MainActivity>()

    private fun withLists(test: (TerminalViewModel) -> Unit) {
        val model = ui.runOnIdle { ViewModelProvider(ui.activity)[TerminalViewModel::class.java] }
        val original = model.book
        val page = model.page
        val before = model.market.value
        val stars = model.favorites
        try {
            ui.runOnIdle {
                model.switchSource(true)
                val fixture = SavedList("test-list", "Проверка", instruments.take(2))
                model.updateLists(original.save(fixture).display(fixture.id))
                model.navigate(Destination.OVERVIEW)
            }
            test(model)
        } finally {
            ui.runOnIdle {
                model.listPage = null
                model.updateLists(original)
                model.select(before.selected)
                for (item in before.watchlist) {
                    if ((item.key in stars) != (item.key in model.favorites)) model.star(item)
                }
                model.switchSource(before.demo)
                model.navigate(page)
            }
        }
    }

    private fun pick(query: String, ticker: String) {
        ui.onNode(hasSetTextAction()).performTextReplacement(query)
        val row = hasText(ticker) and isToggleable()
        ui.waitUntil(5_000) { ui.onAllNodes(row).fetchSemanticsNodes().isNotEmpty() }
        ui.onNode(row).assertIsOff().performClick().assertIsOn()
    }

    @Test
    fun batchSearchKeepsSelectionAcrossFiltersAndPublishesOnlyOnAdd() = withLists { model ->
        val before = model.market.value
        ui.onNodeWithContentDescription("Найти инструмент").performClick()
        ui.onNodeWithText("Акции").performClick()
        pick("аэрофлот", "AFLT")
        ui.onNodeWithText("Фьючерсы").performClick()
        pick("siz6", "SiZ6")
        ui.onNodeWithText("Все").performClick()
        pick("ru0009029557", "SBERP")
        ui.runOnIdle { assertEquals(before.watchlist, model.market.value.watchlist) }
        ui.onNodeWithText("Добавить в список (3)").performClick()
        ui.runOnIdle {
            assertEquals(before.selected, model.market.value.selected)
            val saved = decodeLists(ui.activity.getSharedPreferences("viewer", 0).getString("watchlists", null))
            assertEquals(model.book, saved)
            assertEquals(listOf("SBER", "GAZP", "AFLT", "RFUD:SiZ6", "SBERP"), saved.active.items.map { it.key })
            assertEquals(saved.active.items, model.market.value.watchlist)
        }
        ui.onNodeWithContentDescription("Найти инструмент").performClick()
        ui.onNode(hasSetTextAction()).performTextReplacement("siz6")
        ui.onNodeWithText("Добавить в список (0)").assertIsNotEnabled()
        ui.onNodeWithContentDescription("SiZ6 в списке").assertIsDisplayed().assertHasClickAction().performClick()
        ui.onNodeWithText("SiZ6 · 1Д").assertExists()
        ui.onNode(hasText("События") and isSelectable()).performClick()
        ui.onNodeWithText("Мои инструменты").performClick()
        ui.onNodeWithText("Все · 5").performClick()
    }

    @Test
    fun shortWindowAllowsAddingToAnotherListWithoutChangingQuotes() = withLists { model ->
        val before = model.market.value
        val target = SavedList("other", "Контракты", emptyList())
        ui.activityRule.scenario.onActivity { activity ->
            model.updateLists(model.book.save(target))
            activity.setContent {
                TerminalTheme(Appearance.DARK) {
                    Box(Modifier.height(285.dp)) {
                        InstrumentSearch(model.directory, true, model.book.lists, model.book.activeId,
                            add = { id, items -> model.updateLists(model.book.add(id, items)) }, open = null)
                    }
                }
            }
        }
        pick("siz6", "SiZ6")
        ui.onNodeWithContentDescription("Выбрать список").performClick()
        ui.onNodeWithText(target.name).performClick()
        ui.onNode(hasText("Добавить", substring = true) and hasClickAction()).assertIsDisplayed().performClick()
        ui.runOnIdle {
            assertEquals("RFUD:SiZ6", model.book.lists.single { it.id == target.id }.items.single().key)
            assertEquals(before.watchlist, model.market.value.watchlist)
            assertEquals(before.selected, model.market.value.selected)
        }
    }

    @Test
    fun draftSurvivesRecreationAndOnlySavedActiveListLoadsQuotes() = withLists { model ->
        val before = model.market.value
        ui.onNodeWithContentDescription("Список инструментов").performClick()
        ui.onNodeWithText("Создать список").performClick()
        ui.onNode(hasSetTextAction()).performTextReplacement("Авиация")
        ui.onNodeWithText("Добавить инструменты", substring = true).performScrollTo().performClick()
        pick("aflt", "AFLT")
        ui.onNodeWithText("Добавить в список (1)").performClick()
        ui.activityRule.scenario.recreate()
        ui.onNodeWithContentDescription("Убрать AFLT из списка").assertIsDisplayed()
        ui.runOnIdle { assertFalse(model.book.lists.any { it.name == "Авиация" }) }
        ui.onNodeWithText("Сохранить").performClick()
        ui.runOnIdle { assertEquals(before.quotes.keys, model.market.value.quotes.keys) }
        ui.onNodeWithText("Авиация").performClick()
        ui.runOnIdle {
            assertEquals("Авиация", model.book.active.name)
            assertEquals(setOf("AFLT"), model.market.value.quotes.keys)
        }
        ui.onNodeWithText("AFLT · 1Д").assertExists()
    }
}
