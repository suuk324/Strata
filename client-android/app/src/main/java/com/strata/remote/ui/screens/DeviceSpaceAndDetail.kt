package com.strata.remote.ui.screens

import android.content.ClipData
import android.content.ClipboardManager
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.DeleteForever
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.LaptopMac
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material.icons.rounded.NightlightRound
import androidx.compose.material.icons.rounded.PhoneAndroid
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.PowerSettingsNew
import androidx.compose.material.icons.rounded.QrCode2
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import com.strata.remote.MergedDeviceView
import com.strata.remote.PersistedSettings
import com.strata.remote.PinPromptRequest
import com.strata.remote.QrJoinPayload
import com.strata.remote.RecoveryQrParser
import com.strata.remote.StrataSessionManager
import com.strata.remote.ui.components.QrBitmapTools
import com.strata.remote.ui.components.StrataBrandBadge
import com.strata.remote.ui.components.StrataCard
import com.strata.remote.ui.components.StrataStatusPill
import com.strata.remote.ui.components.formatDeviceCode
import com.strata.remote.ui.theme.LocalStrataPalette

@Composable
fun DeviceCardItem(
    device: MergedDeviceView,
    onConnect: () -> Unit,
    onViewOnly: () -> Unit,
    onOpenTools: () -> Unit,
    onWol: () -> Unit,
    onOpenDetail: () -> Unit,
    onKickFromGroup: (() -> Unit)?,
) {
    val p = LocalStrataPalette.current
    val isOnline = device.canConnect
    val canRemoteControl = device.canRemoteControl
    val isControllerOnly = !device.allowDirect
    val wolEligible = !isOnline && device.allowDirect && device.isDesktopHost && device.wolCapable && device.macAddr.isNotBlank()

    var menuExpanded by remember { mutableStateOf(false) }

    val statusText = when {
        isOnline && isControllerOnly -> "在线 · 仅控制端"
        isControllerOnly -> "离线 · 仅控制端"
        device.usbReachable -> "USB 直连"
        device.lanReachable -> "局域网直连"
        device.online -> "在线"
        else -> "离线"
    }
    val statusDotColor = when {
        isOnline && !isControllerOnly -> p.online
        isOnline && isControllerOnly -> p.brand
        else -> Color.White.copy(alpha = 0.50f)
    }

    val deviceIcon = when {
        device.os.contains("mac", ignoreCase = true) -> Icons.Rounded.LaptopMac
        device.os.contains("android", ignoreCase = true) || device.os.contains("ios", ignoreCase = true) -> Icons.Rounded.PhoneAndroid
        else -> Icons.Rounded.Computer
    }

    val subtitle = buildString {
        val parts = listOfNotNull(
            device.gpuName.ifBlank { null } ?: device.os.ifBlank { null },
            device.resolution.ifBlank { "高清桌面" },
        )
        append(parts.joinToString(" · "))
        if (isControllerOnly) append(" · 仅控制端")
    }

    StrataCard(
        modifier = Modifier.alpha(if (isOnline || !isControllerOnly) 1f else 0.78f),
        cornerRadius = 18.dp,
        borderColor = if (device.usbReachable || device.lanReachable) p.brand.copy(alpha = 0.34f) else p.border,
    ) {
        // Top Row: 16:9 Dark Preview + Metadata + Detail Chevron
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clickable(onClick = onOpenDetail)
                .padding(12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Box(
                modifier = Modifier
                    .width(116.dp)
                    .height(68.dp)
                    .clip(RoundedCornerShape(11.dp))
                    .background(
                        Brush.linearGradient(
                            colors = listOf(Color(0xFF1A233A), Color(0xFF0E1424)),
                        ),
                    ),
            ) {
                Icon(
                    imageVector = deviceIcon,
                    contentDescription = null,
                    tint = Color.White.copy(alpha = if (isOnline) 0.48f else 0.28f),
                    modifier = Modifier
                        .size(26.dp)
                        .align(Alignment.Center),
                )
                StrataStatusPill(
                    label = statusText,
                    dotColor = statusDotColor,
                    backgroundColor = Color.Black.copy(alpha = 0.66f),
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .padding(5.dp),
                )
            }

            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(
                    text = device.hostName.ifBlank { device.deviceId },
                    fontSize = 16.sp,
                    fontWeight = FontWeight.Bold,
                    color = p.textPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    text = subtitle,
                    fontSize = 11.5.sp,
                    color = p.textSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (device.deviceCode.isNotBlank()) {
                    Text(
                        text = "设备码 ${formatDeviceCode(device.deviceCode)}",
                        fontSize = 10.5.sp,
                        fontFamily = FontFamily.Monospace,
                        color = p.textSecondary.copy(alpha = 0.85f),
                    )
                }
            }

            Icon(
                imageVector = Icons.Rounded.ChevronRight,
                contentDescription = "设备详情",
                tint = p.textSecondary.copy(alpha = 0.65f),
                modifier = Modifier.size(18.dp),
            )
        }

        HorizontalDivider(color = p.border, modifier = Modifier.padding(horizontal = 12.dp))

        // Bottom Action Bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 9.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Button(
                onClick = onConnect,
                enabled = canRemoteControl,
                shape = RoundedCornerShape(11.dp),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 0.dp),
                modifier = Modifier
                    .weight(1f)
                    .height(38.dp),
                colors = ButtonDefaults.buttonColors(
                    containerColor = p.brand,
                    contentColor = Color.White,
                    disabledContainerColor = p.surface2,
                    disabledContentColor = p.textSecondary,
                ),
            ) {
                Icon(
                    imageVector = when {
                        canRemoteControl -> Icons.Rounded.PlayArrow
                        isControllerOnly -> Icons.Rounded.PhoneAndroid
                        else -> Icons.Rounded.NightlightRound
                    },
                    contentDescription = null,
                    modifier = Modifier.size(16.dp),
                )
                Spacer(Modifier.width(5.dp))
                Text(
                    text = when {
                        isControllerOnly -> "仅控制端 · 不可被控"
                        isOnline -> "连接桌面"
                        else -> "离线"
                    },
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }

            if (wolEligible) {
                Surface(
                    shape = RoundedCornerShape(11.dp),
                    color = p.surface2,
                    modifier = Modifier
                        .height(38.dp)
                        .clip(RoundedCornerShape(11.dp))
                        .clickable(onClick = onWol),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(Icons.Rounded.PowerSettingsNew, contentDescription = "远程开机", tint = p.warn, modifier = Modifier.size(16.dp))
                        Text("远程开机", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = p.textPrimary)
                    }
                }
            } else if (canRemoteControl && device.isDesktopHost) {
                Surface(
                    shape = RoundedCornerShape(11.dp),
                    color = p.surface2,
                    modifier = Modifier
                        .height(38.dp)
                        .clip(RoundedCornerShape(11.dp))
                        .clickable(onClick = onOpenTools),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 11.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Icon(Icons.Rounded.FolderOpen, contentDescription = "文件与终端", tint = p.textPrimary, modifier = Modifier.size(15.dp))
                        Text("文件/终端", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = p.textPrimary)
                    }
                }
            }

            Box {
                Surface(
                    shape = RoundedCornerShape(11.dp),
                    color = p.surface2,
                    modifier = Modifier
                        .size(38.dp)
                        .clip(RoundedCornerShape(11.dp))
                        .clickable { menuExpanded = true },
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Icon(Icons.Rounded.MoreHoriz, contentDescription = "更多操作", tint = p.textSecondary, modifier = Modifier.size(18.dp))
                    }
                }

                DropdownMenu(
                    expanded = menuExpanded,
                    onDismissRequest = { menuExpanded = false },
                ) {
                    if (device.allowDirect) {
                        DropdownMenuItem(
                            text = { Text("设备详情与快速入口") },
                            leadingIcon = { Icon(Icons.Rounded.Info, contentDescription = null) },
                            onClick = {
                                menuExpanded = false
                                onOpenDetail()
                            },
                        )
                        DropdownMenuItem(
                            text = { Text("仅观看模式") },
                            leadingIcon = { Icon(Icons.Rounded.Visibility, contentDescription = null) },
                            enabled = canRemoteControl,
                            onClick = {
                                menuExpanded = false
                                onViewOnly()
                            },
                        )
                        if (device.isDesktopHost) {
                            DropdownMenuItem(
                                text = { Text("文件传输 / 远程终端") },
                                leadingIcon = { Icon(Icons.Rounded.Terminal, contentDescription = null) },
                                enabled = canRemoteControl,
                                onClick = {
                                    menuExpanded = false
                                    onOpenTools()
                                },
                            )
                        }
                        if (wolEligible) {
                            DropdownMenuItem(
                                text = { Text("远程开机 (WOL)") },
                                leadingIcon = { Icon(Icons.Rounded.PowerSettingsNew, contentDescription = null) },
                                onClick = {
                                    menuExpanded = false
                                    onWol()
                                },
                            )
                        }
                    }
                    if (onKickFromGroup != null) {
                        DropdownMenuItem(
                            text = { Text("踢出此设备（吊销空间访问）", color = p.danger) },
                            leadingIcon = { Icon(Icons.Rounded.DeleteForever, contentDescription = null, tint = p.danger) },
                            onClick = {
                                menuExpanded = false
                                onKickFromGroup()
                            },
                        )
                    }
                }
            }
        }
    }
}

@Composable
fun DeviceDetailScreen(
    device: MergedDeviceView,
    onBack: () -> Unit,
    onEnterDesktop: () -> Unit,
    onViewOnly: () -> Unit,
    onOpenTools: () -> Unit,
    onWol: () -> Unit,
    onKickFromGroup: (() -> Unit)?,
) {
    val p = LocalStrataPalette.current
    val isOnline = device.canConnect
    val canRemoteControl = device.canRemoteControl
    val wolEligible = !isOnline && device.allowDirect && device.isDesktopHost && device.wolCapable && device.macAddr.isNotBlank()
    var confirmKick by remember { mutableStateOf(false) }

    BackHandler(onBack = onBack)

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(p.canvas),
    ) {
        // Top Navigation Bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            IconButton(onClick = onBack) {
                Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回", tint = p.textPrimary)
            }
            Text(
                text = device.hostName.ifBlank { device.deviceId },
                fontSize = 18.sp,
                fontWeight = FontWeight.Bold,
                color = p.textPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
        }

        Column(
            modifier = Modifier
                .weight(1f)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            // Hero 16:9 Preview Card + Centered「进入桌面 ›」CTA
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .aspectRatio(16f / 9f)
                    .clip(RoundedCornerShape(20.dp))
                    .background(
                        Brush.linearGradient(
                            colors = listOf(Color(0xFF1C2947), Color(0xFF0E1629)),
                        ),
                    ),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(14.dp),
                    verticalArrangement = Arrangement.SpaceBetween,
                ) {
                    Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                        StrataStatusPill(
                            label = when {
                                !device.allowDirect -> "仅控制端"
                                device.usbReachable -> "USB 高速直连"
                                device.lanReachable -> "局域网高速直连"
                                device.online -> "设备空间在线"
                                else -> "离线"
                            },
                            dotColor = if (isOnline) p.online else Color.White.copy(alpha = 0.45f),
                            backgroundColor = Color.Black.copy(alpha = 0.45f),
                        )
                        if (device.deviceCode.isNotBlank()) {
                            Text(
                                formatDeviceCode(device.deviceCode),
                                color = Color.White.copy(alpha = 0.78f),
                                fontSize = 11.sp,
                                fontFamily = FontFamily.Monospace,
                            )
                        }
                    }

                    Box(
                        modifier = Modifier.fillMaxWidth(),
                        contentAlignment = Alignment.Center,
                    ) {
                        Surface(
                            shape = CircleShape,
                            color = if (canRemoteControl) p.brand else Color.White.copy(alpha = 0.16f),
                            shadowElevation = 10.dp,
                            modifier = Modifier
                                .clip(CircleShape)
                                .clickable(enabled = canRemoteControl, onClick = onEnterDesktop),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 24.dp, vertical = 12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Icon(
                                    imageVector = if (canRemoteControl) Icons.Rounded.PlayArrow else Icons.Rounded.NightlightRound,
                                    contentDescription = null,
                                    tint = Color.White.copy(alpha = if (canRemoteControl) 1f else 0.7f),
                                    modifier = Modifier.size(18.dp),
                                )
                                Text(
                                    text = when {
                                        !device.allowDirect -> "仅控制端 · 不可被控"
                                        isOnline -> "进入桌面"
                                        else -> "设备离线"
                                    },
                                    color = Color.White.copy(alpha = if (canRemoteControl) 1f else 0.7f),
                                    fontSize = 15.5.sp,
                                    fontWeight = FontWeight.Bold,
                                )
                                if (canRemoteControl) {
                                    Icon(Icons.Rounded.ChevronRight, contentDescription = null, tint = Color.White, modifier = Modifier.size(16.dp))
                                }
                            }
                        }
                    }

                    Text(
                        text = if (!device.allowDirect) {
                            "仅控制端（暂不支持被远程控制）"
                        } else {
                            "${device.gpuName.ifBlank { device.os }} · ${device.resolution.ifBlank { "高清桌面" }}"
                        },
                        color = Color.White.copy(alpha = 0.88f),
                        fontSize = 12.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            // Quick Action Tiles: 文件传输 / 仅观看 / 远程终端 / 唤醒或踢出
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                DetailActionTile(
                    icon = Icons.Rounded.FolderOpen,
                    title = "文件传输",
                    tint = p.brand,
                    enabled = canRemoteControl && device.isDesktopHost,
                    modifier = Modifier.weight(1f),
                    onClick = onOpenTools,
                )
                DetailActionTile(
                    icon = Icons.Rounded.Visibility,
                    title = "仅观看",
                    tint = Color(0xFF0D9488),
                    enabled = canRemoteControl,
                    modifier = Modifier.weight(1f),
                    onClick = onViewOnly,
                )
                DetailActionTile(
                    icon = Icons.Rounded.Terminal,
                    title = "远程终端",
                    tint = Color(0xFF4F46E5),
                    enabled = canRemoteControl && device.isDesktopHost,
                    modifier = Modifier.weight(1f),
                    onClick = onOpenTools,
                )
            }

            if (wolEligible) {
                OutlinedButton(
                    onClick = onWol,
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                ) {
                    Icon(Icons.Rounded.PowerSettingsNew, contentDescription = null, tint = p.warn, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("发送局域网远程开机 (WOL)")
                }
            }

            // Hardware & Network Metadata Card
            StrataCard(cornerRadius = 18.dp) {
                Column(
                    modifier = Modifier.padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("设备硬件与网络信息", fontWeight = FontWeight.Bold, fontSize = 14.sp, color = p.textPrimary)
                    DetailMetaLine("系统平台", device.os)
                    if (!device.allowDirect) DetailMetaLine("设备角色", "仅控制端（不支持被远程控制）")
                    if (device.gpuName.isNotBlank()) DetailMetaLine("显卡架构", device.gpuName)
                    if (device.resolution.isNotBlank()) DetailMetaLine("屏幕分辨率", device.resolution)
                    if (device.lanIps.isNotEmpty()) DetailMetaLine("局域网地址", device.lanIps.joinToString(", "))
                    if (device.ipv6Addrs.isNotEmpty()) DetailMetaLine("IPv6 地址", device.ipv6Addrs.first())
                    if (device.macAddr.isNotBlank()) DetailMetaLine("网卡 MAC", device.macAddr)
                    DetailMetaLine("发现通道", device.source.wire)
                }
            }

            if (onKickFromGroup != null) {
                OutlinedButton(
                    onClick = { confirmKick = true },
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                    colors = ButtonDefaults.outlinedButtonColors(contentColor = p.danger),
                    border = BorderStroke(1.dp, p.danger.copy(alpha = 0.4f)),
                ) {
                    Icon(Icons.Rounded.DeleteForever, contentDescription = null, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("踢出此设备（吊销空间访问）")
                }
            }

            Spacer(Modifier.height(16.dp))
        }
    }

    if (confirmKick && onKickFromGroup != null) {
        AlertDialog(
            onDismissRequest = { confirmKick = false },
            containerColor = p.card,
            title = { Text("踢出 ${device.hostName}？", fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    "确认从当前设备空间移除并撤销该设备认证卡片？此操作会通知空间内成员注销信任。",
                    fontSize = 13.sp,
                    color = p.textSecondary,
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        confirmKick = false
                        onKickFromGroup()
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = p.danger),
                ) { Text("确认踢出") }
            },
            dismissButton = {
                TextButton(onClick = { confirmKick = false }) { Text("取消") }
            },
        )
    }
}

@Composable
private fun DetailActionTile(
    icon: ImageVector,
    title: String,
    tint: Color,
    enabled: Boolean,
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
) {
    val p = LocalStrataPalette.current
    Surface(
        modifier = modifier
            .alpha(if (enabled) 1f else 0.45f)
            .clip(RoundedCornerShape(14.dp))
            .clickable(enabled = enabled, onClick = onClick),
        shape = RoundedCornerShape(14.dp),
        color = p.card,
        border = BorderStroke(1.dp, p.border),
    ) {
        Column(
            modifier = Modifier.padding(vertical = 14.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(icon, contentDescription = null, tint = tint, modifier = Modifier.size(21.dp))
            Text(title, fontSize = 12.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
        }
    }
}

@Composable
private fun DetailMetaLine(label: String, value: String) {
    val p = LocalStrataPalette.current
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(label, fontSize = 12.sp, color = p.textSecondary)
        Text(
            value,
            fontSize = 12.sp,
            fontWeight = FontWeight.Medium,
            fontFamily = FontFamily.Monospace,
            color = p.textPrimary,
        )
    }
}

@Composable
fun PinPromptDialog(
    req: PinPromptRequest,
    onDismiss: () -> Unit,
    onSubmit: (String) -> Unit,
) {
    val p = LocalStrataPalette.current
    var pinInput by remember(req.device.deviceId, req.headless, req.errorMessage) { mutableStateOf("") }

    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = p.card,
        title = {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text("输入电脑端 6 位验证码", fontWeight = FontWeight.Bold, fontSize = 18.sp)
                Text(req.device.hostName, fontSize = 12.5.sp, color = p.brand, fontWeight = FontWeight.Medium)
            }
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text(
                    "在电脑端「Strata Remote」主界面查看 6 位验证码或固定访问密码，配对后下次一键秒连。",
                    fontSize = 12.5.sp,
                    color = p.textSecondary,
                )
                OutlinedTextField(
                    value = pinInput,
                    onValueChange = { pinInput = it },
                    label = { Text("6 位验证码 / 固定密码") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(12.dp),
                )
                req.errorMessage?.let { err ->
                    Text(err, fontSize = 12.sp, color = p.danger, fontWeight = FontWeight.Medium)
                }
            }
        },
        confirmButton = {
            Button(
                onClick = { onSubmit(pinInput) },
                enabled = pinInput.isNotBlank(),
                shape = RoundedCornerShape(10.dp),
            ) {
                Text("立即连接")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("取消") }
        },
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun GroupSpaceModal(
    manager: StrataSessionManager,
    settings: PersistedSettings,
    devices: List<MergedDeviceView>,
    onDismiss: () -> Unit,
    onRequestJoin: (QrJoinPayload.GroupSpace) -> Unit,
    onOpenScanner: () -> Unit,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    var pasteCode by remember { mutableStateOf("") }
    var revealCode by remember { mutableStateOf(false) }
    var showQrCard by remember { mutableStateOf(false) }
    var confirmResetKey by remember { mutableStateOf(false) }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        containerColor = p.card,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 20.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Text("我的设备空间", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
            Text(
                "同一设备空间下的电脑与手机自动完成端到端密钥认证，在家出门全自动高速直连。",
                fontSize = 13.sp,
                color = p.textSecondary,
            )

            if (settings.groupCode.isBlank()) {
                Button(
                    onClick = { manager.createNewGroupSpace() },
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                ) {
                    Icon(Icons.Rounded.Add, contentDescription = null)
                    Spacer(Modifier.width(6.dp))
                    Text("创建全新设备空间")
                }
            } else {
                Surface(
                    shape = RoundedCornerShape(16.dp),
                    color = p.surface2,
                    border = BorderStroke(1.dp, p.brand.copy(alpha = 0.35f)),
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text("设备空间恢复码", fontSize = 12.sp, color = p.textSecondary)
                            Text(
                                if (revealCode) "隐藏" else "查看",
                                color = p.brand,
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier.clickable { revealCode = !revealCode },
                            )
                        }
                        Text(
                            if (revealCode) settings.groupCode else "STRATA-GRP-••••••••••••••••••••",
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            fontSize = 14.sp,
                            color = p.cyan,
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(
                                onClick = {
                                    val cm = context.getSystemService(ClipboardManager::class.java)
                                    cm?.setPrimaryClip(ClipData.newPlainText("StrataCode", manager.buildRecoveryUri()))
                                    manager.showToast("已复制设备空间恢复链接")
                                },
                                shape = RoundedCornerShape(10.dp),
                            ) {
                                Icon(Icons.Rounded.ContentCopy, contentDescription = null, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(4.dp))
                                Text("复制恢复码", fontSize = 12.sp)
                            }
                            OutlinedButton(
                                onClick = { showQrCard = !showQrCard },
                                shape = RoundedCornerShape(10.dp),
                            ) {
                                Icon(Icons.Rounded.QrCode2, contentDescription = null, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(4.dp))
                                Text(if (showQrCard) "收起二维码" else "展示二维码", fontSize = 12.sp)
                            }
                        }
                        if (showQrCard) {
                            val bmp = remember(settings.groupCode, settings.workerUrl) {
                                QrBitmapTools.generate(manager.buildRecoveryUri(), 480)
                            }
                            bmp?.let {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(top = 6.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Image(
                                        bitmap = it.asImageBitmap(),
                                        contentDescription = "设备空间二维码",
                                        modifier = Modifier
                                            .size(185.dp)
                                            .clip(RoundedCornerShape(12.dp)),
                                    )
                                }
                            }
                        }
                    }
                }

                // Space Members List
                val groupMembers = devices.filter { it.source.hasGroup }
                Text("空间成员（${groupMembers.size} 台）", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
                if (groupMembers.isEmpty()) {
                    Text(
                        "暂未同步到其他设备名片，请保持至少一台电脑同时在线。",
                        fontSize = 12.sp,
                        color = p.textSecondary,
                    )
                } else {
                    groupMembers.forEach { dev ->
                        Surface(
                            shape = RoundedCornerShape(12.dp),
                            color = p.surface2,
                        ) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(horizontal = 12.dp, vertical = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(8.dp)
                                        .clip(CircleShape)
                                        .background(if (dev.online) p.online else p.offlineBadge),
                                )
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        dev.hostName.ifBlank { dev.deviceId },
                                        fontSize = 13.5.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = p.textPrimary,
                                    )
                                    Text(
                                        "${dev.os} · ${if (dev.online) "在线" else "离线"}",
                                        fontSize = 11.sp,
                                        color = p.textSecondary,
                                    )
                                }
                                if (dev.deviceId == settings.localDeviceId) {
                                    Text("本机", fontSize = 11.5.sp, color = p.textSecondary)
                                } else {
                                    TextButton(
                                        onClick = { manager.removeGroupCard(dev.deviceId) },
                                        colors = ButtonDefaults.textButtonColors(contentColor = p.danger),
                                    ) {
                                        Text("踢出", fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                                    }
                                }
                            }
                        }
                    }
                }
            }

            HorizontalDivider(color = p.border)

            Text("扫码或粘贴同步码加入 / 切换空间", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
            OutlinedTextField(
                value = pasteCode,
                onValueChange = { pasteCode = it },
                label = { Text("输入空间恢复码、导出 JSON 或配对链接") },
                placeholder = { Text("STRATA-GRP-... 或 {\"code\":\"...\"}") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedButton(
                    onClick = onOpenScanner,
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Icon(Icons.Rounded.QrCodeScanner, contentDescription = null, modifier = Modifier.size(18.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("扫码入组")
                }
                Button(
                    onClick = {
                        val parsed = RecoveryQrParser.parse(pasteCode)
                        if (parsed is QrJoinPayload.GroupSpace) {
                            onDismiss()
                            onRequestJoin(parsed)
                        } else if (manager.validateGroupCode(pasteCode)) {
                            onDismiss()
                            onRequestJoin(QrJoinPayload.GroupSpace(pasteCode.trim(), null, null))
                        } else {
                            manager.showToast("同步码或恢复信息格式无效")
                        }
                    },
                    enabled = pasteCode.isNotBlank(),
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Text("立即加入")
                }
            }

            HorizontalDivider(color = p.border)

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                TextButton(
                    onClick = { confirmResetKey = true },
                    colors = ButtonDefaults.textButtonColors(contentColor = p.warn),
                ) {
                    Text("重置本机密钥")
                }
                if (settings.groupCode.isNotBlank()) {
                    TextButton(
                        onClick = {
                            manager.leaveGroupSpace()
                            onDismiss()
                        },
                        colors = ButtonDefaults.textButtonColors(contentColor = p.danger),
                    ) {
                        Text("退出当前空间")
                    }
                }
            }
            Spacer(Modifier.height(16.dp))
        }
    }

    if (confirmResetKey) {
        AlertDialog(
            onDismissRequest = { confirmResetKey = false },
            containerColor = p.card,
            title = { Text("重置本机密钥？", fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    "将生成全新的本机 Ed25519 身份密钥；如在已配对设备空间内，其他设备将重新识别为新终端。",
                    fontSize = 13.sp,
                    color = p.textSecondary,
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        confirmResetKey = false
                        manager.resetIdentityKey()
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = p.danger),
                ) { Text("确认重置") }
            },
            dismissButton = {
                TextButton(onClick = { confirmResetKey = false }) { Text("取消") }
            },
        )
    }
}

@Composable
fun OnboardingDialog(
    onScanNow: () -> Unit,
    onFinish: () -> Unit,
) {
    val p = LocalStrataPalette.current
    Dialog(onDismissRequest = onFinish) {
        Surface(
            shape = RoundedCornerShape(24.dp),
            color = p.card,
            border = BorderStroke(1.dp, p.border),
        ) {
            Column(
                modifier = Modifier.padding(22.dp),
                verticalArrangement = Arrangement.spacedBy(16.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                StrataBrandBadge(size = 70.dp, cornerRadius = 18.dp)
                Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("欢迎使用 Strata 远程", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
                    Text(
                        "把你的 Windows 电脑装进手机与平板，120Hz 超清低延迟直连",
                        fontSize = 12.5.sp,
                        color = p.textSecondary,
                        textAlign = TextAlign.Center,
                    )
                }
                Surface(
                    shape = RoundedCornerShape(16.dp),
                    color = p.surface2,
                    border = BorderStroke(1.dp, p.border),
                ) {
                    Column(
                        modifier = Modifier.padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        OnboardingStep(
                            num = "1",
                            title = "电脑打开「Strata Remote」",
                            desc = "自动就绪局域网、USB 共享与外网加密直连，零月费无限制",
                        )
                        OnboardingStep(
                            num = "2",
                            title = "扫码 1 秒安全绑定",
                            desc = "自动同步设备空间、安全公钥指纹与 240Hz 硬件指针体验",
                        )
                    }
                }
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Button(
                        onClick = onScanNow,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(14.dp),
                    ) {
                        Icon(Icons.Rounded.QrCodeScanner, contentDescription = null, modifier = Modifier.size(18.dp))
                        Spacer(Modifier.width(6.dp))
                        Text("立即扫码连接电脑", fontWeight = FontWeight.SemiBold)
                    }
                    TextButton(
                        onClick = onFinish,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Text("先进入首页看看", color = p.textSecondary)
                    }
                }
            }
        }
    }
}

@Composable
private fun OnboardingStep(num: String, title: String, desc: String) {
    val p = LocalStrataPalette.current
    Row(
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.Top,
    ) {
        Box(
            modifier = Modifier
                .size(24.dp)
                .clip(CircleShape)
                .background(p.brand),
            contentAlignment = Alignment.Center,
        ) {
            Text(num, color = Color.White, fontWeight = FontWeight.Bold, fontSize = 12.sp)
        }
        Column {
            Text(title, fontWeight = FontWeight.SemiBold, fontSize = 13.5.sp, color = p.textPrimary)
            Text(desc, fontSize = 12.sp, color = p.textSecondary)
        }
    }
}
