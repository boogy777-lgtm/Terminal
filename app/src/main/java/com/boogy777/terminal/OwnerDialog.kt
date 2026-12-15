package com.boogy777.terminal

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.SecureFlagPolicy
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.math.BigDecimal
import java.math.RoundingMode
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import uniffi.terminal_ffi.SnapshotQualityV1

internal val ownerIcon = glyph("Server", "M3 3H21V11H3ZM3 13H21V21H3ZM6 6V8H9V6ZM6 16V18H9V16Z")

@Composable
internal fun OwnerDialog(model: TerminalViewModel, close: () -> Unit) {
    val feed = model.owner
    var port by rememberSaveable { mutableStateOf("7087") }
    // The draft must never enter a saved-state Bundle.
    var token by remember { mutableStateOf("") }
    var invalid by remember { mutableStateOf(false) }
    AlertDialog(
        properties = DialogProperties(securePolicy = SecureFlagPolicy.SecureOn),
        onDismissRequest = close,
        containerColor = ink.surface,
        title = { Text("Снимок сервера") },
        text = {
            Column(
                Modifier.fillMaxWidth().verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (feed == null) {
                    Caption("Укажите порт локального туннеля к Terminal. Ключ действует только в этом окне.")
                    OutlinedTextField(
                        value = port,
                        onValueChange = { if (it.length <= 5 && it.all(Char::isDigit)) port = it },
                        label = { Text("Порт") }, singleLine = true,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    OutlinedTextField(
                        value = token, onValueChange = { if (it.length <= 128) token = it },
                        label = { Text("Ключ чтения") }, singleLine = true,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
                        visualTransformation = PasswordVisualTransformation(),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    if (invalid) Caption("Порт от 1 до 65535. Ключ: 32–128 печатных символов ASCII без пробелов.")
                } else {
                    val view by feed.collectAsStateWithLifecycle()
                    OwnerDetails(view)
                }
            }
        },
        confirmButton = {
            if (feed == null) {
                TextButton(onClick = {
                    invalid = !model.connectOwner(port.toIntOrNull() ?: 0, token)
                    if (!invalid) token = ""
                }) { Text("Подключить") }
            } else {
                TextButton(onClick = model::disconnectOwner) { Text("Отключить") }
            }
        },
        dismissButton = { TextButton(onClick = close) { Text("Закрыть") } },
    )
}

@Composable
private fun OwnerDetails(view: OwnerView) {
    val status = when (view.status) {
        OwnerStatus.CONNECTING -> "Подключение…"
        OwnerStatus.CONNECTED -> "Сервер на связи"
        OwnerStatus.RESYNCED -> "Снимок синхронизирован"
        OwnerStatus.OFFLINE -> if (view.snapshot == null) "Нет связи. Повторяем подключение…"
            else "Нет связи. Снимок устарел."
        OwnerStatus.INCOMPATIBLE -> "Несовместимая версия API. Требуется v1."
        OwnerStatus.DENIED -> "Доступ отклонён. Проверьте ключ чтения."
        OwnerStatus.INVALID -> "Повреждённый снимок."
    }
    Text(status, color = if (view.status == OwnerStatus.CONNECTED) ink.accent else ink.text)
    val snapshot = view.snapshot ?: return
    val binding = snapshot.binding
    val quality = when (snapshot.quality) {
        SnapshotQualityV1.DEMO -> "Демо"
        SnapshotQualityV1.HISTORICAL -> "История"
        SnapshotQualityV1.RECONSTRUCTED -> "Восстановлено"
    }
    val scale = snapshot.priceScale.toInt()
    val price = BigDecimal.valueOf(snapshot.close, scale).toPlainString().replace('.', ',')
    Heading("${binding.instrument} · ${binding.timeframe}")
    Caption("$quality · ${snapshot.asOf}")
    when (view.status) {
        OwnerStatus.OFFLINE -> Caption("Без связи: ${view.staleSeconds} с")
        OwnerStatus.INCOMPATIBLE -> Caption("Снимок устарел. Возраст: ${view.staleSeconds} с")
        else -> Unit
    }
    Text("Закрытие: $price")
    HorizontalDivider(color = ink.line)
    for (reading in snapshot.ema) {
        val value = reading.value?.let {
            BigDecimal.valueOf(it).movePointLeft(scale).setScale(scale, RoundingMode.HALF_UP)
                .toPlainString().replace('.', ',')
        } ?: "Недостаточно свечей"
        Text("EMA ${reading.period} · $value")
    }
    Caption("Ревизия ${snapshot.configRevision} · Событие ${snapshot.seq}")
    Caption("${binding.namespace} / ${binding.instance} · ${binding.series}")
    HorizontalDivider(color = ink.line)
    Heading("Тревоги сервера")
    val page = view.publication?.alerts
    when {
        page == null -> Caption("Журнал тревог для этого снимка недоступен.")
        page.alerts.isEmpty() -> Caption("Ожидающих тревог нет")
        else -> {
            Caption("Ожидают доставки: ${page.alerts.size}${if (page.more) "+" else ""}. Просмотр не подтверждает доставку.")
            if (page.more) Caption("Показаны первые ${page.alerts.size} по порядку поступления.")
            val clock = remember { DateTimeFormatter.ofPattern("dd.MM.yyyy HH:mm:ss").withZone(ZoneId.of("Europe/Moscow")) }
            for (alert in page.alerts.asReversed()) {
                val direction = when (alert.kind) {
                    "EMA21_UP" -> "вверх"
                    "EMA21_DOWN" -> "вниз"
                    else -> continue
                }
                Text("${alert.instrument} · EMA 21 $direction · №${alert.cursor}")
                Caption("Свеча ${alert.date} · обнаружено ${clock.format(Instant.ofEpochMilli(alert.detectedAt))} МСК")
            }
        }
    }
}
