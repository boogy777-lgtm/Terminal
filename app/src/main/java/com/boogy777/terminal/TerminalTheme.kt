package com.boogy777.terminal

import androidx.compose.foundation.background
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

internal enum class Appearance(val title: String) {
    SYSTEM("Системная"), LIGHT("Светлая"), DARK("Тёмная")
}

internal class TerminalInk(
    val background: Color, val surface: Color, val inset: Color, val line: Color,
    val text: Color, val muted: Color, val accent: Color, val tint: Color,
    val up: Color, val down: Color, val warning: Color,
    val grid: Color, val cursor: Color, val ema: List<Color>,
)

private val paper = TerminalInk(
    Color(0xFFF3F5F6), Color.White, Color(0xFFE9EFF1), Color(0xFFCCD7DD),
    Color(0xFF16252F), Color(0xFF516572), Color(0xFF276564), Color(0xFFDCECEB),
    Color(0xFF276D58), Color(0xFFA6463E), Color(0xFF8A5E22),
    Color(0xFFE4E8EE), Color(0xFF283952),
    listOf(Color(0xFF287680), Color(0xFF925B19), Color(0xFF5C64A0), Color(0xFFA85470), Color(0xFF5C753A)),
)

private val slate = TerminalInk(
    Color(0xFF0D1820), Color(0xFF14232D), Color(0xFF1C2D38), Color(0xFF304550),
    Color(0xFFE9EFF1), Color(0xFFA8B8C2), Color(0xFF8FBDBA), Color(0xFF1E383E),
    Color(0xFF85BCAB), Color(0xFFDB958B), Color(0xFFD6B377),
    Color(0xFF263946), Color(0xFFDDE4EF),
    listOf(Color(0xFF86BCC5), Color(0xFFDCB27D), Color(0xFFADB0DD), Color(0xFFD4A2B3), Color(0xFFB4C591)),
)

private val LocalInk = staticCompositionLocalOf { paper }
internal val ink: TerminalInk @Composable get() = LocalInk.current

@Composable
internal fun TerminalTheme(appearance: Appearance, content: @Composable (dark: Boolean) -> Unit) {
    val dark = when (appearance) {
        Appearance.SYSTEM -> isSystemInDarkTheme()
        Appearance.LIGHT -> false
        Appearance.DARK -> true
    }
    val colors = if (dark) slate else paper
    val scheme = remember(dark) {
        val base = if (dark) darkColorScheme() else lightColorScheme()
        with(colors) {
            base.copy(
                primary = accent, onPrimary = background, primaryContainer = tint, onPrimaryContainer = text,
                secondary = accent, secondaryContainer = tint, onSecondaryContainer = text,
                background = background, onBackground = text, surface = surface, onSurface = text,
                surfaceVariant = inset, onSurfaceVariant = muted, surfaceTint = Color.Transparent,
                surfaceContainer = surface, surfaceContainerHigh = surface, surfaceContainerHighest = inset,
                outline = muted, outlineVariant = line, error = down,
            )
        }
    }
    CompositionLocalProvider(LocalInk provides colors) {
        MaterialTheme(colorScheme = scheme) { content(dark) }
    }
}

@Composable
internal fun Bone(modifier: Modifier) {
    Spacer(modifier.background(ink.inset, RoundedCornerShape(7.dp)))
}

@Composable
internal fun LoadingRows(rows: Int) {
    Column(Modifier.fillMaxWidth().semantics(mergeDescendants = true) { contentDescription = "Загрузка данных" },
        verticalArrangement = Arrangement.spacedBy(16.dp)) {
        repeat(rows) {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Bone(Modifier.size(40.dp))
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Bone(Modifier.fillMaxWidth(.65f).height(16.dp))
                    Bone(Modifier.fillMaxWidth(.92f).height(12.dp))
                }
            }
        }
    }
}
