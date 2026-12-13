package org.remvia.app

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/*
 * Gestaltung wie auf dem Desktop (crates/remvia-ui/src/theme.rs) und im Web:
 * Inter, gleiche Palette für hell und dunkel, Karten mit feinem Rahmen.
 */

data class Pal(
    val bg: Color,
    val surface: Color,
    val subtle: Color,
    val border: Color,
    val text: Color,
    val muted: Color,
    val faint: Color,
    val accent: Color,
    val success: Color,
    val danger: Color,
    val warn: Color,
)

val DarkPal = Pal(
    bg = Color(0xFF111214), surface = Color(0xFF1A1C1F), subtle = Color(0xFF24272B), border = Color(0xFF2E3136),
    text = Color(0xFFECEEF0), muted = Color(0xFFA3A9B1), faint = Color(0xFF6F757E), accent = Color(0xFF5F7BFF),
    success = Color(0xFF3DD68C), danger = Color(0xFFFF6369), warn = Color(0xFFFFC53D),
)

val LightPal = Pal(
    bg = Color(0xFFF3F4F6), surface = Color(0xFFFFFFFF), subtle = Color(0xFFECEEF1), border = Color(0xFFDCDFE4),
    text = Color(0xFF1B1E22), muted = Color(0xFF5D646E), faint = Color(0xFF8C929B), accent = Color(0xFF4A67F0),
    success = Color(0xFF23935C), danger = Color(0xFFD93A40), warn = Color(0xFFA86200),
)

val LocalPal = staticCompositionLocalOf { LightPal }

val Inter = FontFamily(Font(R.font.inter_regular, FontWeight.Normal), Font(R.font.inter_semibold, FontWeight.SemiBold))

@Composable
fun RemviaTheme(content: @Composable () -> Unit) {
    val dark = isSystemInDarkTheme()
    val p = if (dark) DarkPal else LightPal
    val base = if (dark) darkColorScheme() else lightColorScheme()
    val scheme = base.copy(
        primary = p.accent, onPrimary = Color.White,
        primaryContainer = p.accent.copy(alpha = 0.16f), onPrimaryContainer = p.accent,
        secondaryContainer = p.accent.copy(alpha = 0.16f), onSecondaryContainer = p.accent,
        background = p.bg, onBackground = p.text,
        surface = p.surface, onSurface = p.text,
        surfaceVariant = p.subtle, onSurfaceVariant = p.muted,
        surfaceContainerLowest = p.surface, surfaceContainerLow = p.surface, surfaceContainer = p.surface,
        surfaceContainerHigh = p.surface, surfaceContainerHighest = p.subtle,
        outline = p.border, outlineVariant = p.border,
        error = p.danger, onError = Color.White,
    )
    val t = Typography()
    // Inter braucht keinen zusätzlichen Buchstabenabstand (Material-Standard bis 0,5 sp).
    fun TextStyle.inter(weight: FontWeight = FontWeight.Normal) = copy(fontFamily = Inter, fontWeight = weight, letterSpacing = 0.sp)
    val typo = Typography(
        displayLarge = t.displayLarge.inter(), displayMedium = t.displayMedium.inter(), displaySmall = t.displaySmall.inter(),
        headlineLarge = t.headlineLarge.inter(FontWeight.SemiBold), headlineMedium = t.headlineMedium.inter(FontWeight.SemiBold),
        headlineSmall = t.headlineSmall.inter(FontWeight.SemiBold),
        titleLarge = t.titleLarge.inter(FontWeight.SemiBold), titleMedium = t.titleMedium.inter(FontWeight.SemiBold),
        titleSmall = t.titleSmall.inter(FontWeight.SemiBold),
        bodyLarge = t.bodyLarge.inter().copy(fontSize = 15.sp), bodyMedium = t.bodyMedium.inter(), bodySmall = t.bodySmall.inter(),
        labelLarge = t.labelLarge.inter(FontWeight.SemiBold), labelMedium = t.labelMedium.inter(FontWeight.SemiBold),
        labelSmall = t.labelSmall.inter(FontWeight.SemiBold),
    )
    val shapes = Shapes(
        extraSmall = RoundedCornerShape(6.dp), small = RoundedCornerShape(8.dp), medium = RoundedCornerShape(12.dp),
        large = RoundedCornerShape(16.dp), extraLarge = RoundedCornerShape(20.dp),
    )
    CompositionLocalProvider(LocalPal provides p) {
        MaterialTheme(colorScheme = scheme, typography = typo, shapes = shapes, content = content)
    }
}

val pal: Pal @Composable get() = LocalPal.current

// ---------------------------------------------------------------- Bausteine

/** Karte: Fläche mit feinem Rahmen über die volle Breite. */
@Composable
fun RCard(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    Surface(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
        color = pal.surface,
        border = BorderStroke(1.dp, pal.border),
    ) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp), content = content)
    }
}

/** Kleine Abschnittsüberschrift in Versalien. */
@Composable
fun Section(text: String, modifier: Modifier = Modifier) {
    Text(text.uppercase(), modifier, color = pal.faint, fontFamily = Inter, fontWeight = FontWeight.SemiBold, fontSize = 11.5.sp, letterSpacing = 0.8.sp)
}

@Composable
fun Hint(text: String, modifier: Modifier = Modifier, color: Color = pal.muted) {
    Text(text, modifier, color = color, fontSize = 13.sp, lineHeight = 18.sp)
}

/** Große Ziffernfolge (ID, Kennwort, Sicherheitscode). */
@Composable
fun Digits(text: String, modifier: Modifier = Modifier, size: Int = 30) {
    Text(text, modifier, fontFamily = Inter, fontWeight = FontWeight.SemiBold, fontSize = size.sp, letterSpacing = (size * 0.06).sp, color = pal.text)
}

/** Statusplakette mit Punkt. */
@Composable
fun Pill(text: String, color: Color) {
    Row(
        Modifier.clip(RoundedCornerShape(50)).background(color.copy(alpha = 0.14f)).padding(start = 9.dp, end = 11.dp, top = 4.dp, bottom = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Box(Modifier.size(7.dp).clip(CircleShape).background(color))
        Text(text, color = color, fontFamily = Inter, fontWeight = FontWeight.SemiBold, fontSize = 12.5.sp)
    }
}

@Composable
fun Logo(size: Dp = 30.dp) {
    Image(painterResource(R.drawable.logo), contentDescription = null, modifier = Modifier.size(size))
}

/** Rundes Symbol mit Anfangsbuchstaben und optionalem Online-Punkt. */
@Composable
fun Avatar(name: String, online: Boolean? = null) {
    val colors = listOf(pal.accent, Color(0xFF12A594), Color(0xFFE5484D), Color(0xFFF76B15), Color(0xFF8E4EC6), Color(0xFF0090FF), Color(0xFF46A758))
    val c = colors[(name.fold(0) { a, ch -> a * 31 + ch.code }.mod(colors.size))]
    Box(Modifier.size(38.dp)) {
        Box(Modifier.fillMaxSize().clip(RoundedCornerShape(10.dp)).background(c.copy(alpha = 0.18f)), contentAlignment = Alignment.Center) {
            Text(name.firstOrNull { it.isLetterOrDigit() }?.uppercase() ?: "?", color = c, fontFamily = Inter, fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
        }
        if (online != null) {
            Box(
                Modifier.align(Alignment.BottomEnd).offset(3.dp, 3.dp).size(12.dp).clip(CircleShape).background(pal.surface).padding(2.dp)
                    .clip(CircleShape).background(if (online) pal.success else pal.faint),
            )
        }
    }
}

/** Listenzeile für ein Gerät. */
@Composable
fun DeviceRow(title: String, subtitle: String, online: Boolean? = null, enabled: Boolean = true, onClick: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(10.dp)).clickable(enabled = enabled, onClick = onClick).padding(vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Avatar(title, online)
        Column(Modifier.weight(1f)) {
            Text(title, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text(subtitle, color = pal.muted, fontSize = 12.5.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        SoftButton("Verbinden", enabled = enabled, onClick = onClick)
    }
}

/** Einstellungszeile: Titel und Erklärung links, Schalter rechts. */
@Composable
fun SettingRow(title: String, hint: String, value: Boolean, onChange: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth().clickable { onChange(!value) }.padding(vertical = 4.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f).padding(end = 12.dp)) {
            Text(title, fontWeight = FontWeight.SemiBold)
            if (hint.isNotEmpty()) Hint(hint)
        }
        Switch(value, onChange, colors = SwitchDefaults.colors(uncheckedTrackColor = pal.subtle, uncheckedBorderColor = pal.border))
    }
}

/** Hauptaktion über die volle Breite. */
@Composable
fun PrimaryButton(text: String, modifier: Modifier = Modifier, wide: Boolean = true, enabled: Boolean = true, onClick: () -> Unit) {
    Button(onClick, (if (wide) modifier.fillMaxWidth() else modifier).heightIn(min = 44.dp), enabled = enabled, shape = RoundedCornerShape(10.dp)) {
        Text(text, fontWeight = FontWeight.SemiBold)
    }
}

/** Zurückhaltende Aktion mit Rahmen. */
@Composable
fun SoftButton(text: String, modifier: Modifier = Modifier, enabled: Boolean = true, danger: Boolean = false, onClick: () -> Unit) {
    val fg = if (danger) pal.danger else pal.text
    val bg = if (danger) pal.danger.copy(alpha = 0.12f) else pal.subtle
    Surface(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.heightIn(min = 34.dp),
        shape = RoundedCornerShape(8.dp),
        color = bg,
        border = if (danger) null else BorderStroke(1.dp, pal.border),
    ) {
        Box(Modifier.padding(horizontal = 12.dp, vertical = 7.dp), contentAlignment = Alignment.Center) {
            Text(text, color = if (enabled) fg else fg.copy(alpha = 0.4f), fontFamily = Inter, fontWeight = FontWeight.SemiBold, fontSize = 13.5.sp)
        }
    }
}

/** Zeile mit Häkchen (erfüllt) oder Strich. */
@Composable
fun CheckLine(ok: Boolean, text: String) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Box(
            Modifier.size(20.dp).clip(CircleShape).background(if (ok) pal.success.copy(alpha = 0.18f) else pal.subtle),
            contentAlignment = Alignment.Center,
        ) {
            Text(if (ok) "✓" else "–", color = if (ok) pal.success else pal.faint, fontWeight = FontWeight.SemiBold, fontSize = 12.sp)
        }
        Text(text, color = if (ok) pal.text else pal.muted)
    }
}

/** Sprechblase im Chat. */
@Composable
fun Bubble(mine: Boolean, who: String, text: String) {
    Column(Modifier.fillMaxWidth(), horizontalAlignment = if (mine) Alignment.End else Alignment.Start) {
        Text(who, color = pal.faint, fontSize = 11.5.sp)
        val shape = if (mine) RoundedCornerShape(12.dp, 4.dp, 12.dp, 12.dp) else RoundedCornerShape(4.dp, 12.dp, 12.dp, 12.dp)
        val m = Modifier.widthIn(max = 280.dp).clip(shape)
        Box(
            if (mine) m.background(pal.accent) else m.background(pal.surface).border(1.dp, pal.border, shape),
        ) {
            Text(text, Modifier.padding(horizontal = 12.dp, vertical = 8.dp), color = if (mine) Color.White else pal.text)
        }
    }
}

@Composable
fun Divider() = HorizontalDivider(color = pal.border)
