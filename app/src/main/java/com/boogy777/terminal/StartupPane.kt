package com.boogy777.terminal

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.unit.dp
import kotlin.time.TimeSource

internal enum class StartupStep { SHELL, CACHED, CHART, ANALYTICS }

// Activity-local, Main only. A composed result hidden by a newer state before
// drawing must not count as a visible snapshot. Unseen stages have no time.
internal class StartupDraws {
    private val start = TimeSource.Monotonic.markNow()
    private val first = LongArray(StartupStep.entries.size) { -1 }

    fun record(step: StartupStep) {
        if (first[step.ordinal] < 0) first[step.ordinal] = start.elapsedNow().inWholeMicroseconds
    }

    operator fun get(step: StartupStep) = first[step.ordinal].takeIf { it >= 0 }
}

internal val LocalStartupDraws = staticCompositionLocalOf<StartupDraws?> { null }

@Composable
internal fun Modifier.startupDraw(step: StartupStep): Modifier {
    val draws = LocalStartupDraws.current ?: return this
    return drawWithContent {
        drawContent()
        draws.record(step)
    }
}

@Composable
internal fun StartupPane(model: TerminalViewModel) {
    val page = model.destination ?: Destination.OVERVIEW
    Scaffold(
        modifier = Modifier.drawWithContent {
            drawContent()
            model.shellDrawn()
        }.startupDraw(StartupStep.SHELL),
        containerColor = ink.background, contentColor = ink.text,
        bottomBar = { BottomDestinations(page, model::navigate) },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp)) {
            Heading("TERMINAL")
            if (model.failed) {
                Text("Не удалось открыть настройки")
                OutlinedButton(onClick = model::open) { Text("Повторить") }
            } else {
                Caption("Открываем список инструментов…")
                LoadingRows(4)
            }
        }
    }
}
