package com.boogy777.terminal

import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.*
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

internal fun glyph(name: String, data: String) = ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f)
    .addPath(
        pathData = PathParser().parsePathString(data).toNodes(),
        stroke = SolidColor(Color.Black), strokeLineWidth = 1.8f,
        strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round,
    ).build()

internal enum class Destination(val title: String, val icon: ImageVector) {
    OVERVIEW("Обзор", glyph("Overview", "M3 3H10V10H3Z M14 3H21V10H14Z M3 14H10V21H3Z M14 14H21V21H14Z")),
    CHART("График", glyph("Chart", "M5 5V8M3 8H7V15H3ZM5 15V19 M12 2V5M10 5H14V12H10ZM12 12V16 M19 8V11M17 11H21V18H17ZM19 18V22")),
    SCENARIOS("Сценарии", glyph("Paths", "M2 21H4Q6 21 6 19V5Q6 3 8 3H12M6 9H11M6 16H11 M14 6L16 8L21 3 M14 15L16 17L21 12")),
    EVENTS("События", glyph("Events", "M13 21H5Q3 21 3 19V6Q3 4 5 4H19Q21 4 21 6V13M3 9H21M8 2V6M16 2V6 M16 18.5A2.5 2.5 0 1 1 21 18.5A2.5 2.5 0 1 1 16 18.5")),
    MORE("Ещё", glyph("More", "M4 10.5A1.5 1.5 0 1 1 4 13.5A1.5 1.5 0 1 1 4 10.5 M12 10.5A1.5 1.5 0 1 1 12 13.5A1.5 1.5 0 1 1 12 10.5 M20 10.5A1.5 1.5 0 1 1 20 13.5A1.5 1.5 0 1 1 20 10.5")),
}

@Composable
internal fun BottomDestinations(current: Destination, select: (Destination) -> Unit) {
    Surface(color = ink.background) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            HorizontalDivider(color = ink.line)
            Row(
                Modifier.navigationBarsPadding().widthIn(max = 760.dp).fillMaxWidth()
                    .selectableGroup().padding(horizontal = 3.dp, vertical = 5.dp),
            ) {
                for (page in Destination.entries) {
                    val active = page == current
                    val color = if (active) ink.accent else ink.muted
                    Column(
                        Modifier.weight(1f).clip(RoundedCornerShape(9.dp))
                            .background(if (active) ink.tint else Color.Transparent)
                            .selectable(active, role = Role.Tab) { select(page) }.padding(vertical = 6.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Icon(page.icon, null, Modifier.size(23.dp), tint = if (active) ink.accent else ink.text)
                        Text(page.title, color = if (active) color else ink.text, fontSize = 12.sp, lineHeight = 15.sp,
                            textAlign = TextAlign.Center, fontWeight = if (active) FontWeight.Bold else FontWeight.Medium)
                    }
                }
            }
        }
    }
}

@Composable
internal fun Sheet(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    Surface(
        modifier.fillMaxWidth(), shape = panelShape, color = ink.surface,
        contentColor = ink.text, border = BorderStroke(1.dp, ink.line),
    ) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(9.dp), content = content)
    }
}

@Composable
internal fun LineTabs(
    labels: List<String>, index: Int, modifier: Modifier = Modifier, choose: (Int) -> Unit,
) {
    Box(modifier.fillMaxWidth()) {
        HorizontalDivider(Modifier.align(Alignment.BottomCenter), color = ink.line)
        Row(Modifier.fillMaxWidth().selectableGroup()) {
            labels.forEachIndexed { i, label ->
                val active = index == i
                Box(Modifier.weight(1f).selectable(active, role = Role.Tab) { choose(i) }
                    .heightIn(min = 40.dp), contentAlignment = Alignment.Center) {
                    Text(label, Modifier.padding(vertical = 8.dp), color = if (active) ink.text else ink.muted,
                        fontSize = 14.sp, lineHeight = 18.sp, fontWeight = FontWeight.SemiBold)
                    if (active) Spacer(Modifier.align(Alignment.BottomCenter).fillMaxWidth()
                        .height(3.dp).background(ink.accent, RoundedCornerShape(2.dp)))
                }
            }
        }
    }
}

internal val panelShape = RoundedCornerShape(9.dp)

@Composable
internal fun PageTitle(text: String, action: @Composable () -> Unit = {}) {
    Row(gutters.fillMaxWidth().heightIn(min = 36.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(text, Modifier.weight(1f).semantics { heading() }, fontSize = 27.sp, lineHeight = 32.sp,
            letterSpacing = (-.5).sp, fontWeight = FontWeight.Bold)
        action()
    }
}

@Composable
internal fun Segments(
    labels: List<String>, index: Int, modifier: Modifier = Modifier, choose: (Int) -> Unit,
) {
    Row(modifier.fillMaxWidth().clip(panelShape).border(1.dp, ink.line, panelShape)
        .background(ink.surface).selectableGroup()) {
        labels.forEachIndexed { i, label ->
            val active = index == i
            Box(Modifier.weight(1f).clip(panelShape)
                .background(if (active) ink.accent else Color.Transparent)
                .selectable(active, role = Role.Tab) { choose(i) }
                .heightIn(min = 38.dp).padding(horizontal = 3.dp, vertical = 5.dp),
                contentAlignment = Alignment.Center) {
                Text(label, color = if (active) ink.background else ink.text, fontSize = 15.sp,
                    lineHeight = 17.sp, textAlign = TextAlign.Center, fontWeight = FontWeight.SemiBold)
            }
        }
    }
}

@Composable
internal fun Caption(text: String, modifier: Modifier = Modifier, color: Color = ink.muted) {
    Text(text, modifier, fontSize = 13.sp, lineHeight = 18.sp, color = color)
}

@Composable
internal fun Heading(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier, fontWeight = FontWeight.SemiBold, fontSize = 18.sp,
        lineHeight = 23.sp, letterSpacing = (-.3).sp)
}

@Composable
internal fun Badge(text: String, color: Color) {
    Text(text, Modifier.border(1.dp, color.copy(alpha = .68f), RoundedCornerShape(5.dp))
        .padding(7.dp, 2.dp), color = color, fontWeight = FontWeight.Medium, fontSize = 12.sp, lineHeight = 16.sp)
}
