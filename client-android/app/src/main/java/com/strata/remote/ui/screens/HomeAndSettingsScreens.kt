package com.strata.remote.ui.screens

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.provider.Settings
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ScreenShare
import androidx.compose.material.icons.automirrored.rounded.StopScreenShare
import androidx.compose.material.icons.rounded.AccessibilityNew
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.DeleteForever
import androidx.compose.material.icons.rounded.Devices
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Info
import androidx.compose.material.icons.rounded.LaptopMac
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material.icons.rounded.NetworkCheck
import androidx.compose.material.icons.rounded.PhoneAndroid
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.PowerSettingsNew
import androidx.compose.material.icons.rounded.QrCode2
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Security
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.SupportAgent
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.Usb
import androidx.compose.material.icons.rounded.Warning
import androidx.compose.material.icons.rounded.Wifi
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationRail
import androidx.compose.material3.NavigationRailItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import com.strata.remote.AspectScaleMode
import com.strata.remote.AssistCaptureService
import com.strata.remote.BuildConfig
import com.strata.remote.DeviceSource
import com.strata.remote.LegacyLanAssistPeer
import com.strata.remote.MergedDeviceView
import com.strata.remote.PersistedSettings
import com.strata.remote.QrJoinPayload
import com.strata.remote.RecoveryQrParser
import com.strata.remote.StrataProtocolConstants
import com.strata.remote.StrataSessionManager
import com.strata.remote.ThemePreference
import com.strata.remote.TouchControlMode
import com.strata.remote.V5DiagReport
import com.strata.remote.ui.components.QrBitmapTools
import com.strata.remote.ui.components.QrScannerDialog
import com.strata.remote.ui.theme.LocalStrataPalette
import org.json.JSONObject

enum class MainTab(val title: String, val icon: ImageVector) {
    DEVICES("我的设备", Icons.Rounded.Devices),
    ASSIST("远程协助", Icons.Rounded.SupportAgent),
    SETTINGS("设置", Icons.Rounded.Settings),
}

@Composable
fun MainAppScaffold(
    manager: StrataSessionManager,
    onRequestStartAssistCapture: () -> Unit,
) {
    val p = LocalStrataPalette.current
    val settings by manager.settings.collectAsState()
    var activeTab by remember { mutableStateOf(MainTab.DEVICES) }

    var showSpaceSheet by remember { mutableStateOf(false) }
    var showQrScanner by remember { mutableStateOf(false) }
    var qrAssistCallback by remember { mutableStateOf<((QrJoinPayload) -> Unit)?>(null) }
    var conflictJoinRequest by remember { mutableStateOf<QrJoinPayload.GroupSpace?>(null) }
    var detailDevice by remember { mutableStateOf<MergedDeviceView?>(null) }
    var showOnboarding by remember(settings.onboardingSeen) {
        mutableStateOf(!settings.onboardingSeen)
    }

    fun handleGroupJoinRequest(req: QrJoinPayload.GroupSpace) {
        if (settings.groupCode.isNotBlank() && settings.groupCode != req.code) {
            conflictJoinRequest = req
        } else {
            manager.joinGroupSpace(req.code, req.workerUrl, req.mqttUrl, mergeDevices = false)
        }
    }

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .background(p.canvas)
            .windowInsetsPadding(WindowInsets.safeDrawing),
    ) {
        val useRail = maxWidth >= 640.dp
        if (useRail) {
            Row(modifier = Modifier.fillMaxSize()) {
                NavigationRail(
                    containerColor = p.card,
                    contentColor = p.textPrimary,
                ) {
                    Spacer(Modifier.height(16.dp))
                    MainTab.entries.forEach { tab ->
                        NavigationRailItem(
                            selected = activeTab == tab,
                            onClick = { activeTab = tab },
                            icon = { Icon(tab.icon, contentDescription = tab.title) },
                            label = { Text(tab.title, fontSize = 11.sp) },
                        )
                    }
                }
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight(),
                ) {
                    TabBody(
                        tab = activeTab,
                        manager = manager,
                        onOpenSpaceSheet = { showSpaceSheet = true },
                        onOpenScanner = { onResult ->
                            qrAssistCallback = onResult
                            showQrScanner = true
                        },
                        onInspectDevice = { detailDevice = it },
                        onHandleGroupJoin = ::handleGroupJoinRequest,
                        onRequestStartAssistCapture = onRequestStartAssistCapture,
                        onReopenOnboarding = { showOnboarding = true },
                    )
                }
            }
        } else {
            Scaffold(
                containerColor = p.canvas,
                bottomBar = {
                    NavigationBar(
                        containerColor = p.card,
                        tonalElevation = 0.dp,
                    ) {
                        MainTab.entries.forEach { tab ->
                            NavigationBarItem(
                                selected = activeTab == tab,
                                onClick = { activeTab = tab },
                                icon = { Icon(tab.icon, contentDescription = tab.title) },
                                label = { Text(tab.title, fontSize = 11.sp) },
                            )
                        }
                    }
                },
            ) { innerPadding ->
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(innerPadding),
                ) {
                    TabBody(
                        tab = activeTab,
                        manager = manager,
                        onOpenSpaceSheet = { showSpaceSheet = true },
                        onOpenScanner = { onResult ->
                            qrAssistCallback = onResult
                            showQrScanner = true
                        },
                        onInspectDevice = { detailDevice = it },
                        onHandleGroupJoin = ::handleGroupJoinRequest,
                        onRequestStartAssistCapture = onRequestStartAssistCapture,
                        onReopenOnboarding = { showOnboarding = true },
                    )
                }
            }
        }
    }

    if (showSpaceSheet) {
        GroupSpaceModal(
            manager = manager,
            settings = settings,
            onDismiss = { showSpaceSheet = false },
            onRequestJoin = { req -> handleGroupJoinRequest(req) },
            onOpenScanner = {
                showSpaceSheet = false
                qrAssistCallback = { parsed ->
                    when (parsed) {
                        is QrJoinPayload.GroupSpace -> handleGroupJoinRequest(parsed)
                        is QrJoinPayload.TemporaryHostAssist ->
                            manager.showToast("此为一次性远程协助码，不会加入设备空间；请在首页或「远程协助」扫码使用")
                        else -> manager.showToast("该二维码不是设备空间同步码")
                    }
                }
                showQrScanner = true
            },
        )
    }

    if (showQrScanner) {
        QrScannerDialog(
            onDismiss = {
                showQrScanner = false
                qrAssistCallback = null
            },
            onCodeScanned = { raw ->
                showQrScanner = false
                val parsed = RecoveryQrParser.parse(raw)
                val cb = qrAssistCallback
                qrAssistCallback = null
                if (parsed == null) {
                    manager.showToast("未识别到有效 Strata 码")
                } else if (cb != null) {
                    cb(parsed)
                } else {
                    when (parsed) {
                        is QrJoinPayload.GroupSpace -> handleGroupJoinRequest(parsed)
                        is QrJoinPayload.TemporaryHostAssist -> manager.connectTemporaryAssistQr(parsed)
                        is QrJoinPayload.AssistCode -> manager.connectPinAssist(parsed.code, parsed.pin)
                        is QrJoinPayload.LegacyAndroidAssist ->
                            manager.connectLegacyAndroidAssist(parsed.host, parsed.port, parsed.fp, parsed.pin)
                    }
                }
            },
        )
    }

    conflictJoinRequest?.let { req ->
        AlertDialog(
            onDismissRequest = { conflictJoinRequest = null },
            containerColor = p.card,
            title = { Text("当前已在其他设备空间", fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    "您当前已加入一个设备空间。\n\n• 选择「合并保留配置」将在保持现有网络偏好下加入新空间；\n• 选择「切换新空间」将完全切换到新同步码空间。",
                    fontSize = 13.sp,
                    color = p.textSecondary,
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        conflictJoinRequest = null
                        manager.joinGroupSpace(req.code, req.workerUrl, req.mqttUrl, mergeDevices = true)
                    },
                ) {
                    Text("合并加入")
                }
            },
            dismissButton = {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    TextButton(onClick = { conflictJoinRequest = null }) {
                        Text("取消")
                    }
                    OutlinedButton(
                        onClick = {
                            conflictJoinRequest = null
                            manager.joinGroupSpace(req.code, req.workerUrl, req.mqttUrl, mergeDevices = false)
                        },
                    ) {
                        Text("完全切换")
                    }
                }
            },
        )
    }

    detailDevice?.let { dev ->
        DeviceDetailDialog(
            device = dev,
            onDismiss = { detailDevice = null },
            onConnect = {
                detailDevice = null
                manager.connectGroupDevice(dev, headless = false)
            },
            onHeadless = {
                detailDevice = null
                manager.connectGroupDevice(dev, headless = true)
            },
            onWol = { manager.sendWol(dev) },
            onRemoveCard = {
                manager.removeGroupCard(dev.deviceId)
                detailDevice = null
            },
        )
    }

    if (showOnboarding) {
        OnboardingDialog(
            onFinish = {
                showOnboarding = false
                manager.updateSettings({ it.copy(onboardingSeen = true) })
            },
        )
    }
}

@Composable
private fun TabBody(
    tab: MainTab,
    manager: StrataSessionManager,
    onOpenSpaceSheet: () -> Unit,
    onOpenScanner: (((QrJoinPayload) -> Unit)?) -> Unit,
    onInspectDevice: (MergedDeviceView) -> Unit,
    onHandleGroupJoin: (QrJoinPayload.GroupSpace) -> Unit,
    onRequestStartAssistCapture: () -> Unit,
    onReopenOnboarding: () -> Unit,
) {
    when (tab) {
        MainTab.DEVICES -> DevicesHomeTab(
            manager = manager,
            onOpenSpaceSheet = onOpenSpaceSheet,
            onScanJoin = {
                onOpenScanner { parsed ->
                    if (parsed is QrJoinPayload.GroupSpace) {
                        onHandleGroupJoin(parsed)
                    } else {
                        manager.showToast("请扫描设备空间同步二维码")
                    }
                }
            },
            onInspectDevice = onInspectDevice,
        )
        MainTab.ASSIST -> RemoteAssistTab(
            manager = manager,
            onRequestStartAssistCapture = onRequestStartAssistCapture,
            onScanAssist = { onDecoded -> onOpenScanner(onDecoded) },
        )
        MainTab.SETTINGS -> SettingsTab(
            manager = manager,
            onReopenOnboarding = onReopenOnboarding,
        )
    }
}

@Composable
private fun DevicesHomeTab(
    manager: StrataSessionManager,
    onOpenSpaceSheet: () -> Unit,
    onScanJoin: () -> Unit,
    onInspectDevice: (MergedDeviceView) -> Unit,
) {
    val p = LocalStrataPalette.current
    val devices by manager.devices.collectAsState()
    val settings by manager.settings.collectAsState()

    Column(modifier = Modifier.fillMaxSize()) {
        // Header Bar — completely free of geek jargon!
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 18.dp, vertical = 14.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column {
                Text(
                    "Strata 远程",
                    fontSize = 24.sp,
                    fontWeight = FontWeight.Bold,
                    color = p.textPrimary,
                )
                val spaceSummary = if (settings.groupCode.isNotBlank()) {
                    "我的设备空间 · 共 ${devices.size} 台设备"
                } else {
                    "离线局域网与 USB 设备自动发现"
                }
                Text(spaceSummary, fontSize = 12.sp, color = p.textSecondary)
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = p.surface2,
                    modifier = Modifier
                        .clip(RoundedCornerShape(12.dp))
                        .clickable(onClick = onScanJoin),
                ) {
                    Icon(
                        Icons.Rounded.QrCodeScanner,
                        contentDescription = "扫码入组",
                        tint = p.brand,
                        modifier = Modifier.padding(10.dp).size(20.dp),
                    )
                }
                Button(
                    onClick = onOpenSpaceSheet,
                    shape = RoundedCornerShape(12.dp),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 10.dp),
                ) {
                    Icon(
                        if (settings.groupCode.isBlank()) Icons.Rounded.Add else Icons.Rounded.Devices,
                        contentDescription = null,
                        modifier = Modifier.size(18.dp),
                    )
                    Spacer(Modifier.width(6.dp))
                    Text(if (settings.groupCode.isBlank()) "设备空间" else "空间管理", fontSize = 13.sp)
                }
            }
        }

        BoxWithConstraints(modifier = Modifier.weight(1f).fillMaxWidth()) {
            val cols = when {
                maxWidth >= 960.dp -> 3
                maxWidth >= 600.dp -> 2
                else -> 1
            }

            if (devices.isEmpty()) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(24.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Surface(
                        shape = RoundedCornerShape(22.dp),
                        color = p.card,
                        border = BorderStroke(1.dp, p.border),
                        modifier = Modifier.fillMaxWidth(if (cols > 1) 0.7f else 1f),
                    ) {
                        Column(
                            modifier = Modifier.padding(24.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Icon(
                                Icons.Rounded.Wifi,
                                contentDescription = null,
                                tint = p.cyan,
                                modifier = Modifier.size(44.dp),
                            )
                            Text(
                                "正在寻找同局域网或设备空间主机",
                                fontWeight = FontWeight.SemiBold,
                                fontSize = 16.sp,
                                color = p.textPrimary,
                            )
                            Text(
                                "• 确保电脑已开启 Strata 桌面端并与手机在同一 Wi-Fi 或 USB 共享网络\n• 或点击右上角「设备空间」扫码 / 粘贴 16 位同步码跨网段连接",
                                fontSize = 13.sp,
                                color = p.textSecondary,
                                lineHeight = 20.sp,
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                                OutlinedButton(onClick = onScanJoin, shape = RoundedCornerShape(12.dp)) {
                                    Text("扫码加入")
                                }
                                Button(onClick = onOpenSpaceSheet, shape = RoundedCornerShape(12.dp)) {
                                    Text("创建或管理空间")
                                }
                            }
                        }
                    }
                }
            } else {
                LazyVerticalGrid(
                    columns = GridCells.Fixed(cols),
                    contentPadding = PaddingValues(start = 16.dp, end = 16.dp, bottom = 20.dp),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    items(devices, key = { it.deviceId }) { dev ->
                        DeviceCardItem(
                            device = dev,
                            onConnect = { manager.connectGroupDevice(dev, headless = false) },
                            onOpenTools = { manager.connectGroupDevice(dev, headless = true) },
                            onWol = { manager.sendWol(dev) },
                            onMore = { onInspectDevice(dev) },
                        )
                    }
                    item(span = { GridItemSpan(cols) }) {
                        Spacer(Modifier.height(12.dp))
                    }
                }
            }
        }
    }
}

@Composable
private fun DeviceCardItem(
    device: MergedDeviceView,
    onConnect: () -> Unit,
    onOpenTools: () -> Unit,
    onWol: () -> Unit,
    onMore: () -> Unit,
) {
    val p = LocalStrataPalette.current
    val connectable = device.canConnect
    val controllable = device.canRemoteControl
    val isControllerOnly = !device.allowDirect
    val cardAlpha = if (connectable) 1f else 0.72f

    Surface(
        modifier = Modifier
            .fillMaxWidth()
            .alpha(cardAlpha),
        shape = RoundedCornerShape(20.dp),
        color = p.card,
        border = BorderStroke(
            width = 1.dp,
            color = if (device.usbReachable || device.lanReachable) p.brand.copy(alpha = 0.35f) else p.border,
        ),
        shadowElevation = if (p.isDark) 0.dp else 2.dp,
    ) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.Top,
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(
                        modifier = Modifier
                            .size(44.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .background(if (connectable) p.brand.copy(alpha = 0.14f) else p.surface2),
                        contentAlignment = Alignment.Center,
                    ) {
                        val icon = when {
                            device.os.contains("mac", ignoreCase = true) -> Icons.Rounded.LaptopMac
                            device.os.contains("android", ignoreCase = true) -> Icons.Rounded.PhoneAndroid
                            else -> Icons.Rounded.Computer
                        }
                        Icon(
                            icon,
                            contentDescription = null,
                            tint = if (connectable) p.brand else p.textSecondary,
                            modifier = Modifier.size(24.dp),
                        )
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = device.hostName.ifBlank { device.deviceId },
                            fontWeight = FontWeight.SemiBold,
                            fontSize = 16.sp,
                            color = p.textPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        val spec = listOfNotNull(
                            device.os.ifBlank { null },
                            device.gpuName.ifBlank { null },
                            device.resolution.ifBlank { null },
                        ).joinToString(" · ")
                        Text(
                            text = spec.ifEmpty { "等待同步硬件摘要" },
                            fontSize = 12.sp,
                            color = p.textSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                IconButton(onClick = onMore, modifier = Modifier.size(32.dp)) {
                    Icon(Icons.Rounded.MoreHoriz, contentDescription = "设备详情", tint = p.textSecondary)
                }
            }

            // Status / Route badges (zero jargon)
            Row(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                val badgeColor = when {
                    isControllerOnly && connectable -> p.brand
                    isControllerOnly -> p.offlineBadge
                    device.usbReachable -> p.online
                    device.lanReachable -> p.brand
                    device.online -> p.cyan
                    else -> p.offlineBadge
                }
                val badgeText = if (isControllerOnly) {
                    if (connectable) "在线 · 仅控制端" else "离线 · 仅控制端"
                } else {
                    device.routeBadgeLabel ?: "离线"
                }
                Surface(
                    shape = RoundedCornerShape(8.dp),
                    color = badgeColor.copy(alpha = 0.15f),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        if (device.usbReachable) {
                            Icon(Icons.Rounded.Usb, contentDescription = null, tint = badgeColor, modifier = Modifier.size(13.dp))
                        } else {
                            Box(modifier = Modifier.size(7.dp).clip(CircleShape).background(badgeColor))
                        }
                        Text(badgeText, color = badgeColor, fontSize = 11.sp, fontWeight = FontWeight.Medium)
                    }
                }
                if (device.source == DeviceSource.GROUP_AND_LAN) {
                    Surface(shape = RoundedCornerShape(8.dp), color = p.surface2) {
                        Text(
                            "双通道就绪",
                            color = p.textSecondary,
                            fontSize = 11.sp,
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                        )
                    }
                }
            }

            // Primary action bar
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Button(
                    onClick = onConnect,
                    enabled = controllable,
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier.weight(1f),
                    colors = ButtonDefaults.buttonColors(
                        containerColor = p.brand,
                        disabledContainerColor = p.surface2,
                        disabledContentColor = p.textSecondary,
                    ),
                ) {
                    if (controllable) {
                        Icon(Icons.Rounded.PlayArrow, contentDescription = null, modifier = Modifier.size(18.dp))
                        Spacer(Modifier.width(4.dp))
                    }
                    Text(
                        when {
                            isControllerOnly -> "仅控制端 · 不可被控"
                            connectable -> "连接屏幕"
                            else -> "离线"
                        },
                        fontWeight = FontWeight.SemiBold,
                        fontSize = 13.sp,
                    )
                }

                if (controllable && device.isDesktopHost) {
                    OutlinedButton(
                        onClick = onOpenTools,
                        shape = RoundedCornerShape(12.dp),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    ) {
                        Icon(Icons.Rounded.FolderOpen, contentDescription = "文件与终端", modifier = Modifier.size(17.dp))
                        Spacer(Modifier.width(4.dp))
                        Text("文件/终端", fontSize = 12.sp)
                    }
                }

                // Strictly conditional WOL — only offline Windows/Desktop + wired MAC + reachable LAN IP!
                if (!connectable && device.allowDirect && device.isDesktopHost && device.wolCapable && device.macAddr.isNotBlank()) {
                    OutlinedButton(
                        onClick = onWol,
                        shape = RoundedCornerShape(12.dp),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 8.dp),
                    ) {
                        Icon(Icons.Rounded.PowerSettingsNew, contentDescription = "远程开机", tint = p.warn, modifier = Modifier.size(17.dp))
                        Spacer(Modifier.width(4.dp))
                        Text("唤醒", fontSize = 12.sp)
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun GroupSpaceModal(
    manager: StrataSessionManager,
    settings: PersistedSettings,
    onDismiss: () -> Unit,
    onRequestJoin: (QrJoinPayload.GroupSpace) -> Unit,
    onOpenScanner: () -> Unit,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    var pasteCode by remember { mutableStateOf("") }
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
                "同一设备空间下的所有电脑与手机自动完成端到端密钥认证，无需登录账号、无需记密码，随时一键直连。",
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
                    Text("创建新的设备空间")
                }
            } else {
                Surface(
                    shape = RoundedCornerShape(16.dp),
                    color = p.surface2,
                    border = BorderStroke(1.dp, p.brand.copy(alpha = 0.35f)),
                ) {
                    Column(
                        modifier = Modifier.fillMaxWidth().padding(14.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text("当前同步码（请妥善保管）", fontSize = 12.sp, color = p.textSecondary)
                        Text(
                            settings.groupCode,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            fontSize = 17.sp,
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
                                    modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Image(
                                        bitmap = it.asImageBitmap(),
                                        contentDescription = "设备空间二维码",
                                        modifier = Modifier.size(190.dp).clip(RoundedCornerShape(12.dp)),
                                    )
                                }
                            }
                        }
                    }
                }
            }

            HorizontalDivider(color = p.border)

            Text("扫码或输入同步码加入现有空间", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
            OutlinedTextField(
                value = pasteCode,
                onValueChange = { pasteCode = it },
                label = { Text("输入空间恢复码、导出 JSON 或恢复链接") },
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
                    Text("摄像头扫码")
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
            text = { Text("将生成全新的本机 Ed25519 身份密钥；如在已配对设备空间内，其他设备将重新识别为新终端。", fontSize = 13.sp, color = p.textSecondary) },
            confirmButton = {
                Button(
                    onClick = {
                        confirmResetKey = false
                        manager.resetIdentityKey()
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = p.danger),
                ) {
                    Text("确认重置")
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmResetKey = false }) { Text("取消") }
            },
        )
    }
}

@Composable
private fun DeviceDetailDialog(
    device: MergedDeviceView,
    onDismiss: () -> Unit,
    onConnect: () -> Unit,
    onHeadless: () -> Unit,
    onWol: () -> Unit,
    onRemoveCard: () -> Unit,
) {
    val p = LocalStrataPalette.current
    var confirmKick by remember { mutableStateOf(false) }

    Dialog(onDismissRequest = onDismiss) {
        Surface(
            shape = RoundedCornerShape(22.dp),
            color = p.card,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Column(
                modifier = Modifier.padding(20.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        device.hostName.ifBlank { device.deviceId },
                        fontWeight = FontWeight.Bold,
                        fontSize = 18.sp,
                        color = p.textPrimary,
                    )
                    IconButton(onClick = onDismiss) {
                        Icon(Icons.Rounded.Close, contentDescription = "关闭", tint = p.textSecondary)
                    }
                }
                DetailLine("系统平台", device.os)
                if (!device.allowDirect) DetailLine("设备角色", "仅控制端（不支持被桌面端远控）")
                if (device.gpuName.isNotBlank()) DetailLine("显卡架构", device.gpuName)
                if (device.resolution.isNotBlank()) DetailLine("屏幕分辨率", device.resolution)
                if (device.lanIps.isNotEmpty()) DetailLine("局域网地址", device.lanIps.joinToString(", "))
                if (device.macAddr.isNotBlank()) DetailLine("网卡 MAC", device.macAddr)
                DetailLine("连接来源", device.source.wire)

                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        onClick = onConnect,
                        enabled = device.canRemoteControl,
                        modifier = Modifier.weight(1f),
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text(
                            when {
                                !device.allowDirect -> "仅控制端 · 不可被控"
                                device.canConnect -> "连接桌面"
                                else -> "设备离线"
                            },
                        )
                    }
                    if (device.canRemoteControl && device.isDesktopHost) {
                        OutlinedButton(
                            onClick = onHeadless,
                            shape = RoundedCornerShape(12.dp),
                        ) {
                            Text("文件/终端")
                        }
                    }
                }
                if (!device.canConnect && device.allowDirect && device.isDesktopHost && device.wolCapable && device.macAddr.isNotBlank()) {
                    OutlinedButton(
                        onClick = onWol,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Icon(Icons.Rounded.PowerSettingsNew, contentDescription = null, tint = p.warn, modifier = Modifier.size(18.dp))
                        Spacer(Modifier.width(6.dp))
                        Text("发送局域网唤醒 (WOL)")
                    }
                }
                if (device.source.hasGroup) {
                    TextButton(
                        onClick = { confirmKick = true },
                        colors = ButtonDefaults.textButtonColors(contentColor = p.danger),
                        modifier = Modifier.align(Alignment.End),
                    ) {
                        Icon(Icons.Rounded.DeleteForever, contentDescription = null, modifier = Modifier.size(16.dp))
                        Spacer(Modifier.width(4.dp))
                        Text("踢出该设备（撤销空间信任）", fontSize = 12.sp)
                    }
                }
            }
        }
    }

    if (confirmKick) {
        AlertDialog(
            onDismissRequest = { confirmKick = false },
            containerColor = p.card,
            title = { Text("踢出 ${device.hostName}？", fontWeight = FontWeight.Bold) },
            text = { Text("确认从当前设备空间移除并撤销该设备认证卡片？此操作会通知空间内成员注销信任。", fontSize = 13.sp, color = p.textSecondary) },
            confirmButton = {
                Button(
                    onClick = {
                        confirmKick = false
                        onRemoveCard()
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = p.danger),
                ) {
                    Text("确认踢出")
                }
            },
            dismissButton = { TextButton(onClick = { confirmKick = false }) { Text("取消") } },
        )
    }
}

@Composable
private fun DetailLine(label: String, value: String) {
    val p = LocalStrataPalette.current
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(label, fontSize = 12.sp, color = p.textSecondary)
        Text(value, fontSize = 12.sp, fontWeight = FontWeight.Medium, color = p.textPrimary)
    }
}

@Composable
private fun RemoteAssistTab(
    manager: StrataSessionManager,
    onRequestStartAssistCapture: () -> Unit,
    onScanAssist: ((QrJoinPayload) -> Unit) -> Unit,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    val assistState by manager.assistView.collectAsState()
    val a11yEnabled by manager.assistAccessibilityEnabled.collectAsState()
    val legacyPeers by manager.legacyLanAssistPeers.collectAsState()
    val settings by manager.settings.collectAsState()

    var assistCode9 by remember { mutableStateOf("") }
    var assistPin by remember { mutableStateOf("") }

    var showManualAdvanced by remember { mutableStateOf(false) }
    var manualHost by remember { mutableStateOf("") }
    var manualPort by remember { mutableStateOf("55000") }
    var manualPin by remember { mutableStateOf("") }
    var manualToken by remember { mutableStateOf("") }

    var mobileAssistHost by remember { mutableStateOf("") }
    var mobileAssistFp by remember { mutableStateOf("") }
    var mobileAssistPin by remember { mutableStateOf("") }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(18.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        item {
            Text("远程协助", fontSize = 24.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
            Text("临时帮他人控制电脑，或共享本机屏幕接受协助", fontSize = 12.sp, color = p.textSecondary)
        }

        // Card 1: 9-digit PIN remote assist (Mode 5)
        item {
            Surface(
                shape = RoundedCornerShape(20.dp),
                color = p.card,
                border = BorderStroke(1.dp, p.border),
            ) {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(18.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column {
                            Text("协助他人电脑", fontWeight = FontWeight.SemiBold, fontSize = 16.sp, color = p.textPrimary)
                            Text("输入对方电脑端展示的 9 位设备码与一次性密码", fontSize = 12.sp, color = p.textSecondary)
                        }
                        IconButton(
                            onClick = {
                                onScanAssist { parsed ->
                                    when (parsed) {
                                        is QrJoinPayload.TemporaryHostAssist -> {
                                            if (parsed.deviceCode.isNotEmpty()) assistCode9 = parsed.deviceCode
                                            assistPin = parsed.pin
                                            manager.connectTemporaryAssistQr(parsed)
                                        }
                                        is QrJoinPayload.AssistCode -> {
                                            assistCode9 = parsed.code
                                            assistPin = parsed.pin
                                            manager.connectPinAssist(parsed.code, parsed.pin)
                                        }
                                        is QrJoinPayload.LegacyAndroidAssist -> {
                                            mobileAssistHost = "${parsed.host}:${parsed.port}"
                                            mobileAssistFp = parsed.fp
                                            mobileAssistPin = parsed.pin
                                            manager.connectLegacyAndroidAssist(parsed.host, parsed.port, parsed.fp, parsed.pin)
                                        }
                                        is QrJoinPayload.GroupSpace ->
                                            manager.showToast("此为设备空间同步码，请从首页右上角或「管理设备空间」扫码加入")
                                    }
                                }
                            },
                        ) {
                            Icon(Icons.Rounded.QrCodeScanner, contentDescription = "扫码填写", tint = p.brand)
                        }
                    }

                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        OutlinedTextField(
                            value = assistCode9,
                            onValueChange = { assistCode9 = it.filter { ch -> ch.isDigit() }.take(9) },
                            label = { Text("9 位设备码") },
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                            singleLine = true,
                            modifier = Modifier.weight(1.2f),
                            shape = RoundedCornerShape(12.dp),
                        )
                        OutlinedTextField(
                            value = assistPin,
                            onValueChange = { assistPin = it.take(12) },
                            label = { Text("一次性 PIN") },
                            singleLine = true,
                            modifier = Modifier.weight(1f),
                            shape = RoundedCornerShape(12.dp),
                        )
                    }

                    Button(
                        onClick = { manager.connectPinAssist(assistCode9, assistPin) },
                        enabled = assistCode9.length == 9 && assistPin.isNotBlank(),
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text("发起远程协助", fontWeight = FontWeight.SemiBold)
                    }
                }
            }
        }

        // Card 2: Android Controlled Remote Assist (AssistCaptureService + AssistGestureService)
        item {
            Surface(
                shape = RoundedCornerShape(20.dp),
                color = p.card,
                border = BorderStroke(
                    1.dp,
                    if (assistState.running) p.online.copy(alpha = 0.5f) else p.border,
                ),
            ) {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(18.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text("本机安卓被控协助", fontWeight = FontWeight.SemiBold, fontSize = 16.sp, color = p.textPrimary)
                            Text("共享本机安卓画面，并授权对方远程点击/滑动手势", fontSize = 12.sp, color = p.textSecondary)
                        }
                        Surface(
                            shape = RoundedCornerShape(8.dp),
                            color = (if (assistState.running) p.online else p.surface2).copy(alpha = 0.18f),
                        ) {
                            Text(
                                if (assistState.running) "共享中" else "未开启",
                                color = if (assistState.running) p.online else p.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
                            )
                        }
                    }

                    // Accessibility permission guide row
                    Surface(
                        shape = RoundedCornerShape(12.dp),
                        color = p.surface2,
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable {
                                    context.startActivity(
                                        Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)
                                            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                                    )
                                }
                                .padding(12.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Row(
                                modifier = Modifier.weight(1f),
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Icon(
                                    Icons.Rounded.AccessibilityNew,
                                    contentDescription = null,
                                    tint = if (a11yEnabled) p.online else p.warn,
                                )
                                Column {
                                    Text("远程触控无障碍权限", fontSize = 13.sp, fontWeight = FontWeight.Medium, color = p.textPrimary)
                                    Text(
                                        if (a11yEnabled) "已授权 · 允许安全注入点击与滑动" else "点按前往系统设置开启「Strata 协助触控」",
                                        fontSize = 11.sp,
                                        color = p.textSecondary,
                                    )
                                }
                            }
                            Text(
                                if (a11yEnabled) "已就绪" else "去开启",
                                color = if (a11yEnabled) p.online else p.brand,
                                fontWeight = FontWeight.SemiBold,
                                fontSize = 12.sp,
                            )
                        }
                    }

                    if (!assistState.running) {
                        Button(
                            onClick = onRequestStartAssistCapture,
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(12.dp),
                        ) {
                            Icon(Icons.AutoMirrored.Rounded.ScreenShare, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("开启本机屏幕共享")
                        }
                    } else {
                        if (assistState.message.isNotBlank()) {
                            Text(assistState.message, fontSize = 12.sp, color = p.cyan)
                        }
                        if (assistState.address.isNotBlank()) {
                            val assistQr = remember(assistState.address, assistState.fingerprint, assistState.pin) {
                                val json = JSONObject().apply {
                                    put("host", assistState.address)
                                    put("fp", assistState.fingerprint)
                                    put("pin", assistState.pin)
                                }.toString()
                                QrBitmapTools.generate(json, 360)
                            }
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                assistQr?.let { bmp ->
                                    Image(
                                        bitmap = bmp.asImageBitmap(),
                                        contentDescription = "本机协助二维码",
                                        modifier = Modifier.size(110.dp).clip(RoundedCornerShape(10.dp)),
                                    )
                                }
                                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                    Text("一次性 PIN：${assistState.pin}", fontWeight = FontWeight.Bold, fontSize = 16.sp, color = p.cyan)
                                    Text("局域网地址：${assistState.address}", fontSize = 11.sp, color = p.textSecondary)
                                    Text("安全指纹：${assistState.fingerprint}", fontSize = 11.sp, fontFamily = FontFamily.Monospace, color = p.textSecondary)
                                }
                            }
                        }

                        // Incoming requester approval prompt
                        val reqId = assistState.requestId
                        if (reqId != null) {
                            Surface(
                                shape = RoundedCornerShape(14.dp),
                                color = p.brand.copy(alpha = 0.14f),
                                border = BorderStroke(1.dp, p.brand.copy(alpha = 0.45f)),
                            ) {
                                Column(
                                    modifier = Modifier.fillMaxWidth().padding(12.dp),
                                    verticalArrangement = Arrangement.spacedBy(8.dp),
                                ) {
                                    Text(
                                        "收到控制请求：${assistState.helper.ifBlank { "协助者" }}",
                                        fontWeight = FontWeight.SemiBold,
                                        color = p.textPrimary,
                                    )
                                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                        Button(
                                            onClick = { AssistCaptureService.answer(reqId, true) },
                                            modifier = Modifier.weight(1f),
                                            shape = RoundedCornerShape(10.dp),
                                        ) { Text("同意共享") }
                                        OutlinedButton(
                                            onClick = { AssistCaptureService.answer(reqId, false) },
                                            modifier = Modifier.weight(1f),
                                            shape = RoundedCornerShape(10.dp),
                                        ) { Text("拒绝") }
                                    }
                                }
                            }
                        }

                        if (assistState.sharing) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column {
                                    Text("允许对方控制本机触控", fontSize = 14.sp, fontWeight = FontWeight.Medium, color = p.textPrimary)
                                    Text(
                                        if (assistState.inputPossible) "无障碍已激活，可随时一键关闭" else "需先开启上方无障碍权限",
                                        fontSize = 11.sp,
                                        color = p.textSecondary,
                                    )
                                }
                                Switch(
                                    checked = assistState.controlling,
                                    enabled = assistState.inputPossible,
                                    onCheckedChange = { AssistCaptureService.control(it) },
                                )
                            }
                        }

                        OutlinedButton(
                            onClick = { AssistCaptureService.stopSharing() },
                            modifier = Modifier.fillMaxWidth(),
                            colors = ButtonDefaults.outlinedButtonColors(contentColor = p.danger),
                            shape = RoundedCornerShape(12.dp),
                        ) {
                            Icon(Icons.AutoMirrored.Rounded.StopScreenShare, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("停止屏幕共享")
                        }
                    }
                }
            }
        }

        // Card 3: Control another Android phone running AssistCaptureService
        item {
            Surface(
                shape = RoundedCornerShape(20.dp),
                color = p.card,
                border = BorderStroke(1.dp, p.border),
            ) {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(18.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("控制其他安卓手机（同局域网）", fontWeight = FontWeight.SemiBold, fontSize = 15.sp, color = p.textPrimary)
                    if (legacyPeers.isNotEmpty()) {
                        legacyPeers.forEach { peer ->
                            LegacyAndroidPeerRow(peer = peer, pin = mobileAssistPin) { host, port, fp, pin ->
                                manager.connectLegacyAndroidAssist(host, port, fp, pin)
                            }
                        }
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedTextField(
                            value = mobileAssistHost,
                            onValueChange = { mobileAssistHost = it },
                            label = { Text("IP:端口") },
                            singleLine = true,
                            modifier = Modifier.weight(1.2f),
                            shape = RoundedCornerShape(12.dp),
                        )
                        OutlinedTextField(
                            value = mobileAssistPin,
                            onValueChange = { mobileAssistPin = it },
                            label = { Text("PIN") },
                            singleLine = true,
                            modifier = Modifier.weight(0.8f),
                            shape = RoundedCornerShape(12.dp),
                        )
                    }
                    OutlinedTextField(
                        value = mobileAssistFp,
                        onValueChange = { mobileAssistFp = it },
                        label = { Text("安全指纹（扫码可自动填充）") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )
                    OutlinedButton(
                        onClick = {
                            val parts = mobileAssistHost.trim().split(":")
                            val h = parts.getOrNull(0).orEmpty()
                            val port = parts.getOrNull(1)?.toIntOrNull() ?: 55000
                            manager.connectLegacyAndroidAssist(h, port, mobileAssistFp, mobileAssistPin)
                        },
                        enabled = mobileAssistHost.isNotBlank() && mobileAssistFp.isNotBlank() && mobileAssistPin.isNotBlank(),
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text("连接并控制该安卓手机")
                    }
                }
            }
        }

        // Card 4: Collapsible Manual IP / DDNS Direct Connect (Mode 6 + Mode 7)
        item {
            Surface(
                shape = RoundedCornerShape(20.dp),
                color = p.card,
                border = BorderStroke(1.dp, p.border),
            ) {
                Column(modifier = Modifier.fillMaxWidth().padding(18.dp)) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable { showManualAdvanced = !showManualAdvanced },
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column {
                            Text("高级入口 · 手动 IP / DDNS 直连", fontWeight = FontWeight.SemiBold, fontSize = 15.sp, color = p.textPrimary)
                            Text("端口映射、WireGuard 内网或纯 IP 地址直连（支持保存历史）", fontSize = 12.sp, color = p.textSecondary)
                        }
                        Icon(
                            if (showManualAdvanced) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                            contentDescription = null,
                            tint = p.textSecondary,
                        )
                    }

                    AnimatedVisibility(visible = showManualAdvanced) {
                        Column(
                            modifier = Modifier.padding(top = 14.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            if (settings.manualHistory.isNotEmpty()) {
                                Text("历史直连记录", fontSize = 12.sp, color = p.textSecondary)
                                settings.manualHistory.take(4).forEach { preset ->
                                    Surface(
                                        shape = RoundedCornerShape(10.dp),
                                        color = p.surface2,
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .clickable {
                                                manualHost = preset.host
                                                manualPort = preset.port.toString()
                                                manualToken = preset.token
                                            },
                                    ) {
                                        Row(
                                            modifier = Modifier.padding(10.dp),
                                            horizontalArrangement = Arrangement.SpaceBetween,
                                        ) {
                                            Text("${preset.host}:${preset.port}", fontSize = 13.sp, color = p.textPrimary)
                                            Text("点击填入", fontSize = 11.sp, color = p.brand)
                                        }
                                    }
                                }
                            }
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                OutlinedTextField(
                                    value = manualHost,
                                    onValueChange = { manualHost = it },
                                    label = { Text("IP 或域名") },
                                    singleLine = true,
                                    modifier = Modifier.weight(1.4f),
                                    shape = RoundedCornerShape(12.dp),
                                )
                                OutlinedTextField(
                                    value = manualPort,
                                    onValueChange = { manualPort = it.filter { ch -> ch.isDigit() }.take(5) },
                                    label = { Text("端口") },
                                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                    singleLine = true,
                                    modifier = Modifier.weight(0.7f),
                                    shape = RoundedCornerShape(12.dp),
                                )
                            }
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                OutlinedTextField(
                                    value = manualPin,
                                    onValueChange = { manualPin = it },
                                    label = { Text("PIN（可选）") },
                                    singleLine = true,
                                    modifier = Modifier.weight(1f),
                                    shape = RoundedCornerShape(12.dp),
                                )
                                OutlinedTextField(
                                    value = manualToken,
                                    onValueChange = { manualToken = it },
                                    label = { Text("空间配对令牌（可选）") },
                                    singleLine = true,
                                    modifier = Modifier.weight(1f),
                                    shape = RoundedCornerShape(12.dp),
                                )
                            }
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                Button(
                                    onClick = {
                                        manager.connectManualHost(
                                            manualHost,
                                            manualPort.toIntOrNull() ?: 55000,
                                            manualPin,
                                            manualToken,
                                            headless = false,
                                        )
                                    },
                                    enabled = manualHost.isNotBlank(),
                                    modifier = Modifier.weight(1f),
                                    shape = RoundedCornerShape(12.dp),
                                ) {
                                    Text("直连桌面")
                                }
                                OutlinedButton(
                                    onClick = {
                                        manager.connectManualHost(
                                            manualHost,
                                            manualPort.toIntOrNull() ?: 55000,
                                            manualPin,
                                            manualToken,
                                            headless = true,
                                        )
                                    },
                                    enabled = manualHost.isNotBlank(),
                                    shape = RoundedCornerShape(12.dp),
                                ) {
                                    Text("仅文件/终端")
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun LegacyAndroidPeerRow(
    peer: LegacyLanAssistPeer,
    pin: String,
    onConnect: (String, Int, String, String) -> Unit,
) {
    val p = LocalStrataPalette.current
    Surface(
        shape = RoundedCornerShape(12.dp),
        color = p.surface2,
    ) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(12.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(peer.name, fontWeight = FontWeight.Medium, color = p.textPrimary, fontSize = 13.sp)
                Text("${peer.host}:${peer.port}", color = p.textSecondary, fontSize = 11.sp)
            }
            Button(
                onClick = { onConnect(peer.host, peer.port, peer.fingerprint, pin) },
                enabled = pin.isNotBlank(),
                shape = RoundedCornerShape(10.dp),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
            ) {
                Text("直连", fontSize = 12.sp)
            }
        }
    }
}

@Composable
private fun SettingsTab(
    manager: StrataSessionManager,
    onReopenOnboarding: () -> Unit,
) {
    val p = LocalStrataPalette.current
    val settings by manager.settings.collectAsState()
    val diagRunning by manager.diagRunning.collectAsState()
    val diagReport by manager.diagReport.collectAsState()

    var turnEnabled by remember(settings.customTurn) { mutableStateOf(settings.customTurn.enabled) }
    var turnUrls by remember(settings.customTurn) { mutableStateOf(settings.customTurn.urls.joinToString("\n")) }
    var turnUser by remember(settings.customTurn) { mutableStateOf(settings.customTurn.username) }
    var turnPass by remember(settings.customTurn) { mutableStateOf(settings.customTurn.credential) }
    var workerUrlEdit by remember(settings.workerUrl) { mutableStateOf(settings.workerUrl) }
    var mqttUrlEdit by remember(settings.mqttUrl) { mutableStateOf(settings.mqttUrl) }
    var showSelfHostGuide by remember { mutableStateOf(false) }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(18.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        item {
            Text("设置", fontSize = 24.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
            Text("主题外观、默认触控手势与高级网络诊断", fontSize = 12.sp, color = p.textSecondary)
        }

        // Theme & UI preferences
        item {
            Surface(
                shape = RoundedCornerShape(20.dp),
                color = p.card,
                border = BorderStroke(1.dp, p.border),
            ) {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(18.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("外观主题", fontWeight = FontWeight.SemiBold, fontSize = 15.sp, color = p.textPrimary)
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        ThemePreference.entries.forEach { pref ->
                            FilterChip(
                                selected = settings.themePreference == pref,
                                onClick = { manager.updateSettings({ it.copy(themePreference = pref) }) },
                                label = { Text(pref.label, fontSize = 12.sp) },
                            )
                        }
                    }

                    HorizontalDivider(color = p.border)
                    Text("默认操控与画面偏好", fontWeight = FontWeight.SemiBold, fontSize = 15.sp, color = p.textPrimary)
                    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        listOf(
                            TouchControlMode.TRACKPAD,
                            TouchControlMode.DIRECT_TOUCH,
                            TouchControlMode.TABLET_MULTI,
                        ).forEach { mode ->
                            FilterChip(
                                selected = settings.touchMode == mode,
                                onClick = { manager.updateSettings({ it.copy(touchMode = mode) }) },
                                label = { Text(mode.label, fontSize = 11.sp) },
                            )
                        }
                    }

                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        AspectScaleMode.entries.forEach { am ->
                            FilterChip(
                                selected = settings.aspectMode == am,
                                onClick = { manager.updateSettings({ it.copy(aspectMode = am) }) },
                                label = { Text(am.label, fontSize = 12.sp) },
                            )
                        }
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text("连入桌面后自动静音电脑扬声器", fontSize = 13.sp, color = p.textPrimary)
                            Text("声音专注手机输出，断开时自动恢复", fontSize = 11.sp, color = p.textSecondary)
                        }
                        Switch(
                            checked = settings.autoMuteHost,
                            onCheckedChange = { v -> manager.updateSettings({ it.copy(autoMuteHost = v) }) },
                        )
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text("双指捏合自由缩放画面", fontSize = 13.sp, color = p.textPrimary)
                            Text("高分屏查看小文字与精细菜单时放大视图", fontSize = 11.sp, color = p.textSecondary)
                        }
                        Switch(
                            checked = settings.pinchZoomEnabled,
                            onCheckedChange = { v -> manager.updateSettings({ it.copy(pinchZoomEnabled = v) }) },
                        )
                    }
                }
            }
        }

        // Advanced Network Section (Plain-language Diagnostics + Custom TURN + Worker Self-Host)
        item {
            Surface(
                shape = RoundedCornerShape(20.dp),
                color = p.card,
                border = BorderStroke(1.dp, p.border),
            ) {
                Column(
                    modifier = Modifier.fillMaxWidth().padding(18.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column {
                            Text("高级网络", fontWeight = FontWeight.SemiBold, fontSize = 16.sp, color = p.textPrimary)
                            Text("NAT 类型探测、IPv6 通畅度与自建中继配置", fontSize = 12.sp, color = p.textSecondary)
                        }
                        Icon(Icons.Rounded.NetworkCheck, contentDescription = null, tint = p.cyan)
                    }

                    Button(
                        onClick = { manager.runDiagnostics() },
                        enabled = !diagRunning,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        if (diagRunning) {
                            CircularProgressIndicator(
                                modifier = Modifier.size(16.dp),
                                color = Color.White,
                                strokeWidth = 2.dp,
                            )
                            Spacer(Modifier.width(8.dp))
                            Text("正在体检当前网络…")
                        } else {
                            Icon(Icons.Rounded.Refresh, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("一键网络诊断（大白话报告）")
                        }
                    }

                    diagReport?.let { rep ->
                        DiagReportCard(rep)
                    }

                    HorizontalDivider(color = p.border)

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text("自定义 TURN 中继 (coturn / Cloudflare)", fontWeight = FontWeight.Medium, fontSize = 14.sp, color = p.textPrimary)
                            Text("对称型 NAT4 或严苛企业网下提供稳妥保底通道", fontSize = 11.sp, color = p.textSecondary)
                        }
                        Switch(checked = turnEnabled, onCheckedChange = { turnEnabled = it })
                    }

                    AnimatedVisibility(visible = turnEnabled) {
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedTextField(
                                value = turnUrls,
                                onValueChange = { turnUrls = it },
                                label = { Text("TURN 服务器地址（每行一个）") },
                                placeholder = { Text("turn:turn.example.com:3478?transport=udp") },
                                minLines = 2,
                                maxLines = 4,
                                modifier = Modifier.fillMaxWidth(),
                                shape = RoundedCornerShape(12.dp),
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                OutlinedTextField(
                                    value = turnUser,
                                    onValueChange = { turnUser = it },
                                    label = { Text("用户名") },
                                    singleLine = true,
                                    modifier = Modifier.weight(1f),
                                    shape = RoundedCornerShape(12.dp),
                                )
                                OutlinedTextField(
                                    value = turnPass,
                                    onValueChange = { turnPass = it },
                                    label = { Text("凭证密码") },
                                    visualTransformation = PasswordVisualTransformation(),
                                    singleLine = true,
                                    modifier = Modifier.weight(1f),
                                    shape = RoundedCornerShape(12.dp),
                                )
                            }
                            Surface(
                                shape = RoundedCornerShape(12.dp),
                                color = p.surface2,
                                border = BorderStroke(1.dp, p.border),
                            ) {
                                Text(
                                    "获取免费或自建 TURN 指引（仅严格对称 NAT 兜底使用）：\n" +
                                        "1. Cloudflare Calls 免费 TURN：登录 Cloudflare Dashboard -> Calls (TURN) 创建 TURN Key，将返回的 TURN 地址（含 3478/443）与用户名/凭证填入上方即可。\n" +
                                        "2. 自有 VPS 一键 Docker coturn（需在安全组放行 UDP/TCP 3478 与 TCP 443）：\n" +
                                        "docker run -d --name strata-turn --restart unless-stopped --network host coturn/coturn -n --log-file=stdout --lt-cred-mech --user=strata:your-strong-secret --realm=turn.example.com --listening-port=3478 --tls-listening-port=443",
                                    fontSize = 11.sp,
                                    lineHeight = 16.sp,
                                    color = p.textSecondary,
                                    modifier = Modifier.padding(12.dp),
                                )
                            }
                        }
                    }

                    OutlinedTextField(
                        value = workerUrlEdit,
                        onValueChange = { workerUrlEdit = it },
                        label = { Text("信令中枢地址 (Worker URL)") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )
                    OutlinedTextField(
                        value = mqttUrlEdit,
                        onValueChange = { mqttUrlEdit = it },
                        label = { Text("备用 MQTT 网关（可选）") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )

                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedButton(
                            onClick = { showSelfHostGuide = true },
                            shape = RoundedCornerShape(12.dp),
                            modifier = Modifier.weight(1f),
                        ) {
                            Icon(Icons.Rounded.Info, contentDescription = null, modifier = Modifier.size(16.dp))
                            Spacer(Modifier.width(4.dp))
                            Text("3 分钟自建引导", fontSize = 12.sp)
                        }
                        Button(
                            onClick = {
                                val parsedUrls = turnUrls.lines()
                                    .flatMap { it.split(',') }
                                    .map { it.trim() }
                                    .filter { it.isNotEmpty() }
                                manager.updateSettings(
                                    { s ->
                                        s.copy(
                                            workerUrl = com.strata.remote.StrataProtocolConstants.sanitizeWorkerUrl(workerUrlEdit),
                                            mqttUrl = mqttUrlEdit.trim(),
                                            customTurn = s.customTurn.copy(
                                                enabled = turnEnabled,
                                                urls = parsedUrls,
                                                username = turnUser.trim(),
                                                credential = turnPass,
                                            ),
                                        )
                                    },
                                    restartGroup = true,
                                )
                                manager.showToast("高级网络配置已加密保存")
                            },
                            shape = RoundedCornerShape(12.dp),
                            modifier = Modifier.weight(1f),
                        ) {
                            Text("保存网络配置", fontSize = 12.sp)
                        }
                    }
                }
            }
        }

        // About & Onboarding
        item {
            Surface(
                shape = RoundedCornerShape(20.dp),
                color = p.card,
                border = BorderStroke(1.dp, p.border),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable(onClick = onReopenOnboarding)
                        .padding(18.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column {
                        Text("Strata Remote v${BuildConfig.VERSION_NAME}", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
                        Text("Rust 纯净零外部 TLS 架构 · 点击重新查看上手指引", fontSize = 12.sp, color = p.textSecondary)
                    }
                    Icon(Icons.Rounded.Security, contentDescription = null, tint = p.brand)
                }
            }
        }
    }

    if (showSelfHostGuide) {
        AlertDialog(
            onDismissRequest = { showSelfHostGuide = false },
            containerColor = p.card,
            title = { Text("3 分钟免费自建引导", fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    "免费个人自建信令中枢（Worker）两种方式，不经过任何音视频媒体流量：\n\n" +
                        "方式一 · 一键命令行部署（推荐）：\n" +
                        "进入仓库 workers/signal-worker 目录运行：\n" +
                        "npx wrangler deploy\n" +
                        "按提示登录 Cloudflare 免费账号，自动创建 Worker 与 Durable Objects 并输出专属 HTTPS 地址。\n\n" +
                        "方式二 · 控制台手动部署：\n" +
                        "1. Cloudflare Dashboard -> Workers & Pages -> 创建 Worker；\n" +
                        "2. 粘贴 workers/signal-worker/src/index.js 并绑定 Durable Objects 类名 SIGNAL_HUB；\n" +
                        "3. 若国内网络访问 *.workers.dev 受限，可在 Worker Settings -> Domains & Routes 绑定自己的域名。\n\n" +
                        "可选 · 免费/自建 TURN 中继：\n" +
                        "仅直连失败时需要，打开本页「自定义 TURN 中继」开关即可查看 Cloudflare Calls TURN 与 VPS Docker coturn 部署指引。",
                    fontSize = 13.sp,
                    color = p.textSecondary,
                    lineHeight = 19.sp,
                )
            },
            confirmButton = {
                Button(onClick = { showSelfHostGuide = false }) { Text("知道了") }
            },
        )
    }
}

@Composable
private fun DiagReportCard(report: V5DiagReport) {
    val p = LocalStrataPalette.current
    Surface(
        shape = RoundedCornerShape(14.dp),
        color = p.surface2,
        border = BorderStroke(1.dp, p.cyan.copy(alpha = 0.3f)),
    ) {
        Column(
            modifier = Modifier.fillMaxWidth().padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(report.summary, fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                DiagBadge("NAT：${report.natLabel}", p.cyan)
                DiagBadge(if (report.ipv6Available) "IPv6 畅通" else "纯 IPv4", if (report.ipv6Available) p.online else p.warn)
                DiagBadge("直连预测：${report.p2pEstimatedRate}", p.brand)
            }
            report.checks.forEach { chk ->
                Row(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        if (chk.ok) Icons.Rounded.CheckCircle else Icons.Rounded.Warning,
                        contentDescription = null,
                        tint = if (chk.ok) p.online else p.warn,
                        modifier = Modifier.size(16.dp),
                    )
                    Column {
                        Text("${chk.name} · ${chk.summary}", fontSize = 12.sp, color = p.textPrimary)
                        if (chk.advice.isNotBlank()) {
                            Text(chk.advice, fontSize = 11.sp, color = p.textSecondary)
                        }
                    }
                }
            }
            if (report.advice.isNotBlank()) {
                Text(report.advice, fontSize = 12.sp, color = p.online, fontWeight = FontWeight.Medium)
            }
        }
    }
}

@Composable
private fun DiagBadge(text: String, color: Color) {
    Surface(
        shape = RoundedCornerShape(6.dp),
        color = color.copy(alpha = 0.14f),
    ) {
        Text(
            text,
            color = color,
            fontSize = 11.sp,
            fontWeight = FontWeight.Medium,
            modifier = Modifier.padding(horizontal = 7.dp, vertical = 3.dp),
        )
    }
}

@Composable
private fun OnboardingDialog(onFinish: () -> Unit) {
    val p = LocalStrataPalette.current
    Dialog(onDismissRequest = onFinish) {
        Surface(
            shape = RoundedCornerShape(24.dp),
            color = p.card,
        ) {
            Column(
                modifier = Modifier.padding(22.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Text("欢迎使用 Strata 远程", fontSize = 20.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
                OnboardingStep(
                    num = "1",
                    title = "本地极速发现与 6 路穿透",
                    desc = "同 Wi-Fi 或 USB 共享直连 <20ms 即开即连，跨网智能优先 IPv6 / P2P 打洞。",
                )
                OnboardingStep(
                    num = "2",
                    title = "10-bit HDR10 与 240Hz 硬件指针",
                    desc = "原生硬件解码配合独立超高刷新率远程鼠标层，文字清晰、FPS 游戏跟手流畅。",
                )
                OnboardingStep(
                    num = "3",
                    title = "多指手势与全能工具箱",
                    desc = "三指上滑快速唤出键盘；右侧控制中心一键切 4:4:4 办公 / 120Hz 游戏 / 文件传输 / 远程终端。",
                )
                Button(
                    onClick = onFinish,
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(14.dp),
                ) {
                    Text("立即体验", fontWeight = FontWeight.SemiBold)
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
            modifier = Modifier.size(26.dp).clip(CircleShape).background(p.brand.copy(alpha = 0.18f)),
            contentAlignment = Alignment.Center,
        ) {
            Text(num, color = p.brand, fontWeight = FontWeight.Bold, fontSize = 13.sp)
        }
        Column {
            Text(title, fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
            Text(desc, fontSize = 12.sp, color = p.textSecondary)
        }
    }
}
