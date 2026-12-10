package com.strata.remote.ui.screens

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.displayCutoutPadding
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.OpenInNew
import androidx.compose.material.icons.automirrored.rounded.ScreenShare
import androidx.compose.material.icons.automirrored.rounded.StopScreenShare
import androidx.compose.material.icons.rounded.AccessibilityNew
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Bolt
import androidx.compose.material.icons.rounded.Cancel
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.Devices
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.NetworkCheck
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material.icons.rounded.Security
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.Shield
import androidx.compose.material.icons.rounded.SupportAgent
import androidx.compose.material.icons.rounded.SystemUpdate
import androidx.compose.material.icons.rounded.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.VerticalDivider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.strata.remote.AppUpdateRelease
import com.strata.remote.AppUpdateState
import com.strata.remote.AspectScaleMode
import com.strata.remote.AssistCaptureService
import com.strata.remote.BuildConfig
import com.strata.remote.FilePathGuard
import com.strata.remote.FramePacingMode
import com.strata.remote.HubConnectionState
import com.strata.remote.LegacyLanAssistPeer
import com.strata.remote.MergedDeviceView
import com.strata.remote.QrJoinPayload
import com.strata.remote.RecoveryQrParser
import com.strata.remote.StrataProtocolConstants
import com.strata.remote.StrataSessionManager
import com.strata.remote.StreamOrientationMode
import com.strata.remote.ThemePreference
import com.strata.remote.TouchControlMode
import com.strata.remote.V5DiagReport
import com.strata.remote.ui.components.QrBitmapTools
import com.strata.remote.ui.components.QrScannerDialog
import com.strata.remote.ui.components.StrataBrandBadge
import com.strata.remote.ui.components.StrataCard
import com.strata.remote.ui.components.StrataSectionLabel
import com.strata.remote.ui.components.StrataSettingToggleRow
import com.strata.remote.ui.components.formatDeviceCode
import com.strata.remote.ui.theme.LocalStrataPalette
import org.json.JSONObject
import java.security.MessageDigest

enum class MainTab(val title: String, val shortTitle: String, val icon: ImageVector) {
    DEVICES("我的设备", "设备", Icons.Rounded.Devices),
    ASSIST("远程协助", "协助", Icons.Rounded.SupportAgent),
    SETTINGS("设置", "设置", Icons.Rounded.Settings),
}

@Composable
fun MainAppScaffold(
    manager: StrataSessionManager,
    onRequestStartAssistCapture: () -> Unit,
) {
    val p = LocalStrataPalette.current
    val settings by manager.settings.collectAsState()
    val devices by manager.devices.collectAsState()
    val sessionSnap by manager.session.collectAsState()
    val pinPromptRequest by manager.pinPromptRequest.collectAsState()

    var activeTab by remember { mutableStateOf(MainTab.DEVICES) }
    var detailDeviceId by remember { mutableStateOf<String?>(null) }
    var pendingViewOnlyAfterPin by remember { mutableStateOf(false) }

    var showSpaceSheet by remember { mutableStateOf(false) }
    var showQrScanner by remember { mutableStateOf(false) }
    var qrAssistCallback by remember { mutableStateOf<((QrJoinPayload) -> Unit)?>(null) }
    var conflictJoinRequest by remember { mutableStateOf<QrJoinPayload.GroupSpace?>(null) }
    var showOnboarding by remember(settings.onboardingSeen) {
        mutableStateOf(!settings.onboardingSeen)
    }

    LaunchedEffect(sessionSnap.active, pendingViewOnlyAfterPin) {
        if (sessionSnap.active && pendingViewOnlyAfterPin) {
            pendingViewOnlyAfterPin = false
            manager.setViewOnly(true)
        } else if (!sessionSnap.active && pinPromptRequest == null) {
            pendingViewOnlyAfterPin = false
        }
    }

    fun launchViewOnly(device: MergedDeviceView) {
        pendingViewOnlyAfterPin = true
        manager.connectDevice(device, headless = false)
        if (manager.session.value.active) {
            pendingViewOnlyAfterPin = false
            manager.setViewOnly(true)
        }
    }

    fun handleGroupJoinRequest(req: QrJoinPayload.GroupSpace) {
        if (settings.groupCode.isNotBlank() && settings.groupCode != req.code) {
            conflictJoinRequest = req
        } else {
            manager.joinGroupSpace(req.code, req.workerUrl, req.mqttUrl, mergeDevices = false)
        }
    }

    val detailDevice = detailDeviceId?.let { id -> devices.firstOrNull { it.deviceId == id } }

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .background(p.canvas)
            .statusBarsPadding()
            .displayCutoutPadding(),
    ) {
        val useRail = maxWidth >= 640.dp
        if (useRail) {
            Row(modifier = Modifier.fillMaxSize()) {
                // iPad-aligned Left Sidebar (236.dp)
                Column(
                    modifier = Modifier
                        .width(236.dp)
                        .fillMaxHeight()
                        .background(p.sidebar)
                        .navigationBarsPadding()
                        .padding(vertical = 16.dp),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        StrataBrandBadge(size = 36.dp, cornerRadius = 10.dp)
                        Column {
                            Text("Strata 远程", fontSize = 16.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
                            Text("v${BuildConfig.VERSION_NAME} · 120Hz 原画", fontSize = 11.sp, color = p.textSecondary)
                        }
                    }

                    Spacer(Modifier.height(14.dp))

                    MainTab.entries.forEach { tab ->
                        val selected = activeTab == tab
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 10.dp, vertical = 3.dp)
                                .clip(RoundedCornerShape(12.dp))
                                .background(if (selected) p.brand.copy(alpha = 0.14f) else Color.Transparent)
                                .clickable {
                                    activeTab = tab
                                    if (tab != MainTab.DEVICES) detailDeviceId = null
                                }
                                .padding(horizontal = 14.dp, vertical = 11.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(11.dp),
                        ) {
                            Icon(
                                tab.icon,
                                contentDescription = tab.title,
                                tint = if (selected) p.brand else p.textSecondary,
                                modifier = Modifier.size(19.dp),
                            )
                            Text(
                                tab.title,
                                fontSize = 14.sp,
                                fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                color = if (selected) p.brand else p.textPrimary,
                            )
                        }
                    }

                    Spacer(Modifier.weight(1f))

                    Button(
                        onClick = {
                            qrAssistCallback = null
                            showQrScanner = true
                        },
                        shape = RoundedCornerShape(12.dp),
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 14.dp),
                    ) {
                        Icon(Icons.Rounded.QrCodeScanner, contentDescription = null, modifier = Modifier.size(18.dp))
                        Spacer(Modifier.width(6.dp))
                        Text("扫一扫绑定电脑", fontWeight = FontWeight.SemiBold, fontSize = 13.sp)
                    }
                }

                VerticalDivider(color = p.border)

                Box(
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxHeight()
                        .navigationBarsPadding(),
                ) {
                    if (activeTab == MainTab.DEVICES && detailDevice != null) {
                        DeviceDetailScreen(
                            device = detailDevice,
                            onBack = { detailDeviceId = null },
                            onEnterDesktop = { manager.connectGroupDevice(detailDevice, headless = false) },
                            onViewOnly = { launchViewOnly(detailDevice) },
                            onOpenTools = { manager.connectGroupDevice(detailDevice, headless = true) },
                            onWol = { manager.sendWol(detailDevice) },
                            onKickFromGroup = if (detailDevice.source.hasGroup) {
                                {
                                    manager.removeGroupCard(detailDevice.deviceId)
                                    detailDeviceId = null
                                }
                            } else {
                                null
                            },
                        )
                    } else {
                        TabBody(
                            tab = activeTab,
                            manager = manager,
                            onOpenSpaceSheet = { showSpaceSheet = true },
                            onOpenScanner = { onResult ->
                                qrAssistCallback = onResult
                                showQrScanner = true
                            },
                            onInspectDevice = { dev ->
                                if (dev.allowDirect) {
                                    detailDeviceId = dev.deviceId
                                } else {
                                    manager.showToast("该设备仅支持作为控制端，暂不支持被远程控制")
                                }
                            },
                            onViewOnlyDevice = ::launchViewOnly,
                            onSwitchToSettings = { activeTab = MainTab.SETTINGS },
                            onSwitchToAssist = { activeTab = MainTab.ASSIST },
                            onHandleGroupJoin = ::handleGroupJoinRequest,
                            onRequestStartAssistCapture = onRequestStartAssistCapture,
                            onReopenOnboarding = { showOnboarding = true },
                        )
                    }
                }
            }
        } else {
            val showingDetail = activeTab == MainTab.DEVICES && detailDevice != null
            Box(modifier = Modifier.fillMaxSize()) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .navigationBarsPadding(),
                ) {
                    if (activeTab == MainTab.DEVICES && detailDevice != null) {
                        DeviceDetailScreen(
                            device = detailDevice,
                            onBack = { detailDeviceId = null },
                            onEnterDesktop = { manager.connectGroupDevice(detailDevice, headless = false) },
                            onViewOnly = { launchViewOnly(detailDevice) },
                            onOpenTools = { manager.connectGroupDevice(detailDevice, headless = true) },
                            onWol = { manager.sendWol(detailDevice) },
                            onKickFromGroup = if (detailDevice.source.hasGroup) {
                                {
                                    manager.removeGroupCard(detailDevice.deviceId)
                                    detailDeviceId = null
                                }
                            } else {
                                null
                            },
                        )
                    } else {
                        TabBody(
                            tab = activeTab,
                            manager = manager,
                            onOpenSpaceSheet = { showSpaceSheet = true },
                            onOpenScanner = { onResult ->
                                qrAssistCallback = onResult
                                showQrScanner = true
                            },
                            onInspectDevice = { dev ->
                                if (dev.allowDirect) {
                                    detailDeviceId = dev.deviceId
                                } else {
                                    manager.showToast("该设备仅支持作为控制端，暂不支持被远程控制")
                                }
                            },
                            onViewOnlyDevice = ::launchViewOnly,
                            onSwitchToSettings = { activeTab = MainTab.SETTINGS },
                            onSwitchToAssist = { activeTab = MainTab.ASSIST },
                            onHandleGroupJoin = ::handleGroupJoinRequest,
                            onRequestStartAssistCapture = onRequestStartAssistCapture,
                            onReopenOnboarding = { showOnboarding = true },
                            bottomContentPadding = 84.dp,
                        )
                    }
                }

                // Floating Capsule Tab Bar (1:1 aligned with iOS HomeView.floatingLiquidGlassTabBar)
                if (!showingDetail) {
                    Surface(
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .navigationBarsPadding()
                            .padding(horizontal = 24.dp, vertical = 10.dp),
                        shape = CircleShape,
                        color = if (p.isDark) Color(0xE6161B29) else Color(0xF5FFFFFF),
                        border = BorderStroke(1.dp, p.border),
                        shadowElevation = 14.dp,
                    ) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 6.dp, vertical = 5.dp),
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            MainTab.entries.forEach { tab ->
                                val isSelected = activeTab == tab
                                Column(
                                    modifier = Modifier
                                        .weight(1f)
                                        .height(50.dp)
                                        .clip(CircleShape)
                                        .background(
                                            if (isSelected) p.brand.copy(alpha = if (p.isDark) 0.28f else 0.14f) else Color.Transparent,
                                        )
                                        .clickable { activeTab = tab },
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    verticalArrangement = Arrangement.Center,
                                ) {
                                    Icon(
                                        tab.icon,
                                        contentDescription = tab.shortTitle,
                                        tint = if (isSelected) p.brand else p.textSecondary,
                                        modifier = Modifier.size(19.dp),
                                    )
                                    Text(
                                        tab.shortTitle,
                                        fontSize = 10.5.sp,
                                        fontWeight = if (isSelected) FontWeight.Bold else FontWeight.Medium,
                                        color = if (isSelected) p.brand else p.textSecondary,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (showSpaceSheet) {
        GroupSpaceModal(
            manager = manager,
            settings = settings,
            devices = devices,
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
                    manager.showToast("未识别到有效 Strata 二维码")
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
            title = { Text("扫描到新的设备空间", fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    "当前已加入一个设备空间。继续操作将替换当前设备空间配置（本地局域网自动发现的设备仍会保留），是否确认替换？",
                    fontSize = 13.sp,
                    color = p.textSecondary,
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        conflictJoinRequest = null
                        manager.joinGroupSpace(req.code, req.workerUrl, req.mqttUrl, mergeDevices = false)
                    },
                ) { Text("替换当前设备空间") }
            },
            dismissButton = {
                TextButton(onClick = { conflictJoinRequest = null }) { Text("取消") }
            },
        )
    }

    pinPromptRequest?.let { req ->
        PinPromptDialog(
            req = req,
            onDismiss = {
                pendingViewOnlyAfterPin = false
                manager.dismissPinPrompt()
            },
            onSubmit = { pin -> manager.submitPinPrompt(pin) },
        )
    }

    if (showOnboarding) {
        OnboardingDialog(
            onScanNow = {
                showOnboarding = false
                manager.updateSettings({ it.copy(onboardingSeen = true) })
                qrAssistCallback = null
                showQrScanner = true
            },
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
    onViewOnlyDevice: (MergedDeviceView) -> Unit,
    onSwitchToSettings: () -> Unit,
    onSwitchToAssist: () -> Unit,
    onHandleGroupJoin: (QrJoinPayload.GroupSpace) -> Unit,
    onRequestStartAssistCapture: () -> Unit,
    onReopenOnboarding: () -> Unit,
    bottomContentPadding: androidx.compose.ui.unit.Dp = 24.dp,
) {
    when (tab) {
        MainTab.DEVICES -> DevicesHomeTab(
            manager = manager,
            onOpenSpaceSheet = onOpenSpaceSheet,
            onScanAny = { onOpenScanner(null) },
            onInspectDevice = onInspectDevice,
            onViewOnlyDevice = onViewOnlyDevice,
            onSwitchToSettings = onSwitchToSettings,
            onSwitchToAssist = onSwitchToAssist,
            bottomContentPadding = bottomContentPadding,
        )
        MainTab.ASSIST -> RemoteAssistTab(
            manager = manager,
            onRequestStartAssistCapture = onRequestStartAssistCapture,
            onScanAssist = { onDecoded -> onOpenScanner(onDecoded) },
            onHandleGroupJoin = onHandleGroupJoin,
            bottomContentPadding = bottomContentPadding,
        )
        MainTab.SETTINGS -> SettingsTab(
            manager = manager,
            onOpenSpaceSheet = onOpenSpaceSheet,
            onReopenOnboarding = onReopenOnboarding,
            bottomContentPadding = bottomContentPadding,
        )
    }
}

@Composable
private fun DevicesHomeTab(
    manager: StrataSessionManager,
    onOpenSpaceSheet: () -> Unit,
    onScanAny: () -> Unit,
    onInspectDevice: (MergedDeviceView) -> Unit,
    onViewOnlyDevice: (MergedDeviceView) -> Unit,
    onSwitchToSettings: () -> Unit,
    onSwitchToAssist: () -> Unit,
    bottomContentPadding: androidx.compose.ui.unit.Dp,
) {
    val p = LocalStrataPalette.current
    val devices by manager.devices.collectAsState()
    val settings by manager.settings.collectAsState()
    val hubStatus by manager.hubStatus.collectAsState()
    val updateState by manager.appUpdater.state.collectAsState()

    var searchQuery by remember { mutableStateOf("") }
    var showSearchBar by remember { mutableStateOf(false) }

    val filteredDevices = remember(devices, searchQuery) {
        val q = searchQuery.trim()
        if (q.isEmpty()) devices
        else devices.filter {
            it.hostName.contains(q, ignoreCase = true) ||
                it.gpuName.contains(q, ignoreCase = true) ||
                it.deviceCode.contains(q, ignoreCase = true)
        }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        // Top Header Bar
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 12.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text("我的设备", fontSize = 24.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
                val summary = if (settings.groupCode.isNotBlank()) {
                    "设备空间已就绪 · ${devices.size} 台设备"
                } else {
                    "局域网 / USB 设备自动发现"
                }
                Text(summary, fontSize = 12.sp, color = p.textSecondary)
            }
            Row(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Surface(
                    shape = CircleShape,
                    color = p.brand.copy(alpha = 0.12f),
                    modifier = Modifier
                        .clip(CircleShape)
                        .clickable(onClick = onOpenSpaceSheet),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 11.dp, vertical = 7.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        Icon(
                            if (settings.groupCode.isNotBlank()) Icons.Rounded.Shield else Icons.Rounded.Add,
                            contentDescription = null,
                            tint = p.brand,
                            modifier = Modifier.size(15.dp),
                        )
                        Text(
                            if (settings.groupCode.isNotBlank()) "设备空间 (${devices.size})" else "加入空间",
                            color = p.brand,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
                IconButton(
                    onClick = { showSearchBar = !showSearchBar; if (!showSearchBar) searchQuery = "" },
                    modifier = Modifier
                        .size(36.dp)
                        .clip(CircleShape)
                        .background(p.surface2),
                ) {
                    Icon(Icons.Rounded.Search, contentDescription = "搜索设备", tint = p.textPrimary, modifier = Modifier.size(18.dp))
                }
                IconButton(
                    onClick = {
                        manager.restartGroupEngine()
                        manager.showToast("正在刷新局域网与设备空间")
                    },
                    modifier = Modifier
                        .size(36.dp)
                        .clip(CircleShape)
                        .background(p.surface2),
                ) {
                    Icon(Icons.Rounded.Refresh, contentDescription = "刷新", tint = p.textPrimary, modifier = Modifier.size(18.dp))
                }
                IconButton(
                    onClick = onScanAny,
                    modifier = Modifier
                        .size(36.dp)
                        .clip(CircleShape)
                        .background(p.brand),
                ) {
                    Icon(Icons.Rounded.QrCodeScanner, contentDescription = "扫码绑定", tint = Color.White, modifier = Modifier.size(18.dp))
                }
            }
        }

        AnimatedVisibility(visible = showSearchBar) {
            OutlinedTextField(
                value = searchQuery,
                onValueChange = { searchQuery = it },
                placeholder = { Text("搜索电脑名称、显卡或 9 位设备码") },
                singleLine = true,
                leadingIcon = { Icon(Icons.Rounded.Search, contentDescription = null) },
                trailingIcon = {
                    if (searchQuery.isNotEmpty()) {
                        IconButton(onClick = { searchQuery = "" }) {
                            Icon(Icons.Rounded.Close, contentDescription = "清除")
                        }
                    }
                },
                shape = RoundedCornerShape(14.dp),
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp)
                    .padding(bottom = 10.dp),
            )
        }

        // Subtle In-App Auto-Update Banner
        when (val u = updateState) {
            is AppUpdateState.Available,
            is AppUpdateState.Downloading,
            is AppUpdateState.NeedsInstallPermission,
            is AppUpdateState.ReadyToInstall -> {
                val rel = when (u) {
                    is AppUpdateState.Available -> u.release
                    is AppUpdateState.Downloading -> u.release
                    is AppUpdateState.NeedsInstallPermission -> u.release
                    is AppUpdateState.ReadyToInstall -> u.release
                    else -> null
                }
                if (rel != null) {
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp)
                            .padding(bottom = 10.dp),
                        shape = RoundedCornerShape(14.dp),
                        color = p.brand.copy(alpha = 0.10f),
                        border = BorderStroke(1.dp, p.brand.copy(alpha = 0.28f)),
                    ) {
                        Column(
                            modifier = Modifier.padding(12.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Icon(
                                        Icons.Rounded.SystemUpdate,
                                        contentDescription = null,
                                        tint = p.brand,
                                        modifier = Modifier.size(18.dp),
                                    )
                                    Column {
                                        Text(
                                            "发现新版本 v${rel.versionName}",
                                            fontSize = 13.sp,
                                            fontWeight = FontWeight.Bold,
                                            color = p.textPrimary,
                                        )
                                        Text(
                                            when (u) {
                                                is AppUpdateState.Downloading ->
                                                    "正在下载安装包 ${(u.progress * 100).toInt()}%"
                                                is AppUpdateState.NeedsInstallPermission ->
                                                    "需要开启“允许安装未知应用”权限"
                                                is AppUpdateState.ReadyToInstall ->
                                                    "安装包校验通过，点击继续安装"
                                                else -> rel.assetName
                                            },
                                            fontSize = 11.5.sp,
                                            color = p.textSecondary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                }
                                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                    TextButton(
                                        onClick = { manager.appUpdater.openReleasesPage(rel.htmlUrl) },
                                        contentPadding = PaddingValues(horizontal = 8.dp, vertical = 4.dp),
                                    ) {
                                        Text("GitHub", fontSize = 11.5.sp)
                                    }
                                    when (u) {
                                        is AppUpdateState.Available -> Button(
                                            onClick = { manager.appUpdater.downloadAndInstall(rel) },
                                            shape = RoundedCornerShape(10.dp),
                                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                                        ) { Text("立即更新", fontSize = 11.5.sp) }
                                        is AppUpdateState.NeedsInstallPermission -> Button(
                                            onClick = { manager.appUpdater.openInstallPermissionSettings() },
                                            shape = RoundedCornerShape(10.dp),
                                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                                        ) { Text("去授权", fontSize = 11.5.sp) }
                                        is AppUpdateState.ReadyToInstall -> Button(
                                            onClick = { manager.appUpdater.retryInstallIfReady() },
                                            shape = RoundedCornerShape(10.dp),
                                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                                        ) { Text("安装", fontSize = 11.5.sp) }
                                        is AppUpdateState.Downloading -> CircularProgressIndicator(
                                            modifier = Modifier.size(20.dp),
                                            strokeWidth = 2.dp,
                                            color = p.brand,
                                        )
                                        else -> Unit
                                    }
                                }
                            }
                            if (u is AppUpdateState.Downloading) {
                                LinearProgressIndicator(
                                    progress = { u.progress.coerceIn(0f, 1f) },
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(4.dp)
                                        .clip(CircleShape),
                                    color = p.brand,
                                )
                            }
                        }
                    }
                }
            }
            else -> Unit
        }

        // Custom Worker Error Highlight Banner (1:1 aligned with iOS HomeView.swift:445-472)
        val showWorkerError = settings.groupCode.isNotBlank() &&
            hubStatus != null &&
            hubStatus?.state == HubConnectionState.ERROR &&
            (hubStatus?.isCustomWorker == true || settings.workerUrl.isNotBlank())

        if (showWorkerError) {
            val hub = hubStatus!!
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp)
                    .padding(bottom = 10.dp),
                shape = RoundedCornerShape(14.dp),
                color = p.danger.copy(alpha = 0.12f),
                border = BorderStroke(1.dp, p.danger.copy(alpha = 0.30f)),
            ) {
                Row(
                    modifier = Modifier.padding(12.dp),
                    verticalAlignment = Alignment.Top,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Icon(
                        Icons.Rounded.Warning,
                        contentDescription = null,
                        tint = p.danger,
                        modifier = Modifier
                            .padding(top = 2.dp)
                            .size(18.dp),
                    )
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Text(
                            "自建信令 Worker 连接异常（${hub.state.label}）",
                            fontSize = 12.5.sp,
                            fontWeight = FontWeight.Bold,
                            color = p.textPrimary,
                        )
                        Text(
                            hub.detail?.takeIf { it.isNotBlank() }
                                ?: "请检查 Worker 地址、域名解析或 TLS 握手是否正常。",
                            fontSize = 11.5.sp,
                            color = p.textSecondary,
                        )
                    }
                    TextButton(
                        onClick = onSwitchToSettings,
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
                    ) {
                        Text("去检查", fontSize = 12.sp, fontWeight = FontWeight.Bold, color = p.danger)
                    }
                }
            }
        }

        BoxWithConstraints(modifier = Modifier.weight(1f).fillMaxWidth()) {
            val cols = when {
                maxWidth >= 960.dp -> 3
                maxWidth >= 600.dp -> 2
                else -> 1
            }

            if (filteredDevices.isEmpty()) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(horizontal = 18.dp, vertical = 16.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    StrataCard(
                        cornerRadius = 22.dp,
                        modifier = Modifier.fillMaxWidth(if (cols > 1) 0.72f else 1f),
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 22.dp, vertical = 34.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(14.dp),
                        ) {
                            StrataBrandBadge(size = 66.dp, cornerRadius = 17.dp)
                            Text(
                                if (searchQuery.isNotBlank()) "未找到匹配设备" else "还没有绑定的电脑",
                                fontSize = 19.sp,
                                fontWeight = FontWeight.Bold,
                                color = p.textPrimary,
                            )
                            Text(
                                if (searchQuery.isNotBlank()) {
                                    "请更换搜索关键词，或点击右上角刷新局域网。"
                                } else {
                                    "在 Windows 电脑上打开「Strata Remote」，用下方扫码即可 1 秒安全绑定，在家出门全自动高速直连。"
                                },
                                fontSize = 13.sp,
                                color = p.textSecondary,
                                textAlign = TextAlign.Center,
                                lineHeight = 19.sp,
                            )
                            Button(
                                onClick = onScanAny,
                                shape = CircleShape,
                                contentPadding = PaddingValues(horizontal = 24.dp, vertical = 12.dp),
                            ) {
                                Icon(Icons.Rounded.QrCodeScanner, contentDescription = null, modifier = Modifier.size(18.dp))
                                Spacer(Modifier.width(6.dp))
                                Text("扫一扫电脑二维码", fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                            }
                            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                                TextButton(onClick = onOpenSpaceSheet) {
                                    Text(
                                        if (settings.groupCode.isNotBlank()) "管理设备空间" else "加入已有设备空间",
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                }
                                TextButton(onClick = onSwitchToAssist) {
                                    Text("9 位码 / 手动 IP 直连", fontWeight = FontWeight.SemiBold, color = p.textSecondary)
                                }
                            }
                        }
                    }
                }
            } else {
                LazyVerticalGrid(
                    columns = GridCells.Fixed(cols),
                    contentPadding = PaddingValues(
                        start = 16.dp,
                        end = 16.dp,
                        top = 4.dp,
                        bottom = bottomContentPadding,
                    ),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    items(filteredDevices, key = { it.deviceId }) { dev ->
                        DeviceCardItem(
                            device = dev,
                            onConnect = { manager.connectGroupDevice(dev, headless = false) },
                            onViewOnly = { onViewOnlyDevice(dev) },
                            onOpenTools = { manager.connectGroupDevice(dev, headless = true) },
                            onWol = { manager.sendWol(dev) },
                            onOpenDetail = { onInspectDevice(dev) },
                            onKickFromGroup = if (dev.source.hasGroup) {
                                { manager.removeGroupCard(dev.deviceId) }
                            } else {
                                null
                            },
                        )
                    }
                    item(span = { GridItemSpan(cols) }) {
                        Spacer(Modifier.height(6.dp))
                    }
                }
            }
        }
    }
}

@Composable
private fun RemoteAssistTab(
    manager: StrataSessionManager,
    onRequestStartAssistCapture: () -> Unit,
    onScanAssist: ((QrJoinPayload) -> Unit) -> Unit,
    onHandleGroupJoin: (QrJoinPayload.GroupSpace) -> Unit,
    bottomContentPadding: androidx.compose.ui.unit.Dp,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    val assistState by manager.assistView.collectAsState()
    val a11yEnabled by manager.assistAccessibilityEnabled.collectAsState()
    val legacyPeers by manager.legacyLanAssistPeers.collectAsState()
    val settings by manager.settings.collectAsState()
    val devices by manager.devices.collectAsState()

    var assistCode9 by remember { mutableStateOf("") }
    var assistPin by remember { mutableStateOf("") }

    var showManualAdvanced by remember { mutableStateOf(false) }
    var manualHost by remember { mutableStateOf("") }
    var manualPort by remember { mutableStateOf("47990") }
    var manualPin by remember { mutableStateOf("") }
    var manualKeyOrFp by remember { mutableStateOf("") }

    var mobileAssistHost by remember { mutableStateOf("") }
    var mobileAssistFp by remember { mutableStateOf("") }
    var mobileAssistPin by remember { mutableStateOf("") }

    fun resolveDirectEd25519Hex(rawInput: String): Pair<Boolean, String> {
        val clean = rawInput.trim()
        if (clean.isEmpty()) return true to ""
        if (Regex("^[0-9A-Fa-f]{64}$").matches(clean)) return true to clean.lowercase()
        if (Regex("^[0-9A-Fa-f]{16}$").matches(clean)) {
            val targetFp = clean.uppercase()
            val match = devices.firstOrNull { dev ->
                val hex = dev.ed25519Hex.trim()
                if (!Regex("^[0-9A-Fa-f]{64}$").matches(hex)) return@firstOrNull false
                val keyBytes = ByteArray(32) { i -> hex.substring(i * 2, i * 2 + 2).toInt(16).toByte() }
                val sha = MessageDigest.getInstance("SHA-256").digest(keyBytes)
                val fp = sha.take(8).joinToString("") { "%02X".format(it) }
                fp == targetFp
            }
            if (match != null) return true to match.ed25519Hex.lowercase()
            return false to ""
        }
        return false to ""
    }

    val (keyOrFpValid, resolvedHex) = remember(manualKeyOrFp, devices) { resolveDirectEd25519Hex(manualKeyOrFp) }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 12.dp, bottom = bottomContentPadding),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        item {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text("远程协助", fontSize = 24.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
                Text("通过 9 位设备码或扫码快速协助电脑，或共享本机屏幕接受协助", fontSize = 12.sp, color = p.textSecondary)
            }
        }

        // Card 1: 扫一扫快速识别
        item {
            StrataCard(
                cornerRadius = 18.dp,
                modifier = Modifier.clickable {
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
                            is QrJoinPayload.GroupSpace -> onHandleGroupJoin(parsed)
                        }
                    }
                },
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(50.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .background(p.brand),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(Icons.Rounded.QrCodeScanner, contentDescription = null, tint = Color.White, modifier = Modifier.size(26.dp))
                    }
                    Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                        Text("扫一扫电脑端二维码（推荐）", fontSize = 15.5.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
                        Text(
                            "支持设备空间码、恢复 JSON、一次性协助码与安卓互助码",
                            fontSize = 12.sp,
                            color = p.textSecondary,
                        )
                    }
                    Icon(Icons.Rounded.ChevronRight, contentDescription = null, tint = p.textSecondary)
                }
            }
        }

        // Card 2: 9-digit PIN remote assist
        item {
            StrataCard(cornerRadius = 18.dp) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(18.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("通过 9 位设备码远程协助电脑", fontWeight = FontWeight.Bold, fontSize = 16.sp, color = p.textPrimary)
                    Text("输入对方电脑端显示的 9 位设备码与一次性 PIN / 固定访问密码", fontSize = 12.sp, color = p.textSecondary)

                    OutlinedTextField(
                        value = assistCode9,
                        onValueChange = { assistCode9 = it.filter { ch -> ch.isDigit() }.take(9) },
                        label = { Text("9 位设备码（如 937676976）") },
                        supportingText = if (assistCode9.length == 9) {
                            { Text("已格式化：${formatDeviceCode(assistCode9)}", fontFamily = FontFamily.Monospace) }
                        } else null,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )
                    OutlinedTextField(
                        value = assistPin,
                        onValueChange = { assistPin = it.take(16) },
                        label = { Text("6 位一次性 PIN / 固定访问密码") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )

                    Button(
                        onClick = { manager.connectPinAssist(assistCode9, assistPin) },
                        enabled = assistCode9.length == 9 && assistPin.isNotBlank(),
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text("立即协助连接", fontWeight = FontWeight.SemiBold)
                    }
                }
            }
        }

        // Card 3: 本机作为被协助端 (AssistCaptureService + AssistGestureService 100% preserved!)
        item {
            StrataCard(
                cornerRadius = 18.dp,
                borderColor = if (assistState.running) p.online.copy(alpha = 0.55f) else p.border,
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(18.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text("本机安卓被协助（屏幕共享）", fontWeight = FontWeight.Bold, fontSize = 16.sp, color = p.textPrimary)
                            Text("共享本机安卓画面，并授权对方远程点击与滑动手势", fontSize = 12.sp, color = p.textSecondary)
                        }
                        Surface(
                            shape = CircleShape,
                            color = (if (assistState.running) p.online else p.surface2).copy(alpha = 0.18f),
                        ) {
                            Text(
                                if (assistState.running) "共享中" else "未开启",
                                color = if (assistState.running) p.online else p.textSecondary,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Bold,
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
                            )
                        }
                    }

                    // Accessibility permission status row
                    Surface(
                        shape = RoundedCornerShape(12.dp),
                        color = p.surface2,
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(12.dp))
                            .clickable {
                                context.startActivity(
                                    Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)
                                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                                )
                            },
                    ) {
                        Row(
                            modifier = Modifier.padding(12.dp),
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
                                    Text("远程触控无障碍授权", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = p.textPrimary)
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
                                fontWeight = FontWeight.Bold,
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
                            Text("开启本机屏幕共享", fontWeight = FontWeight.SemiBold)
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
                                        modifier = Modifier
                                            .size(108.dp)
                                            .clip(RoundedCornerShape(10.dp)),
                                    )
                                }
                                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                    Text("一次性 PIN：${assistState.pin}", fontWeight = FontWeight.Bold, fontSize = 16.sp, color = p.cyan)
                                    Text("局域网地址：${assistState.address}", fontSize = 11.sp, color = p.textSecondary)
                                    Text("安全指纹：${assistState.fingerprint}", fontSize = 11.sp, fontFamily = FontFamily.Monospace, color = p.textSecondary)
                                }
                            }
                        }

                        val reqId = assistState.requestId
                        if (reqId != null) {
                            Surface(
                                shape = RoundedCornerShape(14.dp),
                                color = p.brand.copy(alpha = 0.14f),
                                border = BorderStroke(1.dp, p.brand.copy(alpha = 0.45f)),
                            ) {
                                Column(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(12.dp),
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
                            StrataSettingToggleRow(
                                title = "允许对方控制本机触控",
                                subtitle = if (assistState.inputPossible) "无障碍已激活，可随时一键关闭" else "需先开启上方无障碍权限",
                                checked = assistState.controlling,
                                enabled = assistState.inputPossible,
                                onCheckedChange = { AssistCaptureService.control(it) },
                            )
                        }

                        OutlinedButton(
                            onClick = { AssistCaptureService.stopSharing() },
                            modifier = Modifier.fillMaxWidth(),
                            colors = ButtonDefaults.outlinedButtonColors(contentColor = p.danger),
                            border = BorderStroke(1.dp, p.danger.copy(alpha = 0.4f)),
                            shape = RoundedCornerShape(12.dp),
                        ) {
                            Icon(Icons.AutoMirrored.Rounded.StopScreenShare, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("一键停止屏幕共享", fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
            }
        }

        // Card 4: 控制其他安卓手机（同局域网）
        item {
            StrataCard(cornerRadius = 18.dp) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(18.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Text("控制其他安卓手机（同局域网）", fontWeight = FontWeight.Bold, fontSize = 15.5.sp, color = p.textPrimary)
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

        // Card 5: Manual IP / DDNS Direct Connect (64-hex ed25519Hex or 16-hex fingerprint; ZERO deprecated token field)
        item {
            StrataCard(cornerRadius = 18.dp) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(18.dp),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable { showManualAdvanced = !showManualAdvanced },
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text("手动 IP / DDNS 直连（高级）", fontWeight = FontWeight.Bold, fontSize = 15.5.sp, color = p.textPrimary)
                            Text("支持公网 IPv6、DDNS 与 64 位 Ed25519 公钥 / 16 位指纹校验", fontSize = 11.5.sp, color = p.textSecondary)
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
                                                manualKeyOrFp = preset.ed25519Hex
                                            },
                                    ) {
                                        Row(
                                            modifier = Modifier.padding(10.dp),
                                            horizontalArrangement = Arrangement.SpaceBetween,
                                        ) {
                                            Text("${preset.host}:${preset.port}", fontSize = 13.sp, color = p.textPrimary)
                                            Text("点击填入", fontSize = 11.sp, color = p.brand, fontWeight = FontWeight.SemiBold)
                                        }
                                    }
                                }
                            }

                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                OutlinedTextField(
                                    value = manualHost,
                                    onValueChange = { manualHost = it },
                                    label = { Text("IP / IPv6 / DDNS 域名") },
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

                            OutlinedTextField(
                                value = manualPin,
                                onValueChange = { manualPin = it },
                                label = { Text("访问密码 / 6 位 PIN（可选）") },
                                singleLine = true,
                                modifier = Modifier.fillMaxWidth(),
                                shape = RoundedCornerShape(12.dp),
                            )

                            OutlinedTextField(
                                value = manualKeyOrFp,
                                onValueChange = { manualKeyOrFp = it },
                                label = { Text("64 位 Ed25519 公钥或 16 位指纹（可选）") },
                                isError = !keyOrFpValid,
                                supportingText = if (!keyOrFpValid) {
                                    { Text("未匹配到已知设备的 16 位指纹，请直接填写 64 位 Ed25519 公钥", color = p.danger) }
                                } else null,
                                singleLine = true,
                                modifier = Modifier.fillMaxWidth(),
                                shape = RoundedCornerShape(12.dp),
                            )

                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                Button(
                                    onClick = {
                                        manager.connectManualHost(
                                            host = manualHost,
                                            port = manualPort.toIntOrNull() ?: 47990,
                                            pin = manualPin,
                                            ed25519Hex = resolvedHex,
                                            headless = false,
                                        )
                                    },
                                    enabled = manualHost.isNotBlank() && keyOrFpValid,
                                    modifier = Modifier.weight(1f),
                                    shape = RoundedCornerShape(12.dp),
                                ) { Text("直连桌面") }

                                OutlinedButton(
                                    onClick = {
                                        manager.connectManualHost(
                                            host = manualHost,
                                            port = manualPort.toIntOrNull() ?: 47990,
                                            pin = manualPin,
                                            ed25519Hex = resolvedHex,
                                            headless = true,
                                        )
                                    },
                                    enabled = manualHost.isNotBlank() && keyOrFpValid,
                                    shape = RoundedCornerShape(12.dp),
                                ) { Text("仅文件/终端") }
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
            modifier = Modifier
                .fillMaxWidth()
                .padding(12.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(peer.name, fontWeight = FontWeight.Medium, color = p.textPrimary, fontSize = 13.sp)
                Text("${peer.host}:${peer.port}", color = p.textSecondary, fontSize = 11.sp, fontFamily = FontFamily.Monospace)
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

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SettingsTab(
    manager: StrataSessionManager,
    onOpenSpaceSheet: () -> Unit,
    onReopenOnboarding: () -> Unit,
    bottomContentPadding: androidx.compose.ui.unit.Dp,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    val settings by manager.settings.collectAsState()
    val devices by manager.devices.collectAsState()
    val hubStatus by manager.hubStatus.collectAsState()
    val isTestingWorker by manager.isTestingWorker.collectAsState()
    val workerTestResult by manager.workerTestResult.collectAsState()
    val diagRunning by manager.diagRunning.collectAsState()
    val diagReport by manager.diagReport.collectAsState()

    var workerUrlEdit by remember(settings.workerUrl) { mutableStateOf(settings.workerUrl) }
    var assistWorkerUrlEdit by remember(settings.assistWorkerUrl) { mutableStateOf(settings.assistWorkerUrl) }
    var turnEnabled by remember(settings.customTurn) { mutableStateOf(settings.customTurn.enabled) }
    var turnUrls by remember(settings.customTurn) { mutableStateOf(settings.customTurn.urls.joinToString("\n")) }
    var turnUser by remember(settings.customTurn) { mutableStateOf(settings.customTurn.username) }
    var turnPass by remember(settings.customTurn) { mutableStateOf(settings.customTurn.credential) }

    var showWorkerGuide by remember { mutableStateOf(false) }
    var showCoturnGuide by remember { mutableStateOf(false) }
    var showNetworkCaveats by remember { mutableStateOf(false) }
    val updateState by manager.appUpdater.state.collectAsState()

    val dockerCoturnSample = """
        docker run -d --name strata-turn --restart unless-stopped --network host \
          coturn/coturn -n --log-file=stdout --lt-cred-mech \
          --user=strata:your-strong-secret \
          --realm=turn.example.com --listening-port=3478 --tls-listening-port=443
    """.trimIndent()

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 12.dp, bottom = bottomContentPadding),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        item {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text("设置", fontSize = 24.sp, fontWeight = FontWeight.Bold, color = p.textPrimary)
                Text("私有信令 Worker、v5 网络诊断、画质与操控偏好", fontSize = 12.sp, color = p.textSecondary)
            }
        }

        // 1. Device Space Quick Entry
        item {
            StrataSectionLabel("我的设备空间")
            Spacer(Modifier.height(6.dp))
            StrataCard(
                cornerRadius = 18.dp,
                modifier = Modifier.clickable(onClick = onOpenSpaceSheet),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                        Text(
                            if (settings.groupCode.isNotBlank()) "管理设备空间（${devices.size} 台设备）" else "创建或加入设备空间",
                            fontSize = 15.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p.textPrimary,
                        )
                        Text(
                            if (settings.groupCode.isNotBlank()) "查看恢复码、二维码、空间成员与密钥重置" else "跨网自动加密同步电脑名片与直连线路",
                            fontSize = 12.sp,
                            color = p.textSecondary,
                        )
                    }
                    Icon(Icons.Rounded.ChevronRight, contentDescription = null, tint = p.textSecondary)
                }
            }
        }

        // 2. Private Signal Worker (1:1 aligned with iOS v5.1.0!)
        item {
            StrataSectionLabel("私有信令 Worker（可选）")
            Spacer(Modifier.height(6.dp))
            StrataCard(cornerRadius = 18.dp) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(11.dp),
                ) {
                    // Live Hub Status Row
                    val statusDot = when {
                        hubStatus == null -> p.offlineBadge
                        hubStatus!!.isConnected -> p.online
                        hubStatus!!.state == HubConnectionState.ERROR -> p.danger
                        else -> p.warn
                    }
                    val statusTitle = when {
                        hubStatus == null -> if (settings.groupCode.isBlank()) {
                            "未加入设备空间（默认内置加密信令）"
                        } else {
                            "信令连接状态等待中"
                        }
                        else -> {
                            val prefix = if (hubStatus!!.isCustomWorker) "自建 Worker" else "内置加密信令"
                            "$prefix · ${hubStatus!!.state.label}"
                        }
                    }

                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(9.dp)
                                    .clip(CircleShape)
                                    .background(statusDot),
                            )
                            Text(statusTitle, fontSize = 14.sp, fontWeight = FontWeight.SemiBold, color = p.textPrimary)
                        }
                        hubStatus?.worker?.takeIf { it.isNotBlank() }?.let { w ->
                            Text(w, fontSize = 11.sp, fontFamily = FontFamily.Monospace, color = p.textSecondary)
                        }
                        hubStatus?.detail?.takeIf { it.isNotBlank() }?.let { detail ->
                            Text(detail, fontSize = 12.sp, color = p.danger)
                        }
                    }

                    HorizontalDivider(color = p.border)

                    Text("99% 的用户可以留空，免费使用内置加密信令服务。", fontSize = 12.5.sp, color = p.textSecondary)

                    OutlinedTextField(
                        value = workerUrlEdit,
                        onValueChange = {
                            workerUrlEdit = it
                            manager.clearWorkerTestResult()
                        },
                        label = { Text("设备空间同步 Worker 地址（留空用默认）") },
                        placeholder = { Text("https://signal.your-domain.com") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )

                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        if (settings.groupCode.isNotBlank()) {
                            Button(
                                onClick = {
                                    val clean = StrataProtocolConstants.sanitizeWorkerUrl(workerUrlEdit)
                                    workerUrlEdit = clean
                                    manager.updateSettings({ it.copy(workerUrl = clean) }, restartGroup = true)
                                    manager.showToast("已应用 Worker 配置并重连设备空间")
                                },
                                shape = RoundedCornerShape(12.dp),
                                modifier = Modifier.weight(1f),
                            ) {
                                Text("应用并重连设备空间", fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }

                        OutlinedButton(
                            onClick = { manager.testWorkerConnectivity(workerUrlEdit) },
                            enabled = !isTestingWorker,
                            shape = RoundedCornerShape(12.dp),
                            modifier = Modifier.weight(1f),
                        ) {
                            if (isTestingWorker) {
                                CircularProgressIndicator(modifier = Modifier.size(15.dp), strokeWidth = 2.dp)
                                Spacer(Modifier.width(6.dp))
                                Text("测试中…", fontSize = 12.sp)
                            } else {
                                Icon(Icons.Rounded.Bolt, contentDescription = null, tint = p.brand, modifier = Modifier.size(17.dp))
                                Spacer(Modifier.width(4.dp))
                                Text("一键测试 Worker 连通性", fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }
                    }

                    // Worker Test Result Card
                    workerTestResult?.let { res ->
                        val resColor = if (res.ok) p.online else p.danger
                        Surface(
                            shape = RoundedCornerShape(12.dp),
                            color = resColor.copy(alpha = 0.10f),
                            border = BorderStroke(1.dp, resColor.copy(alpha = 0.30f)),
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Column(
                                modifier = Modifier.padding(11.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Row(
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    ) {
                                        Icon(
                                            if (res.ok) Icons.Rounded.CheckCircle else Icons.Rounded.Cancel,
                                            contentDescription = null,
                                            tint = resColor,
                                            modifier = Modifier.size(16.dp),
                                        )
                                        Text(
                                            if (res.ok) "连通正常" else "连通失败",
                                            color = resColor,
                                            fontSize = 12.5.sp,
                                            fontWeight = FontWeight.Bold,
                                        )
                                    }
                                    res.rttMs?.let { rtt ->
                                        Text(
                                            "${rtt.toInt()} ms",
                                            color = p.textSecondary,
                                            fontSize = 12.sp,
                                            fontFamily = FontFamily.Monospace,
                                        )
                                    }
                                }
                                Text(
                                    res.message,
                                    color = if (res.ok) p.textPrimary else p.danger,
                                    fontSize = 12.sp,
                                )
                            }
                        }
                    }

                    OutlinedTextField(
                        value = assistWorkerUrlEdit,
                        onValueChange = { assistWorkerUrlEdit = it },
                        label = { Text("远程协助 9 位码信令地址（留空用默认）") },
                        singleLine = true,
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    )

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        TextButton(
                            onClick = {
                                val cleanAssist = StrataProtocolConstants.sanitizeWorkerUrl(assistWorkerUrlEdit)
                                assistWorkerUrlEdit = cleanAssist
                                manager.updateSettings({ it.copy(assistWorkerUrl = cleanAssist) })
                                manager.showToast("已保存远程协助信令地址")
                            },
                        ) {
                            Text("保存协助信令地址", fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                        }
                        TextButton(
                            onClick = {
                                val uri = Uri.parse(
                                    "https://deploy.workers.cloudflare.com/?url=https://github.com/suuk324/StrataRemote/tree/main/workers/signal-worker",
                                )
                                runCatching { context.startActivity(Intent(Intent.ACTION_VIEW, uri)) }
                            },
                        ) {
                            Text("Cloudflare 一键部署", fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                            Spacer(Modifier.width(4.dp))
                            Icon(Icons.AutoMirrored.Rounded.OpenInNew, contentDescription = null, modifier = Modifier.size(14.dp))
                        }
                    }

                    HorizontalDivider(color = p.border)

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable { showWorkerGuide = !showWorkerGuide },
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            "3 分钟免费自建私人信令中心（两种零门槛方式）",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p.brand,
                            modifier = Modifier.weight(1f),
                        )
                        Icon(
                            if (showWorkerGuide) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                            contentDescription = null,
                            tint = p.brand,
                        )
                    }

                    AnimatedVisibility(visible = showWorkerGuide) {
                        val cliCmd = "git clone https://github.com/suuk324/StrataRemote.git\ncd StrataRemote/workers/signal-worker\nnpm install\nnpx wrangler deploy"
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(12.dp))
                                .background(p.surface2)
                                .padding(12.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text("仅转发端到端加密握手信令与在线名片，绝不经过桌面视频与文件流量。", fontSize = 11.5.sp, color = p.textSecondary)
                            Text("方式一：命令行 4 行部署（推荐）：", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = p.textPrimary)
                            Text(cliCmd, fontSize = 11.sp, fontFamily = FontFamily.Monospace, color = p.cyan)
                            OutlinedButton(
                                onClick = {
                                    val cm = context.getSystemService(ClipboardManager::class.java)
                                    cm?.setPrimaryClip(ClipData.newPlainText("WorkerCmd", cliCmd))
                                    manager.showToast("已复制 Worker 部署命令")
                                },
                                shape = RoundedCornerShape(10.dp),
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
                            ) {
                                Icon(Icons.Rounded.ContentCopy, contentDescription = null, modifier = Modifier.size(15.dp))
                                Spacer(Modifier.width(5.dp))
                                Text("复制 Worker 部署命令", fontSize = 11.5.sp)
                            }
                            HorizontalDivider(color = p.border)
                            Text("方式二：零命令行网页一键导入 GitHub：", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = p.textPrimary)
                            Text(
                                "1. Fork suuk324/StrataRemote 到自己的 GitHub 账号。\n" +
                                    "2. 在 Cloudflare Workers & Pages 导入 Fork，Root directory 填 workers/signal-worker 点击 Deploy。\n" +
                                    "3. 若国内直连 *.workers.dev 受限，可在 Worker Domains 绑定自己的域名。",
                                fontSize = 11.5.sp,
                                color = p.textSecondary,
                                lineHeight = 17.sp,
                            )
                        }
                    }
                }
            }
        }

        // 3. One-Click v5 Network Diagnostics + Cloudflare / Custom TURN
        item {
            StrataSectionLabel("网络诊断与 TURN 中继")
            Spacer(Modifier.height(6.dp))
            StrataCard(cornerRadius = 18.dp) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column {
                            Text("一键 v5 网络诊断", fontWeight = FontWeight.Bold, fontSize = 15.5.sp, color = p.textPrimary)
                            Text("NAT 类型、IPv6、USB、STUN 与中继连通体检", fontSize = 12.sp, color = p.textSecondary)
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
                            CircularProgressIndicator(modifier = Modifier.size(16.dp), color = Color.White, strokeWidth = 2.dp)
                            Spacer(Modifier.width(8.dp))
                            Text("正在检测 STUN / IPv6 / USB / TURN…")
                        } else {
                            Icon(Icons.Rounded.Refresh, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("一键开始网络诊断（大白话报告）")
                        }
                    }

                    diagReport?.let { rep ->
                        DiagReportCard(rep)
                    }

                    HorizontalDivider(color = p.border)

                    StrataSettingToggleRow(
                        title = "Cloudflare TURN / 自建 coturn 中继",
                        subtitle = "仅对称 NAT4 或严格公司内网直连失败时作为保底通道",
                        checked = turnEnabled,
                        onCheckedChange = { turnEnabled = it },
                    )

                    AnimatedVisibility(visible = turnEnabled) {
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedTextField(
                                value = turnUrls,
                                onValueChange = { turnUrls = it },
                                label = { Text("TURN 服务器地址（每行一个）") },
                                placeholder = { Text("turn:turn.cloudflare.com:3478?transport=udp") },
                                minLines = 2,
                                maxLines = 4,
                                modifier = Modifier.fillMaxWidth(),
                                shape = RoundedCornerShape(12.dp),
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                OutlinedTextField(
                                    value = turnUser,
                                    onValueChange = { turnUser = it },
                                    label = { Text("TURN 用户名") },
                                    singleLine = true,
                                    modifier = Modifier.weight(1f),
                                    shape = RoundedCornerShape(12.dp),
                                )
                                OutlinedTextField(
                                    value = turnPass,
                                    onValueChange = { turnPass = it },
                                    label = { Text("Credential 密钥") },
                                    visualTransformation = PasswordVisualTransformation(),
                                    singleLine = true,
                                    modifier = Modifier.weight(1f),
                                    shape = RoundedCornerShape(12.dp),
                                )
                            }

                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable { showCoturnGuide = !showCoturnGuide }
                                    .padding(vertical = 4.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text("查看 Cloudflare TURN 1TB 免费申请 & Docker coturn 命令", fontSize = 12.sp, color = p.brand, fontWeight = FontWeight.SemiBold)
                                Icon(
                                    if (showCoturnGuide) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                                    contentDescription = null,
                                    tint = p.brand,
                                )
                            }

                            AnimatedVisibility(visible = showCoturnGuide) {
                                Surface(
                                    shape = RoundedCornerShape(12.dp),
                                    color = p.surface2,
                                    border = BorderStroke(1.dp, p.border),
                                ) {
                                    Column(modifier = Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                        Text(
                                            "1. Cloudflare Calls 免费 TURN（每月 1TB）：登录 dash.cloudflare.com → Calls → TURN Keys 创建密钥，填入上方即可。",
                                            fontSize = 11.5.sp,
                                            color = p.textSecondary,
                                        )
                                        Text("2. 自有 VPS 一行 Docker 启动 coturn（放行 3478/443）：", fontSize = 11.5.sp, color = p.textPrimary, fontWeight = FontWeight.Medium)
                                        Text(dockerCoturnSample, fontSize = 10.5.sp, fontFamily = FontFamily.Monospace, color = p.cyan)
                                        TextButton(
                                            onClick = {
                                                val cm = context.getSystemService(ClipboardManager::class.java)
                                                cm?.setPrimaryClip(ClipData.newPlainText("CoturnDocker", dockerCoturnSample))
                                                manager.showToast("已复制 Docker coturn 启动命令")
                                            },
                                        ) {
                                            Text("复制 Docker 启动命令", fontSize = 11.5.sp)
                                        }
                                    }
                                }
                            }
                        }
                    }

                    Button(
                        onClick = {
                            val parsedUrls = turnUrls.lines()
                                .flatMap { it.split(',') }
                                .map { it.trim() }
                                .filter { it.isNotEmpty() }
                            val cleanWorker = StrataProtocolConstants.sanitizeWorkerUrl(workerUrlEdit)
                            val cleanAssist = StrataProtocolConstants.sanitizeWorkerUrl(assistWorkerUrlEdit)
                            workerUrlEdit = cleanWorker
                            assistWorkerUrlEdit = cleanAssist
                            manager.updateSettings(
                                { s ->
                                    s.copy(
                                        workerUrl = cleanWorker,
                                        assistWorkerUrl = cleanAssist,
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
                            manager.showToast("网络与中继配置已加密保存")
                        },
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text("保存网络与中继配置", fontWeight = FontWeight.SemiBold)
                    }
                }
            }
        }

        // 3.5 Collapsible Signaling & TURN Caveats Card
        item {
            StrataCard(cornerRadius = 18.dp) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable { showNetworkCaveats = !showNetworkCaveats },
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            "信令中心 & TURN 中继使用前必读 / 常见坑点",
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = p.brand,
                            modifier = Modifier.weight(1f),
                        )
                        Icon(
                            if (showNetworkCaveats) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                            contentDescription = null,
                            tint = p.brand,
                        )
                    }
                    AnimatedVisibility(visible = showNetworkCaveats) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(12.dp))
                                .background(p.surface2)
                                .padding(12.dp),
                            verticalArrangement = Arrangement.spacedBy(7.dp),
                        ) {
                            Text(
                                "1. 默认公共信令 (EMQX)：零配置即用，但受公共服务器可用性与高峰期波动影响。",
                                fontSize = 12.sp,
                                color = p.textPrimary,
                                lineHeight = 17.sp,
                            )
                            Text(
                                "2. 自建 Cloudflare Worker 私人信令：国内直连 *.workers.dev 极易被阻断（TLS 重置），国内使用务必在 Cloudflare 绑定自定义域名；且同一设备空间内的全部设备（电脑/iOS/Android）必须填写完全一致的 Worker 地址，否则互相看不到在线状态。",
                                fontSize = 12.sp,
                                color = p.textPrimary,
                                lineHeight = 17.sp,
                            )
                            Text(
                                "3. 无 TURN 纯 P2P 直连：完全免费、延迟最低，支持家用宽带 ↔ 5G 穿透；但双端均为严格对称 NAT（如校园网/公司内网 ↔ 5G）时无法直连，必须配置 TURN 中继。",
                                fontSize = 12.sp,
                                color = p.textPrimary,
                                lineHeight = 17.sp,
                            )
                            Text(
                                "4. Cloudflare Calls TURN vs 自建国内 coturn：Cloudflare 每月免费 1TB 但节点在海外、走中继延迟较高；追求低延迟中继需自建国内 VPS coturn。",
                                fontSize = 12.sp,
                                color = p.textPrimary,
                                lineHeight = 17.sp,
                            )
                            Text(
                                "5. 隐私幕布边界提示：Windows UAC 管理员提权弹窗位于系统安全桌面，应用级隐私幕布无法遮挡 UAC 弹窗。",
                                fontSize = 12.sp,
                                color = p.textSecondary,
                                lineHeight = 17.sp,
                            )
                        }
                    }
                }
            }
        }

        // 4. 串流画质与操控偏好
        item {
            StrataSectionLabel("串流画质与操控偏好")
            Spacer(Modifier.height(6.dp))
            StrataCard(cornerRadius = 18.dp) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("默认帧步调模式", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        FramePacingMode.entries.forEach { mode ->
                            FilterChip(
                                selected = settings.framePacingMode == mode,
                                onClick = { manager.setFramePacingMode(mode) },
                                label = { Text(mode.label, fontSize = 12.sp) },
                            )
                        }
                    }

                    StrataSettingToggleRow(
                        title = "默认开启真 4:4:4 无损文字色彩",
                        subtitle = "若设备硬件不支持，串流时将自动回落并同步关闭",
                        checked = settings.trueColor444,
                        onCheckedChange = { v -> manager.updateSettings({ it.copy(trueColor444 = v) }) },
                    )

                    StrataSettingToggleRow(
                        title = "进入后台自动画中画 (PiP)",
                        subtitle = "切出 App 时自动收缩为悬浮小窗继续观看",
                        checked = settings.autoEnterPip,
                        onCheckedChange = { v -> manager.updateSettings({ it.copy(autoEnterPip = v) }) },
                    )

                    HorizontalDivider(color = p.border)

                    Text("进远控默认屏幕方向", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
                    Row(
                        modifier = Modifier.horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        StreamOrientationMode.entries.forEach { mode ->
                            FilterChip(
                                selected = settings.streamOrientationMode == mode,
                                onClick = { manager.setStreamOrientationMode(mode) },
                                label = { Text(mode.label, fontSize = 12.sp) },
                            )
                        }
                    }

                    Text("默认操控模式", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
                    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        TouchControlMode.entries.forEach { mode ->
                            FilterChip(
                                selected = settings.touchMode == mode,
                                onClick = { manager.updateSettings({ it.copy(touchMode = mode) }) },
                                label = { Text(mode.label, fontSize = 11.5.sp) },
                            )
                        }
                    }

                    Text("画面适配比例", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        AspectScaleMode.entries.forEach { am ->
                            FilterChip(
                                selected = settings.aspectMode == am,
                                onClick = { manager.updateSettings({ it.copy(aspectMode = am) }) },
                                label = { Text(am.label, fontSize = 12.sp) },
                            )
                        }
                    }

                    Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                        Text("触控板指针灵敏度", fontSize = 13.sp, color = p.textPrimary)
                        Text(String.format("%.2fx", settings.trackpadSensitivity), fontSize = 12.sp, fontFamily = FontFamily.Monospace, color = p.brand)
                    }
                    Slider(
                        value = settings.trackpadSensitivity,
                        onValueChange = { v -> manager.updateSettings({ it.copy(trackpadSensitivity = v) }) },
                        valueRange = 0.4f..3.5f,
                        colors = SliderDefaults.colors(activeTrackColor = p.brand),
                    )

                    StrataSettingToggleRow(
                        title = "连入桌面后自动静音电脑扬声器",
                        subtitle = "声音专注本机输出，断开时自动恢复",
                        checked = settings.autoMuteHost,
                        onCheckedChange = { v -> manager.updateSettings({ it.copy(autoMuteHost = v) }) },
                    )
                    StrataSettingToggleRow(
                        title = "双指捏合自由缩放画面",
                        subtitle = "高分屏查看小文字与精细菜单时放大视图",
                        checked = settings.pinchZoomEnabled,
                        onCheckedChange = { v -> manager.updateSettings({ it.copy(pinchZoomEnabled = v) }) },
                    )
                    StrataSettingToggleRow(
                        title = "双指自然滚动方向",
                        checked = settings.naturalScrolling,
                        onCheckedChange = { v -> manager.updateSettings({ it.copy(naturalScrolling = v) }) },
                    )
                    StrataSettingToggleRow(
                        title = "外接键盘 Command / Meta 映射为 Windows 键",
                        checked = settings.cmdMapsToWin,
                        onCheckedChange = { v -> manager.updateSettings({ it.copy(cmdMapsToWin = v) }) },
                    )
                    StrataSettingToggleRow(
                        title = "外接键盘 Fn 映射为 Esc",
                        checked = settings.fnMapsToEsc,
                        onCheckedChange = { v -> manager.updateSettings({ it.copy(fnMapsToEsc = v) }) },
                    )
                }
            }
        }

        // 5. Appearance & About
        item {
            StrataSectionLabel("外观主题与关于")
            Spacer(Modifier.height(6.dp))
            StrataCard(cornerRadius = 18.dp) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Text("界面主题", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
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

                    // App Auto-Update Card
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    "应用更新",
                                    fontWeight = FontWeight.SemiBold,
                                    fontSize = 14.sp,
                                    color = p.textPrimary,
                                )
                                Text(
                                    when (val u = updateState) {
                                        is AppUpdateState.Checking -> "正在检查 GitHub 最新版本…"
                                        is AppUpdateState.UpToDate -> "已是最新版本 v${u.currentVersion}"
                                        is AppUpdateState.Available -> "发现新版本 v${u.release.versionName} (${u.release.assetName})"
                                        is AppUpdateState.Downloading ->
                                            "正在下载 ${(u.progress * 100).toInt()}% (${FilePathGuard.formatBytes(u.downloadedBytes)} / ${FilePathGuard.formatBytes(u.totalBytes)})"
                                        is AppUpdateState.NeedsInstallPermission ->
                                            "已下载 v${u.release.versionName}，需开启“允许安装未知应用”权限"
                                        is AppUpdateState.ReadyToInstall ->
                                            "已就绪 v${u.release.versionName}（SHA-256 校验通过）"
                                        is AppUpdateState.Failed -> u.message
                                        AppUpdateState.Idle -> "当前版本 v${BuildConfig.VERSION_NAME}"
                                    },
                                    fontSize = 12.sp,
                                    color = if (updateState is AppUpdateState.Failed) p.danger else p.textSecondary,
                                )
                            }
                            if (updateState is AppUpdateState.Checking) {
                                CircularProgressIndicator(modifier = Modifier.size(20.dp), strokeWidth = 2.dp, color = p.brand)
                            }
                        }

                        if (updateState is AppUpdateState.Downloading) {
                            val dl = updateState as AppUpdateState.Downloading
                            LinearProgressIndicator(
                                progress = { dl.progress.coerceIn(0f, 1f) },
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(5.dp)
                                    .clip(CircleShape),
                                color = p.brand,
                            )
                        }

                        if (updateState is AppUpdateState.Available) {
                            val rel = (updateState as AppUpdateState.Available).release
                            if (rel.releaseNotes.isNotBlank()) {
                                Text(
                                    rel.releaseNotes.take(240),
                                    fontSize = 11.5.sp,
                                    color = p.textSecondary,
                                    maxLines = 4,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            when (val u = updateState) {
                                is AppUpdateState.Available -> {
                                    Button(
                                        onClick = { manager.appUpdater.downloadAndInstall(u.release) },
                                        modifier = Modifier.weight(1f),
                                        shape = RoundedCornerShape(10.dp),
                                    ) { Text("下载并安装", fontSize = 12.5.sp) }
                                }
                                is AppUpdateState.NeedsInstallPermission -> {
                                    Button(
                                        onClick = { manager.appUpdater.openInstallPermissionSettings() },
                                        modifier = Modifier.weight(1f),
                                        shape = RoundedCornerShape(10.dp),
                                    ) { Text("授权安装权限", fontSize = 12.5.sp) }
                                }
                                is AppUpdateState.ReadyToInstall -> {
                                    Button(
                                        onClick = { manager.appUpdater.retryInstallIfReady() },
                                        modifier = Modifier.weight(1f),
                                        shape = RoundedCornerShape(10.dp),
                                    ) { Text("继续安装 APK", fontSize = 12.5.sp) }
                                }
                                is AppUpdateState.Downloading -> {
                                    OutlinedButton(
                                        onClick = {},
                                        enabled = false,
                                        modifier = Modifier.weight(1f),
                                        shape = RoundedCornerShape(10.dp),
                                    ) { Text("正在下载…", fontSize = 12.5.sp) }
                                }
                                else -> {
                                    Button(
                                        onClick = { manager.appUpdater.checkForUpdates(silent = false) },
                                        modifier = Modifier.weight(1f),
                                        shape = RoundedCornerShape(10.dp),
                                    ) { Text("检查更新", fontSize = 12.5.sp) }
                                }
                            }
                            OutlinedButton(
                                onClick = {
                                    val fallback = (updateState as? AppUpdateState.Available)?.release?.htmlUrl
                                        ?: (updateState as? AppUpdateState.Failed)?.fallbackUrl
                                        ?: AppUpdateRelease.RELEASES_PAGE_URL
                                    manager.appUpdater.openReleasesPage(fallback)
                                },
                                shape = RoundedCornerShape(10.dp),
                            ) {
                                Text("打开 GitHub 发布页", fontSize = 12.sp)
                            }
                        }
                    }

                    HorizontalDivider(color = p.border)

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable(onClick = onReopenOnboarding),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column {
                            Text("Strata Remote v${BuildConfig.VERSION_NAME}", fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
                            Text("端到端加密零月费远程桌面 · 点击查看新手引导", fontSize = 12.sp, color = p.textSecondary)
                        }
                        Icon(Icons.Rounded.Security, contentDescription = null, tint = p.brand)
                    }
                }
            }
        }
    }
}

@Composable
private fun DiagReportCard(report: V5DiagReport) {
    val p = LocalStrataPalette.current
    Surface(
        shape = RoundedCornerShape(14.dp),
        color = p.surface2,
        border = BorderStroke(1.dp, p.cyan.copy(alpha = 0.30f)),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(report.summary, fontWeight = FontWeight.SemiBold, fontSize = 14.sp, color = p.textPrimary)
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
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
            text = text,
            color = color,
            fontSize = 11.sp,
            fontWeight = FontWeight.Medium,
            modifier = Modifier.padding(horizontal = 7.dp, vertical = 3.dp),
        )
    }
}
