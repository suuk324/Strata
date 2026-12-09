package com.strata.remote.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.DesktopWindows
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.strata.remote.ui.theme.LocalStrataPalette

/**
 * Formats a 9-digit device code as `123 456 789` (matching iOS `LumaTheme.formatDeviceCode`).
 */
fun formatDeviceCode(raw: String?): String {
    val digits = raw?.filter { it.isDigit() }.orEmpty()
    if (digits.length != 9) return raw?.takeIf { it.isNotBlank() } ?: "--- --- ---"
    return "${digits.substring(0, 3)} ${digits.substring(3, 6)} ${digits.substring(6, 9)}"
}

@Composable
fun StrataBrandBadge(
    size: Dp = 40.dp,
    cornerRadius: Dp = 11.dp,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier = modifier
            .size(size)
            .clip(RoundedCornerShape(cornerRadius))
            .background(
                Brush.linearGradient(
                    colors = listOf(Color(0xFF2563EB), Color(0xFF0EA5E9)),
                ),
            )
            .border(1.dp, Color.White.copy(alpha = 0.22f), RoundedCornerShape(cornerRadius)),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            imageVector = Icons.Rounded.DesktopWindows,
            contentDescription = "Strata Remote",
            tint = Color.White,
            modifier = Modifier.size(size * 0.56f),
        )
    }
}

@Composable
fun StrataCard(
    modifier: Modifier = Modifier,
    cornerRadius: Dp = 18.dp,
    borderColor: Color? = null,
    containerColor: Color? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val p = LocalStrataPalette.current
    Surface(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(cornerRadius),
        color = containerColor ?: p.card,
        border = BorderStroke(1.dp, borderColor ?: p.border),
        shadowElevation = if (p.isDark) 0.dp else 2.dp,
    ) {
        Column(content = content)
    }
}

@Composable
fun StrataGlassSurface(
    modifier: Modifier = Modifier,
    cornerRadius: Dp = 18.dp,
    tint: Color? = null,
    borderColor: Color? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val p = LocalStrataPalette.current
    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(cornerRadius),
        color = tint ?: p.glassSurface,
        border = BorderStroke(1.dp, borderColor ?: p.glassBorder),
        shadowElevation = 12.dp,
    ) {
        Column(content = content)
    }
}

@Composable
fun StrataSectionLabel(
    text: String,
    modifier: Modifier = Modifier,
) {
    val p = LocalStrataPalette.current
    Text(
        text = text,
        fontSize = 12.5.sp,
        fontWeight = FontWeight.SemiBold,
        color = p.textSecondary,
        modifier = modifier.padding(horizontal = 4.dp),
    )
}

@Composable
fun StrataSettingToggleRow(
    title: String,
    subtitle: String? = null,
    checked: Boolean,
    enabled: Boolean = true,
    darkOverlay: Boolean = false,
    onCheckedChange: (Boolean) -> Unit,
) {
    val p = LocalStrataPalette.current
    val titleColor = when {
        !enabled -> if (darkOverlay) Color.White.copy(alpha = 0.42f) else p.textSecondary.copy(alpha = 0.5f)
        darkOverlay -> Color.White
        else -> p.textPrimary
    }
    val subColor = if (darkOverlay) Color.White.copy(alpha = 0.58f) else p.textSecondary

    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(
            modifier = Modifier
                .weight(1f)
                .padding(end = 12.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                text = title,
                fontSize = 13.5.sp,
                fontWeight = FontWeight.Medium,
                color = titleColor,
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    fontSize = 11.sp,
                    color = subColor,
                    lineHeight = 15.sp,
                )
            }
        }
        Switch(
            checked = checked,
            enabled = enabled,
            onCheckedChange = onCheckedChange,
            colors = SwitchDefaults.colors(
                checkedThumbColor = Color.White,
                checkedTrackColor = p.brand,
                uncheckedThumbColor = if (darkOverlay) Color.White.copy(alpha = 0.8f) else p.textSecondary,
                uncheckedTrackColor = if (darkOverlay) Color.White.copy(alpha = 0.16f) else p.surface2,
            ),
        )
    }
}

@Composable
fun StrataStatusPill(
    label: String,
    dotColor: Color,
    backgroundColor: Color,
    textColor: Color = Color.White,
    monospace: Boolean = false,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier
            .clip(CircleShape)
            .background(backgroundColor)
            .padding(horizontal = 9.dp, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Box(
            modifier = Modifier
                .size(6.5.dp)
                .clip(CircleShape)
                .background(dotColor),
        )
        Text(
            text = label,
            fontSize = 11.sp,
            fontWeight = FontWeight.SemiBold,
            fontFamily = if (monospace) FontFamily.Monospace else FontFamily.Default,
            color = textColor,
        )
    }
}
