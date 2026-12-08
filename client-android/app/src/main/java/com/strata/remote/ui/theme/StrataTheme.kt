package com.strata.remote.ui.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp
import com.strata.remote.ThemePreference

@Immutable
data class StrataPalette(
    val isDark: Boolean,
    val canvas: Color,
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
)

private val DarkPalette = StrataPalette(
    isDark = true,
    canvas = Color(0xFF111520),
    card = Color(0xFF1A1F2E),
    surface2 = Color(0xFF212738),
    border = Color(0x28FFFFFF),
    textPrimary = Color(0xFFF3F6FC),
    textSecondary = Color(0xFF94A3B8),
    brand = Color(0xFF007AFF),
    cyan = Color(0xFF38BDF8),
    online = Color(0xFF10B981),
    warn = Color(0xFFF59E0B),
    danger = Color(0xFFEF4444),
    offlineBadge = Color(0xFF475569),
)

private val LightPalette = StrataPalette(
    isDark = false,
    canvas = Color(0xFFF5F7FB),
    card = Color(0xFFFFFFFF),
    surface2 = Color(0xFFEEF2F8),
    border = Color(0x180F172A),
    textPrimary = Color(0xFF0F172A),
    textSecondary = Color(0xFF64748B),
    brand = Color(0xFF007AFF),
    cyan = Color(0xFF0284C7),
    online = Color(0xFF059669),
    warn = Color(0xFFD97706),
    danger = Color(0xFFDC2626),
    offlineBadge = Color(0xFF94A3B8),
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
    ),
    titleLarge = TextStyle(
        fontWeight = FontWeight.SemiBold,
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

    CompositionLocalProvider(LocalStrataPalette provides palette) {
        MaterialTheme(
            colorScheme = scheme,
            typography = StrataTypography,
            content = content,
        )
    }
}
