package com.strata.remote.ui.theme

import android.app.Activity
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp
import androidx.core.view.WindowCompat
import com.strata.remote.ThemePreference

@Immutable
data class StrataPalette(
    val isDark: Boolean,
    val canvas: Color,
    val sidebar: Color,
    val card: Color,
    val surface2: Color,
    val border: Color,
    val textPrimary: Color,
    val textSecondary: Color,
    val brand: Color,
    val cyan: Color,
    val online: Color,
    val warn: Color,
    val danger: Color,
    val offlineBadge: Color,
    val glassSurface: Color,
    val glassCard: Color,
    val glassBorder: Color,
)

private val DarkPalette = StrataPalette(
    isDark = true,
    canvas = Color(0xFF111520),
    sidebar = Color(0xFF151926),
    card = Color(0xFF1A1F2E),
    surface2 = Color(0xFF212738),
    border = Color(0x14FFFFFF),
    textPrimary = Color(0xFFF3F6FC),
    textSecondary = Color(0xFF94A3B8),
    brand = Color(0xFF2563EB),
    cyan = Color(0xFF38BDF8),
    online = Color(0xFF10B981),
    warn = Color(0xFFF59E0B),
    danger = Color(0xFFEF4444),
    offlineBadge = Color(0xFF475569),
    glassSurface = Color(0xD9121622),
    glassCard = Color(0x1EFFFFFF),
    glassBorder = Color(0x26FFFFFF),
)

private val LightPalette = StrataPalette(
    isDark = false,
    canvas = Color(0xFFF5F7FB),
    sidebar = Color(0xFFFFFFFF),
    card = Color(0xFFFFFFFF),
    surface2 = Color(0xFFF7F9FC),
    border = Color(0xFFE5EAF2),
    textPrimary = Color(0xFF0F172A),
    textSecondary = Color(0xFF64748B),
    brand = Color(0xFF2563EB),
    cyan = Color(0xFF0284C7),
    online = Color(0xFF10B981),
    warn = Color(0xFFF59E0B),
    danger = Color(0xFFEF4444),
    offlineBadge = Color(0xFF94A3B8),
    glassSurface = Color(0xD9121622),
    glassCard = Color(0x1EFFFFFF),
    glassBorder = Color(0x26FFFFFF),
)

val LocalStrataPalette = staticCompositionLocalOf { DarkPalette }

private val DarkColorScheme = darkColorScheme(
    primary = DarkPalette.brand,
    onPrimary = Color.White,
    secondary = DarkPalette.cyan,
    onSecondary = Color(0xFF082F49),
    background = DarkPalette.canvas,
    onBackground = DarkPalette.textPrimary,
    surface = DarkPalette.card,
    onSurface = DarkPalette.textPrimary,
    surfaceVariant = DarkPalette.surface2,
    onSurfaceVariant = DarkPalette.textSecondary,
    outline = DarkPalette.border,
    error = DarkPalette.danger,
)

private val LightColorScheme = lightColorScheme(
    primary = LightPalette.brand,
    onPrimary = Color.White,
    secondary = LightPalette.cyan,
    onSecondary = Color.White,
    background = LightPalette.canvas,
    onBackground = LightPalette.textPrimary,
    surface = LightPalette.card,
    onSurface = LightPalette.textPrimary,
    surfaceVariant = LightPalette.surface2,
    onSurfaceVariant = LightPalette.textSecondary,
    outline = LightPalette.border,
    error = LightPalette.danger,
)

private val StrataTypography = Typography(
    headlineSmall = TextStyle(
        fontWeight = FontWeight.Bold,
        fontSize = 22.sp,
        lineHeight = 28.sp,
        letterSpacing = (-0.2).sp,
    ),
    titleLarge = TextStyle(
        fontWeight = FontWeight.Bold,
        fontSize = 18.sp,
        lineHeight = 24.sp,
    ),
    titleMedium = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 15.sp,
        lineHeight = 20.sp,
    ),
    bodyMedium = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 14.sp,
        lineHeight = 20.sp,
    ),
    labelMedium = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 12.sp,
        lineHeight = 16.sp,
    ),
    bodySmall = TextStyle(
        fontFamily = FontFamily.Default,
        fontSize = 12.sp,
        lineHeight = 16.sp,
    ),
)

@Composable
fun StrataTheme(
    preference: ThemePreference,
    content: @Composable () -> Unit,
) {
    val isDark = when (preference) {
        ThemePreference.SYSTEM -> isSystemInDarkTheme()
        ThemePreference.DARK -> true
        ThemePreference.LIGHT -> false
    }
    val palette = if (isDark) DarkPalette else LightPalette
    val scheme = if (isDark) DarkColorScheme else LightColorScheme

    val view = LocalView.current
    if (!view.isInEditMode) {
        SideEffect {
            val window = (view.context as? Activity)?.window
            if (window != null) {
                val ctrl = WindowCompat.getInsetsController(window, view)
                ctrl.isAppearanceLightStatusBars = !isDark
                ctrl.isAppearanceLightNavigationBars = !isDark
            }
        }
    }

    CompositionLocalProvider(LocalStrataPalette provides palette) {
        MaterialTheme(
            colorScheme = scheme,
            typography = StrataTypography,
            content = content,
        )
    }
}
