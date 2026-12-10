package com.strata.remote.ui.screens

import android.Manifest
import android.content.ClipboardManager
import android.content.pm.PackageManager
import android.graphics.BitmapFactory
import android.util.Base64
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ExitToApp
import androidx.compose.material.icons.automirrored.rounded.Undo
import androidx.compose.material.icons.automirrored.rounded.VolumeOff
import androidx.compose.material.icons.automirrored.rounded.VolumeUp
import androidx.compose.material.icons.rounded.Apps
import androidx.compose.material.icons.rounded.AspectRatio
import androidx.compose.material.icons.rounded.CameraAlt
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ChevronLeft
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material.icons.rounded.DesktopWindows
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Gamepad
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.Mic
import androidx.compose.material.icons.rounded.MicOff
import androidx.compose.material.icons.rounded.Monitor
import androidx.compose.material.icons.rounded.MoreHoriz
import androidx.compose.material.icons.rounded.PhotoLibrary
import androidx.compose.material.icons.rounded.PictureInPictureAlt
import androidx.compose.material.icons.rounded.PowerSettingsNew
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.RestartAlt
import androidx.compose.material.icons.rounded.ScreenLockRotation
import androidx.compose.material.icons.rounded.ScreenRotation
import androidx.compose.material.icons.rounded.Security
import androidx.compose.material.icons.rounded.Shield
import androidx.compose.material.icons.rounded.Speed
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material.icons.rounded.Usb
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material.icons.rounded.Warning
import androidx.compose.material.icons.rounded.ZoomOutMap
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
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
import androidx.compose.material3.SwitchDefaults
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
import androidx.compose.ui.draw.clip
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
import androidx.core.content.ContextCompat
import com.strata.remote.AspectScaleMode
import com.strata.remote.FramePacingMode
import com.strata.remote.MicUplinkState
import com.strata.remote.ScenePreset
import com.strata.remote.SessionUiSnapshot
import com.strata.remote.StrataSessionManager
import com.strata.remote.TouchControlMode
import com.strata.remote.ui.components.StrataSettingToggleRow
import com.strata.remote.ui.theme.LocalStrataPalette
import kotlin.math.roundToInt

enum class ControlSubpage(val title: String) {
    QUALITY("画质"),
    SCREEN("屏幕"),
    WINDOWS("窗口全屏"),
    PERIPHERALS("外设"),
    SECURITY("安全"),
    TOOLS("工具"),
    MORE("更多"),
    SYSTEM_SHORTCUTS("系统快捷操作"),
}

@Composable
fun ControlCenterDrawer(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    activeSubpage: ControlSubpage?,
    onSelectSubpage: (ControlSubpage?) -> Unit,
    isPortraitSheet: Boolean,
    zoomScale: Float,
    showStatsOverlay: Boolean,
    onToggleStatsOverlay: (Boolean) -> Unit,
    autoCollapseRail: Boolean,
    onToggleAutoCollapseRail: (Boolean) -> Unit,
    showVirtualControls: Boolean,
    onToggleVirtualControls: (Boolean) -> Unit,
    virtualProfileName: String,
    onOpenVirtualEditor: () -> Unit,
    showVirtualMouseSilhouette: Boolean,
    onToggleVirtualMouseSilhouette: (Boolean) -> Unit,
    showFloatingMouse: Boolean,
    onToggleFloatingMouse: (Boolean) -> Unit,
    localMuted: Boolean,
    onToggleLocalMute: (Boolean) -> Unit,
    onEnterPip: () -> Boolean,
    onOpenFiles: () -> Unit,
    onOpenTerminal: () -> Unit,
    onDisconnect: () -> Unit,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    val settings by manager.settings.collectAsState()
    val orientationState by manager.orientationState.collectAsState()

    var confirmPowerAction by remember { mutableStateOf<String?>(null) }
    var clipInput by remember { mutableStateOf("") }

    val micPermLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        manager.toggleMicUplink(granted)
    }

    val imageClipPicker = rememberLauncherForActivityResult(
        ActivityResultContracts.PickVisualMedia(),
    ) { uri ->
        if (uri != null) {
            manager.sendClipboardImageUri(uri)
        }
    }

    val canChangeHostState = !snap.viewOnly && snap.hostAllowInputControl
    val isScreenTouchTabSelected =
        settings.touchMode == TouchControlMode.DIRECT_TOUCH || settings.touchMode == TouchControlMode.TABLET_MULTI

    Surface(
        modifier = modifier
            .then(
                if (isPortraitSheet) {
                    Modifier
                        .fillMaxWidth()
                        .heightIn(max = 530.dp)
                } else {
                    Modifier
                        .width(316.dp)
                        .fillMaxHeight()
                },
            ),
        shape = RoundedCornerShape(if (isPortraitSheet) 22.dp else 20.dp),
        color = Color(0xEC121622),
        border = BorderStroke(1.dp, Color(0x28FFFFFF)),
        shadowElevation = 18.dp,
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            AnimatedContent(targetState = activeSubpage, label = "cc_subpage") { page ->
                if (page == null) {
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .verticalScroll(rememberScrollState())
                            .padding(horizontal = 14.dp, vertical = 12.dp),
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        // Top privacy / view-only warning banners
                        if (snap.viewOnly || !snap.hostAllowInputControl) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(12.dp))
                                    .background(p.warn.copy(alpha = 0.16f))
                                    .border(1.dp, p.warn.copy(alpha = 0.38f), RoundedCornerShape(12.dp))
                                    .padding(horizontal = 12.dp, vertical = 9.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Icon(Icons.Rounded.VisibilityOff, contentDescription = null, tint = p.warn, modifier = Modifier.size(16.dp))
                                Text(
                                    if (!snap.hostAllowInputControl) "电脑端当前禁止远程输入（仅观看）" else "已开启仅观看防误触锁定",
                                    color = Color(0xFFFCD34D),
                                    fontSize = 12.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    modifier = Modifier.weight(1f),
                                )
                                if (snap.viewOnly && snap.hostAllowInputControl) {
                                    Text(
                                        "恢复操控",
                                        color = p.cyan,
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.Bold,
                                        modifier = Modifier
                                            .clip(RoundedCornerShape(8.dp))
                                            .clickable { manager.setViewOnly(false) }
                                            .padding(horizontal = 6.dp, vertical = 2.dp),
                                    )
                                }
                            }
                        }

                        if (snap.privacyMode == "off") {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(11.dp))
                                    .background(Color(0x1FF59E0B))
                                    .clickable { onSelectSubpage(ControlSubpage.SECURITY) }
                                    .padding(horizontal = 11.dp, vertical = 9.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                Icon(Icons.Rounded.Warning, contentDescription = null, tint = p.warn, modifier = Modifier.size(16.dp))
                                Text(
                                    "隐私安全状态需关注（物理屏幕未遮挡）",
                                    color = Color(0xFFFBBF24),
                                    fontSize = 12.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    modifier = Modifier.weight(1f),
                                )
                                Icon(Icons.Rounded.ChevronRight, contentDescription = null, tint = p.warn.copy(alpha = 0.75f), modifier = Modifier.size(16.dp))
                            }
                        }

                        // Horizontal-scroll quick function tiles (1:1 aligned with iOS ControlCenterOverlay)
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            QuickSquareTile(
                                icon = Icons.AutoMirrored.Rounded.ExitToApp,
                                title = "退出远控",
                                active = false,
                                destructive = true,
                                onClick = onDisconnect,
                            )
                            QuickSquareTile(
                                icon = if (snap.viewOnly) Icons.Rounded.VisibilityOff else Icons.Rounded.Visibility,
                                title = "仅观看",
                                active = snap.viewOnly,
                                onClick = {
                                    val next = !snap.viewOnly
                                    manager.setViewOnly(next)
                                    manager.showToast(if (next) "已开启仅观看（防误触锁定输入）" else "已恢复远程操控")
                                },
                            )
                            QuickSquareTile(
                                icon = Icons.Rounded.PictureInPictureAlt,
                                title = "画中画小窗",
                                active = false,
                                onClick = {
                                    onClose()
                                    if (!onEnterPip()) {
                                        manager.showToast("当前设备暂不支持画中画小窗")
                                    }
                                },
                            )
                            QuickSquareTile(
                                icon = Icons.Rounded.CameraAlt,
                                title = "无损截图",
                                active = false,
                                onClick = {
                                    onClose()
                                    manager.captureLosslessScreenshot { }
                                },
                            )
                            QuickSquareTile(
                                icon = Icons.Rounded.ScreenRotation,
                                title = "旋转屏幕",
                                active = false,
                                onClick = { manager.toggleOrientationLandscapePortrait() },
                            )
                            QuickSquareTile(
                                icon = if (localMuted) Icons.AutoMirrored.Rounded.VolumeOff else Icons.AutoMirrored.Rounded.VolumeUp,
                                title = "声音",
                                active = !localMuted,
                                onClick = {
                                    val next = !localMuted
                                    onToggleLocalMute(next)
                                    manager.showToast(if (next) "已静音本机声音" else "已恢复远端声音")
                                },
                            )
                            QuickSquareTile(
                                icon = if (snap.micState == MicUplinkState.ACTIVE) Icons.Rounded.Mic else Icons.Rounded.MicOff,
                                title = if (snap.micState == MicUplinkState.ACTIVE) "麦克风开" else "麦克风",
                                active = snap.micState == MicUplinkState.ACTIVE,
                                onClick = {
                                    val granted = ContextCompat.checkSelfPermission(
                                        context,
                                        Manifest.permission.RECORD_AUDIO,
                                    ) == PackageManager.PERMISSION_GRANTED
                                    if (!granted) {
                                        micPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
                                    } else {
                                        manager.toggleMicUplink(true)
                                    }
                                },
                            )
                            val isFill = settings.aspectMode == AspectScaleMode.FILL
                            QuickSquareTile(
                                icon = Icons.Rounded.AspectRatio,
                                title = if (isFill) "适应屏幕" else "铺满全屏",
                                active = isFill,
                                onClick = {
                                    val next = if (isFill) AspectScaleMode.FIT else AspectScaleMode.FILL
                                    manager.updateSettings({ it.copy(aspectMode = next) })
                                    manager.showToast(if (next == AspectScaleMode.FILL) "已铺满屏幕显示" else "已恢复原始比例适应屏幕")
                                },
                            )
                            QuickSquareTile(
                                icon = Icons.Rounded.Refresh,
                                title = "恢复关键帧",
                                active = false,
                                onClick = {
                                    manager.requestKeyframe(true)
                                    manager.showToast("已请求电脑重发关键帧")
                                },
                            )
                            QuickSquareTile(
                                icon = Icons.Rounded.ZoomOutMap,
                                title = "重置缩放",
                                active = zoomScale > 1.02f,
                                onClick = {
                                    manager.touchController.resetZoomAndPan()
                                    manager.showToast("已重置缩放至 1.0x")
                                },
                            )
                            if (snap.capabilities.windowCapture) {
                                QuickSquareTile(
                                    icon = Icons.Rounded.Apps,
                                    title = "窗口全屏",
                                    active = snap.activeWindowHwnd != null,
                                    onClick = {
                                        manager.requestSourcesAndApps()
                                        onSelectSubpage(ControlSubpage.WINDOWS)
                                    },
                                )
                            }
                        }

                        // 操作 section
                        Text(
                            "操作",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = Color.White.copy(alpha = 0.60f),
                            modifier = Modifier.padding(start = 4.dp, top = 2.dp),
                        )

                        // [A] 启用按键映射 Card
                        Surface(
                            shape = RoundedCornerShape(14.dp),
                            color = Color(0x1EFFFFFF),
                        ) {
                            Column {
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(horizontal = 14.dp, vertical = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                                ) {
                                    Box(
                                        modifier = Modifier
                                            .size(22.dp)
                                            .border(1.4.dp, Color.White.copy(alpha = 0.72f), RoundedCornerShape(6.dp)),
                                        contentAlignment = Alignment.Center,
                                    ) {
                                        Text("A", color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.Bold)
                                    }
                                    Text(
                                        "启用按键映射",
                                        color = Color.White,
                                        fontSize = 14.sp,
                                        fontWeight = FontWeight.Medium,
                                        modifier = Modifier.weight(1f),
                                    )
                                    Switch(
                                        checked = showVirtualControls,
                                        enabled = canChangeHostState,
                                        onCheckedChange = { enabled ->
                                            onToggleVirtualControls(enabled)
                                            if (enabled && settings.touchMode == TouchControlMode.TABLET_MULTI) {
                                                manager.updateSettings({ it.copy(touchMode = TouchControlMode.DIRECT_TOUCH) })
                                                manager.showToast("已开启按键映射（自动关闭平板触控模式）")
                                            }
                                        },
                                        colors = SwitchDefaults.colors(
                                            checkedThumbColor = Color.White,
                                            checkedTrackColor = p.brand,
                                        ),
                                    )
                                }
                                if (showVirtualControls) {
                                    HorizontalDivider(color = Color(0x18FFFFFF))
                                    Row(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .padding(horizontal = 14.dp, vertical = 9.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(
                                            "方案：$virtualProfileName",
                                            color = Color.White.copy(alpha = 0.78f),
                                            fontSize = 12.sp,
                                        )
                                        Text(
                                            "编辑键位 ›",
                                            color = p.cyan,
                                            fontSize = 12.sp,
                                            fontWeight = FontWeight.SemiBold,
                                            modifier = Modifier
                                                .clip(RoundedCornerShape(8.dp))
                                                .clickable(enabled = canChangeHostState, onClick = onOpenVirtualEditor)
                                                .padding(horizontal = 6.dp, vertical = 2.dp),
                                        )
                                    }
                                }
                            }
                        }

                        // Connected Dual-Tab Card: [ 屏幕触控 | 鼠标指针 ]
                        Surface(
                            shape = RoundedCornerShape(14.dp),
                            color = Color(0x1EFFFFFF),
                        ) {
                            Column {
                                Row(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .background(Color(0x3D000000))
                                        .padding(3.dp),
                                ) {
                                    ModeTabHeaderButton(
                                        title = "屏幕触控",
                                        selected = isScreenTouchTabSelected,
                                        modifier = Modifier.weight(1f),
                                    ) {
                                        if (!isScreenTouchTabSelected) {
                                            manager.updateSettings({ it.copy(touchMode = TouchControlMode.DIRECT_TOUCH) })
                                            manager.showToast("已切换至屏幕触控（隐藏桌面指针）")
                                        }
                                    }
                                    ModeTabHeaderButton(
                                        title = "鼠标指针",
                                        selected = !isScreenTouchTabSelected,
                                        modifier = Modifier.weight(1f),
                                    ) {
                                        if (isScreenTouchTabSelected || settings.touchMode == TouchControlMode.GAME_MOUSE) {
                                            manager.updateSettings({ it.copy(touchMode = TouchControlMode.TRACKPAD) })
                                            manager.showToast("已切换至鼠标指针（显示桌面指针）")
                                        }
                                    }
                                }

                                if (isScreenTouchTabSelected) {
                                    Column(modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp)) {
                                        StrataSettingToggleRow(
                                            title = "平板多点触控",
                                            subtitle = "支持原生多指触控，适合触屏游戏与绘画",
                                            checked = settings.touchMode == TouchControlMode.TABLET_MULTI,
                                            darkOverlay = true,
                                            onCheckedChange = { on ->
                                                if (on) {
                                                    if (showVirtualControls) onToggleVirtualControls(false)
                                                    manager.updateSettings({ it.copy(touchMode = TouchControlMode.TABLET_MULTI) })
                                                    manager.showToast("已开启平板原生多点触控")
                                                } else {
                                                    manager.updateSettings({ it.copy(touchMode = TouchControlMode.DIRECT_TOUCH) })
                                                }
                                            },
                                        )
                                        HorizontalDivider(
                                            color = Color(0x18FFFFFF),
                                            modifier = Modifier.padding(vertical = 8.dp),
                                        )
                                        StrataSettingToggleRow(
                                            title = "虚拟鼠标轮廓",
                                            subtitle = "悬浮透明左右键与滚轮微调",
                                            checked = showVirtualMouseSilhouette,
                                            darkOverlay = true,
                                            onCheckedChange = { on ->
                                                onToggleVirtualMouseSilhouette(on)
                                                if (on && settings.touchMode == TouchControlMode.TABLET_MULTI) {
                                                    manager.updateSettings({ it.copy(touchMode = TouchControlMode.DIRECT_TOUCH) })
                                                }
                                            },
                                        )
                                    }
                                } else {
                                    Column(
                                        modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                                        verticalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        StrataSettingToggleRow(
                                            title = "FPS 3D 游戏视角",
                                            subtitle = "锁定相对鼠标位移，适配第一人称射击视角",
                                            checked = settings.touchMode == TouchControlMode.GAME_MOUSE,
                                            darkOverlay = true,
                                            onCheckedChange = { on ->
                                                val next = if (on) TouchControlMode.GAME_MOUSE else TouchControlMode.TRACKPAD
                                                manager.updateSettings({ it.copy(touchMode = next) })
                                                manager.showToast(if (on) "已切换至游戏相对视角" else "已切换至触控板指针")
                                            },
                                        )
                                        HorizontalDivider(color = Color(0x18FFFFFF))
                                        StrataSettingToggleRow(
                                            title = "显示悬浮鼠标按键",
                                            subtitle = "双圆形左右键浮窗，支持左手按住、右手框选",
                                            checked = showFloatingMouse,
                                            darkOverlay = true,
                                            onCheckedChange = onToggleFloatingMouse,
                                        )
                                        HorizontalDivider(color = Color(0x18FFFFFF))
                                        val isGame = settings.touchMode == TouchControlMode.GAME_MOUSE
                                        val sens = if (isGame) settings.gameMouseSensitivity else settings.trackpadSensitivity
                                        Row(
                                            modifier = Modifier.fillMaxWidth(),
                                            horizontalArrangement = Arrangement.SpaceBetween,
                                        ) {
                                            Text("指针灵敏度", color = Color.White, fontSize = 12.5.sp)
                                            Text(
                                                String.format("%.2fx", sens),
                                                color = p.cyan,
                                                fontSize = 12.sp,
                                                fontFamily = FontFamily.Monospace,
                                            )
                                        }
                                        Slider(
                                            value = sens,
                                            onValueChange = { v ->
                                                manager.updateSettings({
                                                    if (isGame) it.copy(gameMouseSensitivity = v)
                                                    else it.copy(trackpadSensitivity = v)
                                                })
                                            },
                                            valueRange = 0.4f..3.5f,
                                            colors = SliderDefaults.colors(thumbColor = Color.White, activeTrackColor = p.brand),
                                        )
                                        StrataSettingToggleRow(
                                            title = "自然滚动方向",
                                            checked = settings.naturalScrolling,
                                            darkOverlay = true,
                                            onCheckedChange = { v -> manager.updateSettings({ it.copy(naturalScrolling = v) }) },
                                        )
                                    }
                                }
                            }
                        }

                        // Grouped 6-Row Menu Card
                        Surface(
                            shape = RoundedCornerShape(14.dp),
                            color = Color(0x1EFFFFFF),
                        ) {
                            Column {
                                MenuNavRow(Icons.Rounded.Tune, "画质", "${snap.fps}Hz") { onSelectSubpage(ControlSubpage.QUALITY) }
                                MenuDivider()
                                MenuNavRow(
                                    Icons.Rounded.Monitor,
                                    "屏幕",
                                    if (snap.displays.size > 1) "${snap.displays.size}屏" else null,
                                ) { onSelectSubpage(ControlSubpage.SCREEN) }
                                MenuDivider()
                                MenuNavRow(Icons.Rounded.Usb, "外设", settings.touchMode.label) {
                                    onSelectSubpage(ControlSubpage.PERIPHERALS)
                                }
                                MenuDivider()
                                MenuNavRow(
                                    Icons.Rounded.Shield,
                                    "安全",
                                    if (snap.privacyMode == "off") "需关注" else "已防护",
                                    tint = if (snap.privacyMode == "off") p.warn else Color.White,
                                ) { onSelectSubpage(ControlSubpage.SECURITY) }
                                MenuDivider()
                                MenuNavRow(Icons.Rounded.FolderOpen, "工具", null) { onSelectSubpage(ControlSubpage.TOOLS) }
                                MenuDivider()
                                MenuNavRow(Icons.Rounded.MoreHoriz, "更多", null) { onSelectSubpage(ControlSubpage.MORE) }
                            }
                        }

                        // Separate Bottom Card: 系统快捷操作
                        Surface(
                            shape = RoundedCornerShape(14.dp),
                            color = Color(0x1EFFFFFF),
                        ) {
                            MenuNavRow(Icons.Rounded.Apps, "系统快捷操作", null) {
                                onSelectSubpage(ControlSubpage.SYSTEM_SHORTCUTS)
                            }
                        }

                        Spacer(Modifier.height(6.dp))
                    }
                } else {
                    Column(modifier = Modifier.fillMaxSize()) {
                        SubpageHeader(title = page.title) { onSelectSubpage(null) }
                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .verticalScroll(rememberScrollState())
                                .padding(horizontal = 14.dp, vertical = 12.dp),
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            when (page) {
                                ControlSubpage.QUALITY -> QualitySubpage(manager = manager, snap = snap)
                                ControlSubpage.SCREEN -> ScreenSubpage(
                                    manager = manager,
                                    snap = snap,
                                    zoomScale = zoomScale,
                                    aspectMode = settings.aspectMode,
                                    orientationLocked = orientationState.isLocked,
                                    onCloseDrawer = onClose,
                                )
                                ControlSubpage.WINDOWS -> WindowsSubpage(
                                    manager = manager,
                                    snap = snap,
                                    onCloseDrawer = onClose,
                                )
                                ControlSubpage.PERIPHERALS -> PeripheralsSubpage(
                                    manager = manager,
                                    snap = snap,
                                    showVirtualControls = showVirtualControls,
                                    onToggleVirtualControls = onToggleVirtualControls,
                                    onOpenVirtualEditor = onOpenVirtualEditor,
                                    showFloatingMouse = showFloatingMouse,
                                    onToggleFloatingMouse = onToggleFloatingMouse,
                                    onRequestMicPerm = { micPermLauncher.launch(Manifest.permission.RECORD_AUDIO) },
                                )
                                ControlSubpage.SECURITY -> SecuritySubpage(
                                    manager = manager,
                                    snap = snap,
                                    canChangeHostState = canChangeHostState,
                                    localMuted = localMuted,
                                    onToggleLocalMute = onToggleLocalMute,
                                )
                                ControlSubpage.TOOLS -> ToolsSubpage(
                                    manager = manager,
                                    snap = snap,
                                    clipInput = clipInput,
                                    onClipInputChange = { clipInput = it },
                                    onPickClipboardImage = {
                                        imageClipPicker.launch(
                                            PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly),
                                        )
                                    },
                                    onOpenFiles = onOpenFiles,
                                    onOpenTerminal = onOpenTerminal,
                                    onCloseDrawer = onClose,
                                )
                                ControlSubpage.MORE -> MoreSubpage(
                                    manager = manager,
                                    snap = snap,
                                    showStatsOverlay = showStatsOverlay,
                                    onToggleStatsOverlay = onToggleStatsOverlay,
                                    autoCollapseRail = autoCollapseRail,
                                    onToggleAutoCollapseRail = onToggleAutoCollapseRail,
                                )
                                ControlSubpage.SYSTEM_SHORTCUTS -> SystemShortcutsSubpage(
                                    manager = manager,
                                    onConfirmPower = { confirmPowerAction = it },
                                    onDisconnect = onDisconnect,
                                    onCloseDrawer = onClose,
                                )
                            }
                        }
                    }
                }
            }
        }
    }

    confirmPowerAction?.let { act ->
        AlertDialog(
            onDismissRequest = { confirmPowerAction = null },
            containerColor = Color(0xFF1A1F2E),
            title = { Text(if (act == "restart") "确认重启电脑？" else "确认关闭电脑？", color = Color.White, fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    if (act == "restart") "被控 Windows 电脑将在 3 秒后重启，未保存的数据可能丢失。"
                    else "被控 Windows 电脑将在 3 秒后关闭，未保存的数据可能丢失。",
                    color = Color(0xFF94A3B8),
                    fontSize = 13.sp,
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        confirmPowerAction = null
                        manager.sendPowerAction(act)
                        manager.showToast(if (act == "restart") "已发送重启指令" else "已发送关机指令")
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = p.danger),
                ) { Text(if (act == "restart") "立即重启" else "立即关机") }
            },
            dismissButton = {
                TextButton(onClick = { confirmPowerAction = null }) { Text("取消") }
            },
        )
    }
}

@Composable
private fun QuickSquareTile(
    icon: ImageVector,
    title: String,
    active: Boolean,
    destructive: Boolean = false,
    onClick: () -> Unit,
) {
    val p = LocalStrataPalette.current
    val bg = when {
        active -> p.brand
        destructive -> p.danger.copy(alpha = 0.28f)
        else -> Color(0x24FFFFFF)
    }
    val fg = if (destructive) Color(0xFFFF8585) else Color.White
    Column(
        modifier = Modifier
            .size(width = 68.dp, height = 64.dp)
            .clip(RoundedCornerShape(13.dp))
            .background(bg)
            .clickable(onClick = onClick)
            .padding(horizontal = 4.dp, vertical = 8.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Icon(icon, contentDescription = title, tint = fg, modifier = Modifier.size(20.dp))
        Spacer(Modifier.height(5.dp))
        Text(
            text = title,
            color = fg,
            fontSize = 10.5.sp,
            fontWeight = FontWeight.Medium,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun ModeTabHeaderButton(
    title: String,
    selected: Boolean,
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
) {
    val p = LocalStrataPalette.current
    Column(
        modifier = modifier
            .height(40.dp)
            .clip(RoundedCornerShape(10.dp))
            .background(if (selected) p.brand else Color.Transparent)
            .clickable(onClick = onClick),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text(
            text = title,
            color = if (selected) Color.White else Color.White.copy(alpha = 0.66f),
            fontSize = 13.sp,
            fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
        )
        Spacer(Modifier.height(2.dp))
        Box(
            modifier = Modifier
                .width(14.dp)
                .height(2.dp)
                .clip(CircleShape)
                .background(if (selected) Color.White else Color.Transparent),
        )
    }
}

@Composable
private fun MenuDivider() {
    HorizontalDivider(
        color = Color(0x18FFFFFF),
        modifier = Modifier.padding(start = 46.dp, end = 14.dp),
    )
}

@Composable
private fun MenuNavRow(
    icon: ImageVector,
    title: String,
    badge: String?,
    tint: Color = Color.White,
    onClick: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(48.dp)
            .clickable(onClick = onClick)
            .padding(horizontal = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Icon(icon, contentDescription = null, tint = tint, modifier = Modifier.size(18.dp))
        Text(title, color = tint, fontSize = 14.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
        if (!badge.isNullOrBlank()) {
            Text(
                badge,
                color = if (tint == Color.White) Color.White.copy(alpha = 0.56f) else tint,
                fontSize = 11.5.sp,
                fontWeight = FontWeight.Medium,
            )
        }
        Icon(Icons.Rounded.ChevronRight, contentDescription = null, tint = Color.White.copy(alpha = 0.38f), modifier = Modifier.size(16.dp))
    }
}

@Composable
private fun SubpageHeader(
    title: String,
    onBack: () -> Unit,
) {
    val p = LocalStrataPalette.current
    Column {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(8.dp))
                    .clickable(onClick = onBack)
                    .padding(horizontal = 6.dp, vertical = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(Icons.Rounded.ChevronLeft, contentDescription = "返回", tint = p.cyan, modifier = Modifier.size(20.dp))
                Text("返回", color = p.cyan, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
            }
            Text(
                text = title,
                color = Color.White,
                fontSize = 15.sp,
                fontWeight = FontWeight.Bold,
                textAlign = TextAlign.Center,
                modifier = Modifier.weight(1f),
            )
            Spacer(Modifier.width(54.dp))
        }
        HorizontalDivider(color = Color(0x1EFFFFFF))
    }
}

@Composable
private fun SubCard(
    title: String,
    content: @Composable ColumnScope.() -> Unit,
) {
    Surface(
        shape = RoundedCornerShape(14.dp),
        color = Color(0x1AFFFFFF),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(title, color = Color.White.copy(alpha = 0.65f), fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
            content()
        }
    }
}

@Composable
private fun ActionSubRow(
    icon: ImageVector,
    title: String,
    onClick: () -> Unit,
) {
    val p = LocalStrataPalette.current
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .height(42.dp)
            .clip(RoundedCornerShape(10.dp))
            .background(Color(0x14FFFFFF))
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Icon(icon, contentDescription = null, tint = p.cyan, modifier = Modifier.size(17.dp))
        Text(title, color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
        Icon(Icons.Rounded.ChevronRight, contentDescription = null, tint = Color.White.copy(alpha = 0.38f), modifier = Modifier.size(15.dp))
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun QualitySubpage(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
) {
    val p = LocalStrataPalette.current
    val settings by manager.settings.collectAsState()

    SubCard("场景一键预设（再次点击取消回到均衡）") {
        val isBalanced = snap.activePresetId == null || snap.activePresetId == "balanced"
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            SceneTile(
                title = "办公444",
                icon = Icons.Rounded.DesktopWindows,
                selected = snap.activePresetId == ScenePreset.OFFICE_444.id,
                modifier = Modifier.weight(1f),
            ) {
                manager.applyScenePreset(ScenePreset.OFFICE_444, allowToggle = true)
            }
            SceneTile(
                title = "120Hz游戏",
                icon = Icons.Rounded.Speed,
                selected = snap.activePresetId == ScenePreset.GAME_120.id,
                modifier = Modifier.weight(1f),
            ) {
                manager.applyScenePreset(ScenePreset.GAME_120, allowToggle = true)
            }
            SceneTile(
                title = "5G省流",
                icon = Icons.Rounded.Tune,
                selected = snap.activePresetId == ScenePreset.CELLULAR_5G.id,
                modifier = Modifier.weight(1f),
            ) {
                manager.applyScenePreset(ScenePreset.CELLULAR_5G, allowToggle = true)
            }
            SceneTile(
                title = "均衡模式",
                icon = Icons.AutoMirrored.Rounded.Undo,
                selected = isBalanced,
                modifier = Modifier.weight(1f),
            ) {
                manager.applyScenePreset(null)
            }
        }
        if (snap.supportsHdr10) {
            SceneTile(
                title = "HDR10 观影模式（25Mbps · BT.2020）",
                icon = Icons.Rounded.Visibility,
                selected = snap.activePresetId == ScenePreset.HDR_CINEMA.id,
                modifier = Modifier.fillMaxWidth(),
            ) {
                manager.applyScenePreset(ScenePreset.HDR_CINEMA, allowToggle = true)
            }
        }
    }

    SubCard("帧率上限") {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            listOf(30, 60, 90, 120).forEach { f ->
                val selected = snap.fps == f
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .height(34.dp)
                        .clip(RoundedCornerShape(9.dp))
                        .background(if (selected) p.brand else Color(0x1AFFFFFF))
                        .clickable { manager.updateVideoQuality(fps = f) },
                    contentAlignment = Alignment.Center,
                ) {
                    Text("${f}fps", color = Color.White, fontSize = 11.5.sp, fontWeight = FontWeight.SemiBold, fontFamily = FontFamily.Monospace)
                }
            }
        }
    }

    val clampedMbps = (snap.bitrateKbps / 1000f).coerceIn(2f, 50f)
    SubCard("目标码率：${clampedMbps.roundToInt()} Mbps") {
        Slider(
            value = clampedMbps,
            onValueChange = { mbps ->
                manager.updateVideoQuality(bitrateKbps = mbps.roundToInt().coerceIn(2, 50) * 1000)
            },
            valueRange = 2f..50f,
            colors = SliderDefaults.colors(thumbColor = Color.White, activeTrackColor = p.brand),
        )
    }

    SubCard("视频编码") {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            listOf("hevc" to "HEVC", "h264" to "H.264").forEach { (id, label) ->
                val selected = snap.codec == id
                val enabled = id != "hevc" || snap.supportsHevc
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .height(34.dp)
                        .clip(RoundedCornerShape(9.dp))
                        .background(if (selected) p.brand else Color(0x1AFFFFFF))
                        .clickable(enabled = enabled) { manager.updateVideoQuality(codec = id) },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(label, color = if (enabled) Color.White else Color.Gray, fontSize = 12.5.sp, fontWeight = FontWeight.SemiBold)
                }
            }
        }
    }

    SubCard("色彩与帧步调") {
        StrataSettingToggleRow(
            title = "HDR10 10-bit 广色域",
            subtitle = if (snap.supportsHdr10) "BT.2020 + ST2084" else "当前设备硬解不支持 HEVC HDR10",
            checked = snap.hdr10,
            enabled = snap.supportsHdr10 && snap.codec == "hevc",
            darkOverlay = true,
            onCheckedChange = { on ->
                if (on) manager.updateSettings({ it.copy(trueColor444 = false) })
                manager.updateVideoQuality(hdr10 = on)
            },
        )
        StrataSettingToggleRow(
            title = "真 4:4:4 无损文字色彩",
            subtitle = "不支持时将自动回落并关闭",
            checked = snap.yuv444,
            enabled = !snap.hdr10,
            darkOverlay = true,
            onCheckedChange = { on ->
                manager.updateSettings({ it.copy(trueColor444 = on) })
                manager.updateVideoQuality(yuv444 = on)
            },
        )
        StrataSettingToggleRow(
            title = "全范围 SDR（防灰蒙）",
            checked = !snap.hdr10 && snap.fullRange,
            enabled = !snap.hdr10,
            darkOverlay = true,
            onCheckedChange = { on -> manager.updateVideoQuality(fullRange = on) },
        )
        Text("帧步调模式", color = Color.White.copy(alpha = 0.72f), fontSize = 12.sp)
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            FramePacingMode.entries.forEach { mode ->
                val selected = settings.framePacingMode == mode
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .height(34.dp)
                        .clip(RoundedCornerShape(9.dp))
                        .background(if (selected) p.brand else Color(0x1AFFFFFF))
                        .clickable { manager.setFramePacingMode(mode) },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(mode.label, color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.Medium)
                }
            }
        }
    }
}

@Composable
private fun SceneTile(
    title: String,
    icon: ImageVector,
    selected: Boolean,
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
) {
    val p = LocalStrataPalette.current
    Column(
        modifier = modifier
            .height(48.dp)
            .clip(RoundedCornerShape(10.dp))
            .background(if (selected) p.brand else Color(0x1AFFFFFF))
            .clickable(onClick = onClick)
            .padding(horizontal = 4.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Icon(icon, contentDescription = null, tint = Color.White, modifier = Modifier.size(15.dp))
        Spacer(Modifier.height(2.dp))
        Text(title, color = Color.White, fontSize = 10.5.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
private fun ScreenSubpage(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    zoomScale: Float,
    aspectMode: AspectScaleMode,
    orientationLocked: Boolean,
    onCloseDrawer: () -> Unit,
) {
    val p = LocalStrataPalette.current
    if (snap.displays.isNotEmpty()) {
        SubCard("切换显示器") {
            snap.displays.forEach { d ->
                val active = snap.activeDisplayIndex == d.index && snap.activeWindowHwnd == null
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(10.dp))
                        .background(if (active) p.brand.copy(alpha = 0.25f) else Color(0x14FFFFFF))
                        .clickable {
                            manager.switchDisplay(d.index)
                            manager.showToast("正在切换至 ${d.name}")
                        }
                        .padding(10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Icon(Icons.Rounded.Monitor, contentDescription = null, tint = Color.White, modifier = Modifier.size(18.dp))
                    Column(modifier = Modifier.weight(1f)) {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            Text(d.name, color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                            if (d.isVirtual) {
                                Text(
                                    "扩展副屏 VDD",
                                    color = p.cyan,
                                    fontSize = 9.5.sp,
                                    fontWeight = FontWeight.Bold,
                                    modifier = Modifier
                                        .clip(CircleShape)
                                        .background(p.brand.copy(alpha = 0.28f))
                                        .padding(horizontal = 6.dp, vertical = 1.dp),
                                )
                            }
                        }
                        Text(
                            "${d.width}×${d.height}${if (d.isPrimary) " · 主屏" else ""}",
                            color = Color.White.copy(alpha = 0.6f),
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                        )
                    }
                    if (active) {
                        Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = p.cyan, modifier = Modifier.size(18.dp))
                    }
                }
                if (d.isVirtual) {
                    Button(
                        onClick = { manager.switchToVirtualDisplay120Hz() },
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(10.dp),
                    ) {
                        Icon(Icons.Rounded.Speed, contentDescription = null, modifier = Modifier.size(16.dp))
                        Spacer(Modifier.width(6.dp))
                        Text("一键切到 120Hz 无线扩展副屏", fontSize = 12.sp)
                    }
                }
            }
        }
    }

    SubCard("画面比例") {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            AspectScaleMode.entries.forEach { mode ->
                val selected = aspectMode == mode
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .height(34.dp)
                        .clip(RoundedCornerShape(9.dp))
                        .background(if (selected) p.brand else Color(0x1AFFFFFF))
                        .clickable { manager.updateSettings({ it.copy(aspectMode = mode) }) },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        if (mode == AspectScaleMode.FIT) "适应屏幕" else "铺满全屏",
                        color = Color.White,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        }
    }

    SubCard("方向、缩放与截图") {
        ActionSubRow(Icons.Rounded.ScreenRotation, "横竖屏切换") {
            manager.toggleOrientationLandscapePortrait()
        }
        ActionSubRow(Icons.Rounded.RestartAlt, "横屏 180° 翻转（换充电口方向）") {
            manager.flipLandscape180()
        }
        ActionSubRow(
            Icons.Rounded.ScreenLockRotation,
            if (orientationLocked) "方向锁：已锁定（点此解锁）" else "方向锁：跟随重力（点此锁定）",
        ) {
            val nowLocked = manager.toggleOrientationLock()
            manager.showToast(if (nowLocked) "已锁定当前屏幕方向" else "已恢复跟随重力旋转")
        }
        ActionSubRow(Icons.Rounded.ZoomOutMap, "重置画面缩放（当前 ${String.format("%.1fx", zoomScale)}）") {
            manager.touchController.resetZoomAndPan()
            manager.showToast("已重置缩放至 1.0x")
        }
        ActionSubRow(Icons.Rounded.CameraAlt, "无损截图保存至相册") {
            onCloseDrawer()
            manager.captureLosslessScreenshot { }
        }
        ActionSubRow(Icons.Rounded.Refresh, "恢复关键帧（解决花屏/残影）") {
            manager.requestKeyframe(true)
            manager.showToast("已请求电脑重发关键帧")
        }
    }
}

@Composable
private fun WindowsSubpage(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    onCloseDrawer: () -> Unit,
) {
    val p = LocalStrataPalette.current
    SubCard("单窗口捕获来源") {
        ActionSubRow(
            icon = if (snap.activeWindowHwnd == null) Icons.Rounded.CheckCircle else Icons.Rounded.DesktopWindows,
            title = "恢复整个桌面采集",
        ) {
            manager.selectWindow(null)
            onCloseDrawer()
        }

        if (snap.windows.isEmpty()) {
            Text("暂无窗口列表，点击下方刷新获取电脑窗口。", color = Color.White.copy(alpha = 0.6f), fontSize = 12.sp)
        } else {
            snap.windows.forEach { win ->
                val selected = snap.activeWindowHwnd == win.hwnd
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(10.dp))
                        .background(if (selected) p.brand.copy(alpha = 0.25f) else Color(0x14FFFFFF))
                        .clickable {
                            manager.selectWindow(win.hwnd)
                            onCloseDrawer()
                        }
                        .padding(10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    win.thumbnailB64?.let { b64 ->
                        val bmp = remember(b64) {
                            runCatching {
                                val bytes = Base64.decode(b64, Base64.DEFAULT)
                                BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
                            }.getOrNull()
                        }
                        bmp?.let {
                            Image(
                                bitmap = it.asImageBitmap(),
                                contentDescription = win.title,
                                modifier = Modifier
                                    .size(52.dp, 32.dp)
                                    .clip(RoundedCornerShape(6.dp)),
                            )
                        }
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(win.title, color = Color.White, fontSize = 13.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Text(
                            win.processName.ifBlank { "窗口句柄 ${win.hwnd}" },
                            color = Color.White.copy(alpha = 0.58f),
                            fontSize = 11.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    if (selected) {
                        Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = p.cyan, modifier = Modifier.size(18.dp))
                    }
                }
            }
        }

        ActionSubRow(Icons.Rounded.Refresh, "刷新窗口列表与缩略图") {
            manager.requestSourcesAndApps()
            manager.requestWindowThumbnails(snap.windows.map { it.hwnd })
        }
    }

    if (snap.hostApps.isNotEmpty()) {
        SubCard("快捷启动电脑应用") {
            snap.hostApps.take(10).forEach { app ->
                ActionSubRow(Icons.Rounded.Apps, app.name) {
                    manager.launchHostApp(app)
                    manager.showToast("正在启动「${app.name}」")
                    onCloseDrawer()
                }
            }
        }
    }
}

@Composable
private fun PeripheralsSubpage(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    showVirtualControls: Boolean,
    onToggleVirtualControls: (Boolean) -> Unit,
    onOpenVirtualEditor: () -> Unit,
    showFloatingMouse: Boolean,
    onToggleFloatingMouse: (Boolean) -> Unit,
    onRequestMicPerm: () -> Unit,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    val settings by manager.settings.collectAsState()

    SubCard("触控与指针模式") {
        TouchControlMode.entries.forEach { mode ->
            val selected = settings.touchMode == mode
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .background(if (selected) p.brand.copy(alpha = 0.25f) else Color(0x14FFFFFF))
                    .clickable { manager.updateSettings({ it.copy(touchMode = mode) }) }
                    .padding(horizontal = 12.dp, vertical = 10.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(mode.label, color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium)
                if (selected) Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = p.cyan, modifier = Modifier.size(16.dp))
            }
        }
    }

    SubCard("指针、滚轮与外接键盘") {
        val isGame = settings.touchMode == TouchControlMode.GAME_MOUSE
        val sens = if (isGame) settings.gameMouseSensitivity else settings.trackpadSensitivity
        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            Text(if (isGame) "视角灵敏度" else "指针灵敏度", color = Color.White, fontSize = 12.5.sp)
            Text(String.format("%.2fx", sens), color = p.cyan, fontSize = 12.sp, fontFamily = FontFamily.Monospace)
        }
        Slider(
            value = sens,
            onValueChange = { v ->
                manager.updateSettings({
                    if (isGame) it.copy(gameMouseSensitivity = v) else it.copy(trackpadSensitivity = v)
                })
            },
            valueRange = 0.4f..3.5f,
            colors = SliderDefaults.colors(thumbColor = Color.White, activeTrackColor = p.brand),
        )
        StrataSettingToggleRow(
            title = "双指自然滚动方向",
            checked = settings.naturalScrolling,
            darkOverlay = true,
            onCheckedChange = { v -> manager.updateSettings({ it.copy(naturalScrolling = v) }) },
        )
        StrataSettingToggleRow(
            title = "双指捏合画面缩放",
            checked = settings.pinchZoomEnabled,
            darkOverlay = true,
            onCheckedChange = { v -> manager.updateSettings({ it.copy(pinchZoomEnabled = v) }) },
        )
        StrataSettingToggleRow(
            title = "Command / Meta 映射为 Windows 键",
            checked = settings.cmdMapsToWin,
            darkOverlay = true,
            onCheckedChange = { v -> manager.updateSettings({ it.copy(cmdMapsToWin = v) }) },
        )
        StrataSettingToggleRow(
            title = "Fn 映射为 Esc",
            checked = settings.fnMapsToEsc,
            darkOverlay = true,
            onCheckedChange = { v -> manager.updateSettings({ it.copy(fnMapsToEsc = v) }) },
        )
    }

    SubCard("游戏按键与语音麦") {
        StrataSettingToggleRow(
            title = "悬浮鼠标按键",
            checked = showFloatingMouse,
            darkOverlay = true,
            onCheckedChange = onToggleFloatingMouse,
        )
        StrataSettingToggleRow(
            title = "虚拟游戏按键映射层",
            checked = showVirtualControls,
            darkOverlay = true,
            onCheckedChange = onToggleVirtualControls,
        )
        Button(
            onClick = onOpenVirtualEditor,
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(10.dp),
        ) {
            Icon(Icons.Rounded.Gamepad, contentDescription = null, modifier = Modifier.size(17.dp))
            Spacer(Modifier.width(6.dp))
            Text("打开按键布局编辑器与预设库", fontSize = 12.5.sp)
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text("双向语音麦克风", color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium)
                Text("Opus 48kHz · ${snap.micState.label}", color = Color.White.copy(alpha = 0.6f), fontSize = 11.sp)
            }
            IconButton(
                onClick = {
                    val granted = ContextCompat.checkSelfPermission(
                        context,
                        Manifest.permission.RECORD_AUDIO,
                    ) == PackageManager.PERMISSION_GRANTED
                    if (!granted) onRequestMicPerm() else manager.toggleMicUplink(true)
                },
            ) {
                Icon(
                    if (snap.micState == MicUplinkState.ACTIVE) Icons.Rounded.Mic else Icons.Rounded.MicOff,
                    contentDescription = "麦克风",
                    tint = if (snap.micState == MicUplinkState.ACTIVE) p.online else Color.White,
                )
            }
        }
        if (snap.micState == MicUplinkState.ACTIVE) {
            MicLevelIndicatorBar(manager = manager)
        }
    }
}

@Composable
private fun MicLevelIndicatorBar(manager: StrataSessionManager) {
    val p = LocalStrataPalette.current
    val level by manager.micLevel.collectAsState()
    LinearProgressIndicator(
        progress = { level.coerceIn(0f, 1f) },
        modifier = Modifier
            .fillMaxWidth()
            .height(5.dp)
            .clip(CircleShape),
        color = p.online,
    )
}

@Composable
private fun SecuritySubpage(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    canChangeHostState: Boolean,
    localMuted: Boolean,
    onToggleLocalMute: (Boolean) -> Unit,
) {
    val p = LocalStrataPalette.current
    SubCard("电脑防窥隐私幕布（仅遮挡物理屏幕）") {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            listOf("off" to "关闭", "black" to "纯黑防窥", "wallpaper" to "壁纸防窥").forEach { (id, label) ->
                val active = snap.privacyMode == id
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .height(36.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .background(if (active) p.brand else Color(0x1AFFFFFF))
                        .clickable(enabled = canChangeHostState) { manager.setPrivacyMode(id) },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(label, color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                }
            }
        }
        Text(
            "提示：Windows UAC 管理员提权弹窗位于系统安全桌面，应用级隐私幕布无法遮挡 UAC 弹窗。",
            color = Color.White.copy(alpha = 0.56f),
            fontSize = 11.sp,
            lineHeight = 15.sp,
        )
    }

    SubCard("电脑端外放与锁屏") {
        StrataSettingToggleRow(
            title = "电脑端静音 (Host Mute)",
            subtitle = "防止远程声音从电脑扬声器外放",
            checked = snap.hostMuted,
            enabled = canChangeHostState,
            darkOverlay = true,
            onCheckedChange = { manager.toggleHostMute() },
        )
        StrataSettingToggleRow(
            title = "本地声音静音",
            subtitle = "静音当前手机/平板远控声音输出",
            checked = localMuted,
            darkOverlay = true,
            onCheckedChange = onToggleLocalMute,
        )
        StrataSettingToggleRow(
            title = "游戏英文键盘锁",
            subtitle = "防止游戏按键触发电脑端中文输入法候选框",
            checked = snap.gameImeEnglish,
            enabled = canChangeHostState,
            darkOverlay = true,
            onCheckedChange = { manager.toggleGameImeEnglish() },
        )
        ActionSubRow(Icons.Rounded.Lock, "立即锁定电脑屏幕 (Win+L)") {
            manager.lockRemotePc()
            manager.showToast("已发送锁屏指令")
        }
    }
}

@Composable
private fun ToolsSubpage(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    clipInput: String,
    onClipInputChange: (String) -> Unit,
    onPickClipboardImage: () -> Unit,
    onOpenFiles: () -> Unit,
    onOpenTerminal: () -> Unit,
    onCloseDrawer: () -> Unit,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    SubCard("实用远控工具") {
        ActionSubRow(Icons.Rounded.FolderOpen, "文件双向传输（支持 .part 断点续传）") {
            onCloseDrawer()
            onOpenFiles()
        }
        ActionSubRow(Icons.Rounded.Terminal, "远程命令行终端 (ConPTY)") {
            onCloseDrawer()
            onOpenTerminal()
        }
        ActionSubRow(Icons.Rounded.ContentPaste, "一键发送本机系统剪贴板到电脑") {
            val cm = context.getSystemService(ClipboardManager::class.java)
            val txt = cm?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString().orEmpty()
            if (txt.isNotEmpty()) {
                manager.pushClipboardTextToHost(txt)
            } else {
                manager.showToast("本机剪贴板暂无文本")
            }
        }
        ActionSubRow(Icons.Rounded.ContentCopy, "读取电脑端剪贴板到本机") {
            manager.pullClipboardFromHost()
            manager.showToast("已请求读取电脑剪贴板")
        }
        ActionSubRow(Icons.Rounded.Refresh, "强制刷新关键帧（解决花屏）") {
            manager.requestKeyframe(true)
            manager.showToast("已请求电脑重发关键帧")
        }
    }

    SubCard("发送文字或图片到电脑剪贴板") {
        OutlinedTextField(
            value = clipInput,
            onValueChange = onClipInputChange,
            label = { Text("输入发送给电脑的文本") },
            maxLines = 3,
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(10.dp),
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(
                onClick = {
                    manager.pushClipboardTextToHost(clipInput)
                    onClipInputChange("")
                },
                enabled = clipInput.isNotEmpty(),
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(10.dp),
            ) { Text("发送到电脑", fontSize = 12.sp) }
            OutlinedButton(
                onClick = onPickClipboardImage,
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(10.dp),
            ) {
                Icon(Icons.Rounded.PhotoLibrary, contentDescription = null, tint = p.cyan, modifier = Modifier.size(16.dp))
                Spacer(Modifier.width(4.dp))
                Text("发图片", color = Color.White, fontSize = 12.sp)
            }
        }
    }
}

@Composable
private fun MoreSubpage(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    showStatsOverlay: Boolean,
    onToggleStatsOverlay: (Boolean) -> Unit,
    autoCollapseRail: Boolean,
    onToggleAutoCollapseRail: (Boolean) -> Unit,
) {
    val p = LocalStrataPalette.current
    val settings by manager.settings.collectAsState()

    SubCard("界面显示") {
        StrataSettingToggleRow(
            title = "左上角极简传输 HUD",
            checked = showStatsOverlay,
            darkOverlay = true,
            onCheckedChange = onToggleStatsOverlay,
        )
        StrataSettingToggleRow(
            title = "自动收起右侧边栏",
            checked = autoCollapseRail,
            darkOverlay = true,
            onCheckedChange = onToggleAutoCollapseRail,
        )
        StrataSettingToggleRow(
            title = "退至后台自动进入画中画",
            checked = settings.autoEnterPip,
            darkOverlay = true,
            onCheckedChange = { v -> manager.updateSettings({ it.copy(autoEnterPip = v) }) },
        )
    }

    MoreSubpageStatsCard(manager = manager, snap = snap)
}

@Composable
private fun MoreSubpageStatsCard(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
) {
    val p = LocalStrataPalette.current
    val stats by manager.streamStats.collectAsState()
    val tel = stats.telemetry
    val route = tel.route.ifBlank { snap.routeLabel.ifBlank { "直连" } }
    val bitrateMbps = tel.bitrateKbps / 1000.0
    val bitrateStr = if (bitrateMbps >= 1.0) String.format("%.1f Mbps", bitrateMbps) else "${tel.bitrateKbps} Kbps"
    val fps = if (tel.fps > 0.1) tel.fps else stats.decodedFps

    SubCard("连接线路实时信息") {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("当前线路：$route", color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
            if (tel.upgrading) {
                Text(
                    "↗探测直连中",
                    color = p.cyan,
                    fontSize = 10.sp,
                    modifier = Modifier
                        .clip(CircleShape)
                        .background(p.brand.copy(alpha = 0.28f))
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
            }
        }
        val codecStr = buildString {
            append(if (snap.videoIsHevc) "HEVC" else "H.264")
            if (snap.videoHdr10) append(" HDR10")
            if (snap.yuv444) append(" 4:4:4")
        }
        Text(
            "分辨率：${snap.videoWidth}×${snap.videoHeight} · $codecStr",
            color = Color.White.copy(alpha = 0.78f),
            fontSize = 11.5.sp,
            fontFamily = FontFamily.Monospace,
        )
        Text(
            "实时速率：${fps.roundToInt()} fps · $bitrateStr · RTT ${tel.rttMs}ms · 抖动 ${String.format("%.1f", tel.jitterMs)}ms · 解码 ${String.format("%.1f", stats.decodeLatencyMs)}ms",
            color = Color.White.copy(alpha = 0.78f),
            fontSize = 11.5.sp,
            fontFamily = FontFamily.Monospace,
        )
        Text(
            "丢包与纠错：丢包 ${String.format("%.1f", tel.lossPct)}% · FEC 恢复 ${tel.fecRecovered} 包 · 重传 ${tel.nackRetransmits} 次",
            color = Color.White.copy(alpha = 0.68f),
            fontSize = 11.5.sp,
            fontFamily = FontFamily.Monospace,
        )
    }
}

@Composable
private fun SystemShortcutsSubpage(
    manager: StrataSessionManager,
    onConfirmPower: (String) -> Unit,
    onDisconnect: () -> Unit,
    onCloseDrawer: () -> Unit,
) {
    val p = LocalStrataPalette.current

    fun sendCombo(vararg keys: Triple<Int, Int, Boolean>) {
        keys.forEach { (vk, scan, ext) -> manager.touchController.sendVirtualKeyState(vk, scan, true, ext) }
        keys.reversed().forEach { (vk, scan, ext) -> manager.touchController.sendVirtualKeyState(vk, scan, false, ext) }
    }

    SubCard("常用编辑与窗口") {
        val items = listOf(
            Triple("复制 Ctrl+C", Icons.Rounded.ContentCopy) { sendCombo(Triple(0xA2, 0x1D, false), Triple(0x43, 0x2E, false)) },
            Triple("粘贴 Ctrl+V", Icons.Rounded.ContentPaste) { sendCombo(Triple(0xA2, 0x1D, false), Triple(0x56, 0x2F, false)) },
            Triple("撤销 Ctrl+Z", Icons.AutoMirrored.Rounded.Undo) { sendCombo(Triple(0xA2, 0x1D, false), Triple(0x5A, 0x2C, false)) },
            Triple("全选 Ctrl+A", Icons.Rounded.CheckCircle) { sendCombo(Triple(0xA2, 0x1D, false), Triple(0x41, 0x1E, false)) },
            Triple("切换 Alt+Tab", Icons.Rounded.Apps) { sendCombo(Triple(0xA4, 0x38, false), Triple(0x09, 0x0F, false)) },
            Triple("显示桌面 Win+D", Icons.Rounded.DesktopWindows) { sendCombo(Triple(0x5B, 0x5B, true), Triple(0x44, 0x20, false)) },
        )
        items.chunked(2).forEach { pair ->
            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                pair.forEach { (label, icon, act) ->
                    Column(
                        modifier = Modifier
                            .weight(1f)
                            .height(52.dp)
                            .clip(RoundedCornerShape(10.dp))
                            .background(Color(0x1AFFFFFF))
                            .clickable(onClick = act),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.Center,
                    ) {
                        Icon(icon, contentDescription = null, tint = Color.White, modifier = Modifier.size(16.dp))
                        Spacer(Modifier.height(3.dp))
                        Text(label, color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium, maxLines = 1)
                    }
                }
            }
        }
    }

    SubCard("Windows 系统与电源") {
        ActionSubRow(Icons.Rounded.Lock, "锁定电脑 (Win+L)") {
            manager.lockRemotePc()
            manager.showToast("已发送锁屏指令")
        }
        ActionSubRow(Icons.Rounded.Speed, "任务管理器 (Ctrl+Shift+Esc)") {
            sendCombo(Triple(0xA2, 0x1D, false), Triple(0xA0, 0x2A, false), Triple(0x1B, 0x01, false))
            onCloseDrawer()
        }
        ActionSubRow(Icons.Rounded.Security, "安全注意键 (Ctrl+Alt+Del)") {
            manager.sendCtrlAltDel()
            onCloseDrawer()
        }
        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Box(
                modifier = Modifier
                    .weight(1f)
                    .height(40.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .background(p.warn.copy(alpha = 0.24f))
                    .clickable { onConfirmPower("restart") },
                contentAlignment = Alignment.Center,
            ) {
                Text("重启电脑", color = Color(0xFFFBBF24), fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
            }
            Box(
                modifier = Modifier
                    .weight(1f)
                    .height(40.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .background(p.danger.copy(alpha = 0.24f))
                    .clickable { onConfirmPower("shutdown") },
                contentAlignment = Alignment.Center,
            ) {
                Text("关闭电脑", color = Color(0xFFFF7A7A), fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
            }
        }
        Button(
            onClick = onDisconnect,
            colors = ButtonDefaults.buttonColors(containerColor = p.danger),
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(12.dp),
        ) {
            Icon(Icons.Rounded.PowerSettingsNew, contentDescription = null, modifier = Modifier.size(18.dp))
            Spacer(Modifier.width(6.dp))
            Text("断开本次远程连接", fontWeight = FontWeight.SemiBold)
        }
    }
}
