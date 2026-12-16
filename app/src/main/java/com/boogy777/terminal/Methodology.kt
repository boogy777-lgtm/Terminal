package com.boogy777.terminal

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

internal enum class ChartLayer(val title: String) {
    EMA("Линии EMA"), DONCHIAN("Канал Дончиана"), GRID("Сетка");

    val preference get() = "chart.$name"
}

@Composable
internal fun Methodology(model: TerminalSession, back: () -> Unit) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        IconButton(onClick = back) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Назад") }
        Text("Правила разбора", Modifier.semantics { heading() }, fontSize = 23.sp,
            lineHeight = 28.sp, fontWeight = FontWeight.Bold)
    }
    Caption("Флажки меняют только вид графика. Расчёт сигналов и лимиты риска от них не зависят.", gutters)
    SettingsGroup("Слои графика") {
        for ((index, layer) in ChartLayer.entries.withIndex()) {
            if (index > 0) HorizontalDivider(color = ink.line)
            val checked = layer in model.chartLayers
            val hint = when (layer) {
                ChartLayer.EMA -> if (model.enabled.isEmpty()) "Выберите периоды в настройках графика."
                    else "Периоды: ${model.enabled.sorted().joinToString()}. При скрытии выбор сохраняется."
                ChartLayer.DONCHIAN -> "Границы предыдущих 20 свечей видны на конце графика без курсора."
                ChartLayer.GRID -> "Линии по шкалам цены и времени."
            }
            Row(Modifier.fillMaxWidth().toggleable(checked, role = Role.Checkbox) { model.showLayer(layer, it) }
                .heightIn(min = 48.dp).padding(horizontal = 12.dp, vertical = 9.dp),
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Checkbox(checked, onCheckedChange = null)
                Column(Modifier.weight(1f)) {
                    Text(layer.title, fontSize = 15.sp, lineHeight = 20.sp, fontWeight = FontWeight.Medium)
                    Caption(hint)
                }
            }
        }
    }
    Sheet(gutters) {
        Heading("Методика")
        Text("Контекст интервала зависит от закрытия и взаимного положения EMA 21 и EMA 50.")
        Text("Диапазон — максимум и минимум предыдущих 20 свечей. Пробой отмечается по закрытию.")
        Text("Интервал ${frames.getValue(model.frame)}: за последние 20 свечей отмечаются пробои, " +
            "пересечения EMA 21 и объём от 1,5 среднего за предыдущие 20 свечей.")
    }
    RiskModel()
}

@Composable
private fun RiskModel() {
    Sheet(gutters) {
        Heading("Управление рисками")
        Text("ИИ может предложить сценарий. Владелец задаёт лимиты и активирует правила. " +
            "Проверка по одному инструменту работает и без ИИ. Заявки не отправляются.")
        Text("Номинал = |позиция + изменение| × цена за единицу × множитель контракта",
            color = ink.accent, fontWeight = FontWeight.SemiBold)
        Text("Позицию и изменение берут в контрактах со знаком. Например, −3 + 1 = −2. " +
            "При цене 1 000 ₽ и множителе 10 номинал составит 20 000 ₽, или 20 % капитала в 100 000 ₽. " +
            "Это размер позиции, а не прогноз убытка.")
        Text("Долю номинала в капитале округляют вверх до 0,01 процентного пункта.")
        Text("Если задан минимум доступной маржи, его сравнивают с текущим значением на счёте. " +
            "Сама проверка не рассчитывает и не прогнозирует маржу.")
        HorizontalDivider(color = ink.line)
        Heading("Результат проверки")
        RiskResult("WITHIN_LIMIT", "Номинал и доля капитала в пределах лимитов, минимум маржи соблюдён, если задан.")
        RiskResult("EXCEEDS_LIMIT", "Превышен хотя бы один лимит или доступная маржа ниже минимума.")
        RiskResult("RISK_UNKNOWN", "Оценка невозможна, если обязательных данных нет, они устарели или датированы " +
            "будущим числом. Денежные суммы должны быть в одной валюте и одинаковых единицах.")
    }
}

@Composable
private fun RiskResult(code: String, description: String) {
    Column {
        Text(code, fontSize = 14.sp, lineHeight = 20.sp, fontWeight = FontWeight.SemiBold)
        Caption(description)
    }
}
