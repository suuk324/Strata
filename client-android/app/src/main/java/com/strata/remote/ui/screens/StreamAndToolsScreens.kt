package com.strata.remote.ui.screens

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.BitmapFactory
import android.os.Build
import android.util.Base64
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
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
import androidx.compose.foundation.layout.WindowInsets as ComposeWindowInsets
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
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.InsertDriveFile
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.Apps
import androidx.compose.material.icons.rounded.ArrowUpward
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ChevronLeft
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material.icons.rounded.DesktopWindows
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.Folder
import androidx.compose.material.icons.rounded.FolderOpen
import androidx.compose.material.icons.rounded.Gamepad
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.Mic
import androidx.compose.material.icons.rounded.MicOff
import androidx.compose.material.icons.rounded.Mouse
import androidx.compose.material.icons.rounded.PhotoLibrary
import androidx.compose.material.icons.rounded.PowerSettingsNew
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Security
import androidx.compose.material.icons.rounded.Speed
import androidx.compose.material.icons.rounded.Terminal
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material.icons.rounded.UploadFile
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material.icons.rounded.VolumeOff
import androidx.compose.material.icons.rounded.VolumeUp
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Tab
import androidx.compose.material3.TabRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import com.strata.remote.AspectScaleMode
import com.strata.remote.ConnectionPhase
import com.strata.remote.FilePathGuard
import com.strata.remote.HostCapabilities
import com.strata.remote.MicUplinkState
import com.strata.remote.ScenePreset
import com.strata.remote.SessionUiSnapshot
import com.strata.remote.StrataSessionManager
import com.strata.remote.TerminalUiState
import com.strata.remote.TouchAndPeripheralController
import com.strata.remote.TouchControlMode
import com.strata.remote.ui.components.FloatingMouseButtonsOverlay
import com.strata.remote.ui.components.KeyboardShortcutBar
import com.strata.remote.ui.components.VirtualControlStore
import com.strata.remote.ui.components.VirtualControlsOverlay
import com.strata.remote.ui.components.VirtualMouseSilhouetteWidget
import com.strata.remote.ui.theme.LocalStrataPalette
import kotlinx.coroutines.delay
import kotlin.math.roundToInt

private enum class ControlCenterSection(val label: String) {
    QUALITY("画质"),
    DISPLAY("屏幕"),
    WINDOWS("窗口"),
    PERIPHERALS("外设"),
    SECURITY("安全"),
    TOOLS("工具"),
    QUICK("快捷"),
}

@Composable
fun StreamWorkspaceScreen(
    manager: StrataSessionManager,
    onExitToHome: () -> Unit,
) {
    val context = LocalContext.current
    val snap by manager.session.collectAsState()
    val settings by manager.settings.collectAsState()
    val isHeadless = snap.target?.let {
        (it as? com.strata.remote.ActiveConnectionTarget.GroupDevice)?.headless == true ||
            (it as? com.strata.remote.ActiveConnectionTarget.ManualHost)?.headless == true
    } == true

    BackHandler {
        manager.disconnectSession()
        onExitToHome()
    }

    if (isHeadless) {
        HeadlessWorkspaceScreen(manager = manager, snap = snap, onExit = {
            manager.disconnectSession()
            onExitToHome()
        })
        return
    }

    // Immersive fullscreen while in visual stream
    DisposableEffect(Unit) {
        val act = context as? Activity
        if (act != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            act.window.insetsController?.let { ctrl ->
                ctrl.hide(WindowInsets.Type.statusBars() or WindowInsets.Type.navigationBars())
                ctrl.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            }
        }
        onDispose {
            if (act != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                act.window.insetsController?.show(WindowInsets.Type.statusBars() or WindowInsets.Type.navigationBars())
            }
        }
    }

    val vctrlStore = remember { VirtualControlStore(context) }
    var virtualProfile by remember { mutableStateOf(vctrlStore.loadActiveProfile()) }
    var showVirtualControls by remember { mutableStateOf(false) }
    var editVirtualControls by remember { mutableStateOf(false) }
    var showFloatingMouse by remember { mutableStateOf(false) }
    var showKeyboard by remember { mutableStateOf(false) }
    var showControlCenter by remember { mutableStateOf(false) }
    var initialControlSection by remember { mutableStateOf(ControlCenterSection.QUALITY) }
    var hudExpanded by remember { mutableStateOf(false) }
    var localMuted by remember { mutableStateOf(false) }

    var showFileTransferModal by remember { mutableStateOf(false) }
    var showTerminalModal by remember { mutableStateOf(false) }

    // 3.5s Auto-collapse right edge rail timer
    var railExpanded by remember { mutableStateOf(true) }
    var lastRailTouchMs by remember { mutableLongStateOf(System.currentTimeMillis()) }

    fun bumpRailActivity() {
        railExpanded = true
        lastRailTouchMs = System.currentTimeMillis()
    }

    LaunchedEffect(railExpanded, lastRailTouchMs, showControlCenter, showKeyboard) {
        if (railExpanded && !showControlCenter) {
            delay(3500L)
            if (System.currentTimeMillis() - lastRailTouchMs >= 3400L) {
                railExpanded = false
            }
        }
    }

    LaunchedEffect(manager) {
        manager.onKeyboardToggleRequested = {
            showKeyboard = !showKeyboard
            bumpRailActivity()
        }
        manager.onControlCenterToggleRequested = {
            showControlCenter = !showControlCenter
            bumpRailActivity()
        }
    }

    var zoomTransform by remember { mutableStateOf(Triple(1f, 0f, 0f)) }

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black),
    ) {
        val isPortrait = maxHeight > maxWidth

        // Video Surface + Hardware 240Hz Cursor + Native Touch/Peripheral View
        Box(
            modifier = Modifier
                .fillMaxSize()
                .onSizeChanged { sz ->
                    manager.touchController.viewWidth = sz.width.toFloat()
                    manager.touchController.viewHeight = sz.height.toFloat()
                },
        ) {
            AndroidView(
                modifier = Modifier
                    .fillMaxSize()
                    .graphicsLayer {
                        scaleX = zoomTransform.first
                        scaleY = zoomTransform.first
                        translationX = zoomTransform.second
                        translationY = zoomTransform.third
                    },
                factory = { ctx ->
                    SurfaceView(ctx).apply {
                        holder.addCallback(
                            object : SurfaceHolder.Callback {
                                override fun surfaceCreated(h: SurfaceHolder) {
                                    manager.attachVideoSurface(h.surface)
                                    zoomTransform = Triple(
                                        manager.touchController.zoom,
                                        manager.touchController.panX,
                                        manager.touchController.panY,
                                    )
                                }

                                override fun surfaceChanged(h: SurfaceHolder, format: Int, w: Int, h2: Int) {
                                    manager.updateCursorTransform()
                                }

                                override fun surfaceDestroyed(h: SurfaceHolder) {
                                    manager.detachVideoSurface()
                                }
                            },
                        )
                    }
                },
            )

            // 240Hz independent hardware cursor overlay
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { manager.cursorView },
            )

            // Native raw Touch, Stylus, External Mouse, PointerCapture, Keyboard & Bluetooth Gamepad receiver
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { ctx ->
                    PeripheralInputView(ctx, manager.touchController)
                },
                update = { view ->
                    view.controller = manager.touchController
                    manager.touchController.attachPointerCaptureIfNeeded(view)
                },
            )
        }

        // Virtual Gamepad / Key Overlay
        if (showVirtualControls || editVirtualControls) {
            VirtualControlsOverlay(
                profile = virtualProfile,
                editMode = editVirtualControls,
                controller = manager.touchController,
                onProfileChange = { updated ->
                    virtualProfile = updated
                    vctrlStore.saveActiveProfile(updated)
                },
                onExitEdit = { editVirtualControls = false },
            )
        }

        // Floating Mouse Widget
        if (showFloatingMouse && !editVirtualControls) {
            if (settings.touchMode == TouchControlMode.DIRECT_TOUCH) {
                VirtualMouseSilhouetteWidget(
                    controller = manager.touchController,
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .windowInsetsPadding(ComposeWindowInsets.safeDrawing)
                        .padding(16.dp),
                )
            } else {
                FloatingMouseButtonsOverlay(
                    controller = manager.touchController,
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .windowInsetsPadding(ComposeWindowInsets.safeDrawing)
                        .padding(16.dp),
                )
            }
        }

        // Real 500ms Telemetry HUD (Left-Top Safe Inset)
        if (snap.phase == ConnectionPhase.CONNECTED) {
            StreamHudPill(
                snap = snap,
                expanded = hudExpanded,
                onToggle = { hudExpanded = !hudExpanded },
                modifier = Modifier
                    .align(Alignment.TopStart)
                    .windowInsetsPadding(ComposeWindowInsets.safeDrawing)
                    .padding(10.dp),
            )
        }

        // Floating Transient Notice Banner (Route upgrade / Mic status / Host notice)
        snap.noticeBanner?.let { msg ->
            Surface(
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .windowInsetsPadding(ComposeWindowInsets.safeDrawing)
                    .padding(top = 12.dp),
                shape = RoundedCornerShape(14.dp),
                color = Color(0xD91A2234),
                border = BorderStroke(1.dp, Color(0x4438BDF8)),
            ) {
                Row(
                    modifier = Modifier
                        .clickable { manager.clearNoticeBanner() }
                        .padding(horizontal = 14.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(msg, color = Color.White, fontSize = 12.sp)
                    Icon(Icons.Rounded.Close, contentDescription = null, tint = Color.White.copy(alpha = 0.7f), modifier = Modifier.size(14.dp))
                }
            }
        }

        // Received Host Image Clipboard Preview Banner
        snap.receivedClipboardImage?.let { img ->
            Surface(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .windowInsetsPadding(ComposeWindowInsets.safeDrawing)
                    .padding(bottom = if (showKeyboard) 220.dp else 72.dp),
                shape = RoundedCornerShape(16.dp),
                color = Color(0xEB151A28),
                border = BorderStroke(1.dp, Color(0x4438BDF8)),
            ) {
                Row(
                    modifier = Modifier.padding(10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Image(
                        bitmap = img.asImageBitmap(),
                        contentDescription = "电脑剪贴板图片",
                        modifier = Modifier.size(48.dp).clip(RoundedCornerShape(8.dp)),
                    )
                    Column {
                        Text("收到电脑剪贴板图片", color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium)
                        Text("${img.width}x${img.height} PNG", color = Color(0xFF94A3B8), fontSize = 11.sp)
                    }
                    IconButton(onClick = { manager.dismissReceivedClipboardImage() }) {
                        Icon(Icons.Rounded.Close, contentDescription = "关闭", tint = Color.White)
                    }
                }
            }
        }

        // Right 4-Button Rail (3.5s auto-collapse to edge pill) OR Portrait Bottom Dock
        if (isPortrait && !showKeyboard) {
            Surface(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .windowInsetsPadding(ComposeWindowInsets.safeDrawing)
                    .padding(bottom = 10.dp),
                shape = RoundedCornerShape(22.dp),
                color = Color(0xCC161C2C),
                border = BorderStroke(1.dp, Color(0x2EFFFFFF)),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    RailIconButton(Icons.Rounded.Tune, "控制") {
                        initialControlSection = ControlCenterSection.QUALITY
                        showControlCenter = true
                    }
                    RailIconButton(Icons.Rounded.Keyboard, "键盘") {
                        showKeyboard = !showKeyboard
                    }
                    RailIconButton(Icons.Rounded.DesktopWindows, "桌面") {
                        // Win + D
                        manager.touchController.sendVirtualKeyState(0x5B, 0x5B, true, true)
                        manager.touchController.sendVirtualKeyTap(0x44, 0x20, false)
                        manager.touchController.sendVirtualKeyState(0x5B, 0x5B, false, true)
                    }
                    RailIconButton(Icons.Rounded.Apps, "窗口") {
                        manager.requestSourcesAndApps()
                        initialControlSection = ControlCenterSection.WINDOWS
                        showControlCenter = true
                    }
                }
            }
        } else {
            Box(
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .windowInsetsPadding(ComposeWindowInsets.safeDrawing)
                    .padding(end = 8.dp),
            ) {
                if (!railExpanded) {
                    Surface(
                        shape = RoundedCornerShape(16.dp),
                        color = Color(0x99161C2C),
                        border = BorderStroke(1.dp, Color(0x2EFFFFFF)),
                        modifier = Modifier
                            .clip(RoundedCornerShape(16.dp))
                            .clickable { bumpRailActivity() },
                    ) {
                        Icon(
                            Icons.Rounded.ChevronLeft,
                            contentDescription = "展开快捷栏",
                            tint = Color.White,
                            modifier = Modifier.padding(horizontal = 4.dp, vertical = 18.dp),
                        )
                    }
                } else {
                    Surface(
                        shape = RoundedCornerShape(20.dp),
                        color = Color(0xCC161C2C),
                        border = BorderStroke(1.dp, Color(0x33FFFFFF)),
                    ) {
                        Column(
                            modifier = Modifier.padding(horizontal = 6.dp, vertical = 10.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                        ) {
                            RailIconButton(Icons.Rounded.Tune, "控制") {
                                bumpRailActivity()
                                initialControlSection = ControlCenterSection.QUALITY
                                showControlCenter = true
                            }
                            RailIconButton(Icons.Rounded.Keyboard, "键盘") {
                                bumpRailActivity()
                                showKeyboard = !showKeyboard
                            }
                            RailIconButton(Icons.Rounded.DesktopWindows, "桌面") {
                                bumpRailActivity()
                                manager.touchController.sendVirtualKeyState(0x5B, 0x5B, true, true)
                                manager.touchController.sendVirtualKeyTap(0x44, 0x20, false)
                                manager.touchController.sendVirtualKeyState(0x5B, 0x5B, false, true)
                            }
                            RailIconButton(Icons.Rounded.Apps, "窗口") {
                                bumpRailActivity()
                                manager.requestSourcesAndApps()
                                initialControlSection = ControlCenterSection.WINDOWS
                                showControlCenter = true
                            }
                            IconButton(
                                onClick = { railExpanded = false },
                                modifier = Modifier.size(28.dp),
                            ) {
                                Icon(Icons.Rounded.ChevronRight, contentDescription = "收起", tint = Color(0x99FFFFFF), modifier = Modifier.size(16.dp))
                            }
                        }
                    }
                }
            }
        }

        // Virtual On-screen PC Keyboard + Chinese IME Bar
        if (showKeyboard) {
            KeyboardShortcutBar(
                controller = manager.touchController,
                onClose = { showKeyboard = false },
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .windowInsetsPadding(ComposeWindowInsets.safeDrawing),
            )
        }

        // Connecting / Reconnecting / Failure Overlay
        if (snap.phase != ConnectionPhase.CONNECTED) {
            ConnectingOrErrorOverlay(
                snap = snap,
                onRetry = { manager.retryActiveConnection() },
                onCancel = {
                    manager.disconnectSession()
                    onExitToHome()
                },
            )
        }

        // Right-side Sliding Control Center Drawer (aligns 1:1 with iOS ControlCenterOverlay)
        AnimatedVisibility(
            visible = showControlCenter,
            enter = slideInHorizontally { it } + fadeIn(),
            exit = slideOutHorizontally { it } + fadeOut(),
            modifier = Modifier.align(Alignment.CenterEnd),
        ) {
            ControlCenterDrawer(
                manager = manager,
                snap = snap,
                initialSection = initialControlSection,
                showVirtualControls = showVirtualControls,
                onToggleVirtualControls = { showVirtualControls = it },
                onOpenVirtualEditor = {
                    showControlCenter = false
                    showVirtualControls = true
                    editVirtualControls = true
                },
                showFloatingMouse = showFloatingMouse,
                onToggleFloatingMouse = { showFloatingMouse = it },
                localMuted = localMuted,
                onToggleLocalMute = {
                    localMuted = it
                    manager.toggleLocalAudioMute(it)
                },
                onOpenFiles = {
                    showControlCenter = false
                    manager.browseRemotePath("")
                    showFileTransferModal = true
                },
                onOpenTerminal = {
                    showControlCenter = false
                    if (snap.terminalState == TerminalUiState.IDLE) {
                        manager.openTerminal()
                    }
                    showTerminalModal = true
                },
                onDisconnect = {
                    showControlCenter = false
                    manager.disconnectSession()
                    onExitToHome()
                },
                onClose = { showControlCenter = false },
            )
        }
    }

    if (showFileTransferModal) {
        FileTransferModal(
            manager = manager,
            snap = snap,
            onDismiss = { showFileTransferModal = false },
        )
    }

    if (showTerminalModal) {
        RemoteTerminalModal(
            manager = manager,
            snap = snap,
            onDismiss = { showTerminalModal = false },
        )
    }
}

@Composable
private fun RailIconButton(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    label: String,
    onClick: () -> Unit,
) {
    Column(
        modifier = Modifier
            .clip(RoundedCornerShape(12.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = 8.dp, vertical = 5.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(icon, contentDescription = label, tint = Color.White, modifier = Modifier.size(20.dp))
        Text(label, color = Color(0xCCFFFFFF), fontSize = 10.sp)
    }
}

@Composable
private fun StreamHudPill(
    snap: SessionUiSnapshot,
    expanded: Boolean,
    onToggle: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val tel = snap.telemetry
    val routeText = tel.route.ifBlank { snap.routeLabel.ifBlank { "直连" } }
    val fpsVal = if (tel.fps > 0.1) tel.fps else snap.decodedFps
    val isRelayed = routeText.contains("中转") || routeText.contains("TURN", ignoreCase = true)
    val dotColor = if (isRelayed) Color(0xFFF59E0B) else Color(0xFF10B981)

    Surface(
        modifier = modifier
            .clip(RoundedCornerShape(14.dp))
            .clickable(onClick = onToggle),
        shape = RoundedCornerShape(14.dp),
        color = Color(0xA6111520),
        border = BorderStroke(1.dp, Color(0x28FFFFFF)),
    ) {
        Column(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Box(modifier = Modifier.size(7.dp).clip(CircleShape).background(dotColor))
                Text(
                    "$routeText · ${fpsVal.roundToInt()}fps · ${tel.rttMs}ms",
                    color = Color.White,
                    fontFamily = FontFamily.Monospace,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Medium,
                )
                if (tel.upgrading) {
                    Text("直连探测中", color = Color(0xFF38BDF8), fontSize = 10.sp)
                }
            }
            if (expanded) {
                val codecLabel = buildString {
                    append(if (snap.videoIsHevc) "HEVC" else "H.264")
                    if (snap.videoHdr10) append(" HDR10")
                    if (snap.yuv444) append(" 4:4:4")
                }
                val bitrateMbps = tel.bitrateKbps / 1000.0
                Text(
                    "$codecLabel · ${snap.videoWidth}x${snap.videoHeight} · ${String.format("%.1f", bitrateMbps)}Mbps · 解码 ${String.format("%.1f", snap.decodeLatencyMs)}ms",
                    color = Color(0xFFCBD5E1),
                    fontFamily = FontFamily.Monospace,
                    fontSize = 10.sp,
                )
                Text(
                    "抖动 ${String.format("%.1f", tel.jitterMs)}ms · 丢包 ${String.format("%.2f", tel.lossPct)}% · FEC修复 ${tel.fecRecovered} · 重传 ${tel.nackRetransmits}",
                    color = Color(0xFF94A3B8),
                    fontFamily = FontFamily.Monospace,
                    fontSize = 10.sp,
                )
            }
        }
    }
}

@Composable
private fun ConnectingOrErrorOverlay(
    snap: SessionUiSnapshot,
    onRetry: () -> Unit,
    onCancel: () -> Unit,
) {
    val p = LocalStrataPalette.current
    val isFailure = snap.phase == ConnectionPhase.ERROR || snap.phase == ConnectionPhase.CLOSED
    val stage = snap.phase.stageIndex
    val steps = listOf("局域网", "P2P 直连", "5G 穿透", "中转通道", "进入桌面")

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color(0xC00B0F1A)),
        contentAlignment = Alignment.Center,
    ) {
        Surface(
            modifier = Modifier
                .fillMaxWidth(0.86f)
                .padding(16.dp),
            shape = RoundedCornerShape(22.dp),
            color = Color(0xFF1A1F2E),
            border = BorderStroke(1.dp, Color(0x33FFFFFF)),
        ) {
            Column(
                modifier = Modifier.padding(22.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                if (isFailure) {
                    Icon(Icons.Rounded.ErrorOutline, contentDescription = null, tint = p.danger, modifier = Modifier.size(44.dp))
                    Text(snap.phase.displayTitle, fontWeight = FontWeight.Bold, fontSize = 18.sp, color = Color.White)
                    Text(
                        snap.errorDetail?.ifBlank { snap.phaseDetail } ?: "请确认电脑端保持唤醒与联网状态，或在高级网络中跑一次一键诊断。",
                        color = Color(0xFF94A3B8),
                        fontSize = 13.sp,
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        OutlinedButton(
                            onClick = onCancel,
                            modifier = Modifier.weight(1f),
                            shape = RoundedCornerShape(12.dp),
                        ) { Text("返回列表", color = Color.White) }
                        Button(
                            onClick = onRetry,
                            modifier = Modifier.weight(1f),
                            shape = RoundedCornerShape(12.dp),
                        ) { Text("立即重试") }
                    }
                } else {
                    CircularProgressIndicator(color = p.cyan, modifier = Modifier.size(38.dp))
                    Text("正在连接 ${snap.peerName}", fontWeight = FontWeight.Bold, fontSize = 17.sp, color = Color.White)
                    Text(
                        snap.phaseDetail.ifBlank { snap.phase.displayTitle },
                        color = p.cyan,
                        fontSize = 13.sp,
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        steps.forEachIndexed { idx, label ->
                            val reached = (idx + 1) <= stage
                            Column(
                                modifier = Modifier.weight(1f),
                                horizontalAlignment = Alignment.CenterHorizontally,
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .height(4.dp)
                                        .clip(CircleShape)
                                        .background(if (reached) p.brand else Color(0x33FFFFFF)),
                                )
                                Text(
                                    label,
                                    color = if (reached) Color.White else Color(0x77FFFFFF),
                                    fontSize = 9.sp,
                                    maxLines = 1,
                                )
                            }
                        }
                    }
                    OutlinedButton(
                        onClick = onCancel,
                        shape = RoundedCornerShape(12.dp),
                    ) {
                        Text("取消连接", color = Color.White)
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ControlCenterDrawer(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    initialSection: ControlCenterSection,
    showVirtualControls: Boolean,
    onToggleVirtualControls: (Boolean) -> Unit,
    onOpenVirtualEditor: () -> Unit,
    showFloatingMouse: Boolean,
    onToggleFloatingMouse: (Boolean) -> Unit,
    localMuted: Boolean,
    onToggleLocalMute: (Boolean) -> Unit,
    onOpenFiles: () -> Unit,
    onOpenTerminal: () -> Unit,
    onDisconnect: () -> Unit,
    onClose: () -> Unit,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    val settings by manager.settings.collectAsState()
    var section by remember(initialSection) { mutableStateOf(initialSection) }
    var clipInput by remember { mutableStateOf("") }
    var confirmPowerAction by remember { mutableStateOf<String?>(null) }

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

    Surface(
        modifier = Modifier
            .fillMaxHeight()
            .width(340.dp)
            .windowInsetsPadding(ComposeWindowInsets.safeDrawing),
        color = Color(0xF0151A28),
        border = BorderStroke(1.dp, Color(0x2EFFFFFF)),
        shadowElevation = 16.dp,
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            // Drawer Header
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column {
                    Text("控制中心", fontWeight = FontWeight.Bold, fontSize = 17.sp, color = Color.White)
                    Text(snap.peerName, fontSize = 11.sp, color = Color(0xFF94A3B8))
                }
                IconButton(onClick = onClose) {
                    Icon(Icons.Rounded.Close, contentDescription = "关闭", tint = Color.White)
                }
            }

            // Section Selector Pills
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 12.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                ControlCenterSection.entries.forEach { sec ->
                    FilterChip(
                        selected = section == sec,
                        onClick = { section = sec },
                        label = { Text(sec.label, fontSize = 12.sp) },
                    )
                }
            }

            HorizontalDivider(color = Color(0x22FFFFFF), modifier = Modifier.padding(top = 4.dp))

            Column(
                modifier = Modifier
                    .weight(1f)
                    .verticalScroll(rememberScrollState())
                    .padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                when (section) {
                    ControlCenterSection.QUALITY -> {
                        Text("场景预设（再次点击已选场景可关闭恢复标准）", color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 13.sp)
                        val isBalancedDefault = snap.activePresetId == null || snap.activePresetId == "balanced"
                        Surface(
                            shape = RoundedCornerShape(14.dp),
                            color = if (isBalancedDefault) p.brand.copy(alpha = 0.22f) else Color(0x18FFFFFF),
                            border = BorderStroke(1.dp, if (isBalancedDefault) p.brand else Color(0x22FFFFFF)),
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable { manager.applyScenePreset(null) },
                        ) {
                            Row(
                                modifier = Modifier.padding(12.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column {
                                    Text("标准（默认） / 关闭场景", color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 14.sp)
                                    Text("1080p · 60fps · HEVC 4:2:0 · 15Mbps", color = Color(0xFF94A3B8), fontSize = 11.sp)
                                }
                                if (isBalancedDefault) {
                                    Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = p.cyan, modifier = Modifier.size(18.dp))
                                }
                            }
                        }
                        ScenePreset.entries.forEach { preset ->
                            val selected = snap.activePresetId == preset.id
                            val enabled = !preset.hdr10 || snap.supportsHdr10
                            Surface(
                                shape = RoundedCornerShape(14.dp),
                                color = if (selected) p.brand.copy(alpha = 0.22f) else Color(0x18FFFFFF),
                                border = BorderStroke(1.dp, if (selected) p.brand else Color(0x22FFFFFF)),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable(enabled = enabled) { manager.applyScenePreset(preset, allowToggle = true) },
                            ) {
                                Row(
                                    modifier = Modifier.padding(12.dp),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Column {
                                        Text(
                                            if (selected) "${preset.title}（再点关闭）" else preset.title,
                                            color = if (enabled) Color.White else Color.Gray,
                                            fontWeight = FontWeight.SemiBold,
                                            fontSize = 14.sp,
                                        )
                                        Text(
                                            if (enabled) preset.subtitle else "当前设备硬解不支持 10-bit HDR10",
                                            color = Color(0xFF94A3B8),
                                            fontSize = 11.sp,
                                        )
                                    }
                                    if (selected) {
                                        Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = p.cyan, modifier = Modifier.size(18.dp))
                                    }
                                }
                            }
                        }

                        Text("目标帧率", color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium)
                        FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            listOf(30, 60, 90, 120, 144).forEach { f ->
                                FilterChip(
                                    selected = snap.fps == f,
                                    onClick = { manager.updateVideoQuality(fps = f) },
                                    label = { Text("${f}fps", fontSize = 11.sp) },
                                )
                            }
                        }

                        Text("编码码率：${snap.bitrateKbps / 1000} Mbps", color = Color.White, fontSize = 13.sp)
                        Slider(
                            value = (snap.bitrateKbps / 1000f).coerceIn(2f, 80f),
                            onValueChange = { manager.updateVideoQuality(bitrateKbps = (it.roundToInt() * 1000)) },
                            valueRange = 2f..80f,
                        )

                        Text("视频编码", color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            FilterChip(
                                selected = snap.codec == "hevc",
                                enabled = snap.supportsHevc,
                                onClick = { manager.updateVideoQuality(codec = "hevc") },
                                label = { Text("HEVC (H.265)") },
                            )
                            FilterChip(
                                selected = snap.codec == "h264",
                                onClick = { manager.updateVideoQuality(codec = "h264") },
                                label = { Text("H.264 兼容") },
                            )
                        }

                        CcSwitchRow("YUV 4:4:4 无损文字增强", "设计 / 代码阅读文字边缘更锐利", snap.yuv444) {
                            manager.updateVideoQuality(yuv444 = it)
                        }
                        CcSwitchRow(
                            "10-bit HDR10 广色域",
                            if (snap.supportsHdr10) "BT.2020 + ST2084 高动态" else "本机芯片暂不支持 HEVC HDR10 硬解",
                            snap.hdr10,
                            enabled = snap.supportsHdr10 && snap.codec == "hevc",
                        ) {
                            manager.updateVideoQuality(hdr10 = it)
                        }
                    }

                    ControlCenterSection.DISPLAY -> {
                        Text("显示器与虚拟副屏", color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 13.sp)
                        if (snap.capabilities.vdd || snap.displays.any { it.isVirtual }) {
                            Button(
                                onClick = { manager.switchToVirtualDisplay120Hz() },
                                modifier = Modifier.fillMaxWidth(),
                                shape = RoundedCornerShape(12.dp),
                            ) {
                                Icon(Icons.Rounded.Speed, contentDescription = null, modifier = Modifier.size(18.dp))
                                Spacer(Modifier.width(6.dp))
                                Text("切换虚拟扩展副屏 · 120Hz")
                            }
                        }
                        if (snap.displays.isEmpty()) {
                            OutlinedButton(onClick = { manager.requestSourcesAndApps() }, shape = RoundedCornerShape(10.dp)) {
                                Text("刷新显示器列表", color = Color.White)
                            }
                        } else {
                            snap.displays.forEach { disp ->
                                val active = snap.activeDisplayIndex == disp.index && snap.activeWindowHwnd == null
                                Surface(
                                    shape = RoundedCornerShape(12.dp),
                                    color = if (active) p.brand.copy(alpha = 0.22f) else Color(0x18FFFFFF),
                                    modifier = Modifier.fillMaxWidth().clickable { manager.switchDisplay(disp.index) },
                                ) {
                                    Row(
                                        modifier = Modifier.padding(12.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Column {
                                            Text(disp.name, color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium)
                                            Text("${disp.width}x${disp.height}", color = Color(0xFF94A3B8), fontSize = 11.sp)
                                        }
                                        if (active) Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = p.cyan, modifier = Modifier.size(18.dp))
                                    }
                                }
                            }
                        }

                        HorizontalDivider(color = Color(0x22FFFFFF))
                        Text("画面适配比例", color = Color.White, fontSize = 13.sp)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            AspectScaleMode.entries.forEach { mode ->
                                FilterChip(
                                    selected = settings.aspectMode == mode,
                                    onClick = { manager.updateSettings({ it.copy(aspectMode = mode) }) },
                                    label = { Text(mode.label, fontSize = 12.sp) },
                                )
                            }
                        }
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(
                                onClick = { manager.touchController.resetZoomAndPan() },
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(10.dp),
                            ) { Text("复位 1.0x 缩放", color = Color.White, fontSize = 12.sp) }
                            OutlinedButton(
                                onClick = { manager.requestKeyframe(true) },
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(10.dp),
                            ) { Text("刷新关键帧", color = Color.White, fontSize = 12.sp) }
                        }
                    }

                    ControlCenterSection.WINDOWS -> {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text("单应用窗口采集", color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 13.sp)
                            TextButton(onClick = {
                                manager.requestSourcesAndApps()
                                manager.requestWindowThumbnails(snap.windows.map { it.hwnd })
                            }) {
                                Text("刷新缩略图", color = p.cyan, fontSize = 12.sp)
                            }
                        }
                        OutlinedButton(
                            onClick = { manager.selectWindow(null) },
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(10.dp),
                        ) {
                            Text("恢复全屏桌面采集", color = Color.White, fontSize = 12.sp)
                        }
                        snap.windows.forEach { win ->
                            val selected = snap.activeWindowHwnd == win.hwnd
                            Surface(
                                shape = RoundedCornerShape(12.dp),
                                color = if (selected) p.brand.copy(alpha = 0.25f) else Color(0x18FFFFFF),
                                modifier = Modifier.fillMaxWidth().clickable { manager.selectWindow(win.hwnd) },
                            ) {
                                Row(
                                    modifier = Modifier.padding(10.dp),
                                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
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
                                                modifier = Modifier.size(54.dp, 34.dp).clip(RoundedCornerShape(6.dp)),
                                            )
                                        }
                                    }
                                    Column(modifier = Modifier.weight(1f)) {
                                        Text(win.title, color = Color.White, fontSize = 13.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                        if (win.processName.isNotBlank()) {
                                            Text(win.processName, color = Color(0xFF94A3B8), fontSize = 11.sp)
                                        }
                                    }
                                }
                            }
                        }

                        if (snap.hostApps.isNotEmpty()) {
                            HorizontalDivider(color = Color(0x22FFFFFF))
                            Text("远程启动电脑应用", color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                            snap.hostApps.take(10).forEach { app ->
                                Surface(
                                    shape = RoundedCornerShape(10.dp),
                                    color = Color(0x18FFFFFF),
                                    modifier = Modifier.fillMaxWidth().clickable { manager.launchHostApp(app) },
                                ) {
                                    Text(
                                        app.name,
                                        color = Color.White,
                                        fontSize = 12.sp,
                                        modifier = Modifier.padding(10.dp),
                                    )
                                }
                            }
                        }
                    }

                    ControlCenterSection.PERIPHERALS -> {
                        Text("触控与指针模式", color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 13.sp)
                        TouchControlMode.entries.forEach { mode ->
                            val selected = settings.touchMode == mode
                            Surface(
                                shape = RoundedCornerShape(12.dp),
                                color = if (selected) p.brand.copy(alpha = 0.22f) else Color(0x18FFFFFF),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable { manager.updateSettings({ it.copy(touchMode = mode) }) },
                            ) {
                                Row(
                                    modifier = Modifier.padding(12.dp),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Text(mode.label, color = Color.White, fontSize = 13.sp)
                                    if (selected) Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = p.cyan, modifier = Modifier.size(16.dp))
                                }
                            }
                        }

                        CcSwitchRow("双指捏合画面缩放", "允许放大桌面细节", settings.pinchZoomEnabled) {
                            manager.updateSettings({ s -> s.copy(pinchZoomEnabled = it) })
                        }
                        CcSwitchRow("悬浮快捷鼠标按鍵", "随时呼出左右键与滚轮微调", showFloatingMouse, onToggle = onToggleFloatingMouse)
                        CcSwitchRow("虚拟游戏按键与摇杆层", "FPS/MOBA 多指同时操作", showVirtualControls, onToggle = onToggleVirtualControls)

                        Button(
                            onClick = onOpenVirtualEditor,
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(12.dp),
                        ) {
                            Icon(Icons.Rounded.Gamepad, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("打开按键布局编辑器与预设库")
                        }
                        Text("已自动兼容外接物理键鼠、手写笔压感倾角、蓝牙手柄（L1+R1+Start 快捷呼出控制中心）。", color = Color(0xFF94A3B8), fontSize = 11.sp)
                    }

                    ControlCenterSection.SECURITY -> {
                        Text("隐私防窥屏模式", color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 13.sp)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            listOf("off" to "正常显示", "black" to "电脑黑屏", "wallpaper" to "壁纸遮罩").forEach { (id, label) ->
                                FilterChip(
                                    selected = snap.privacyMode == id,
                                    onClick = { manager.setPrivacyMode(id) },
                                    label = { Text(label, fontSize = 11.sp) },
                                )
                            }
                        }

                        CcSwitchRow("电脑被控端静音", "防止远程声音从电脑外放泄露", snap.hostMuted) {
                            manager.toggleHostMute()
                        }
                        CcSwitchRow("本地扬声器静音", "暂停手机端远控音频播放", localMuted) {
                            onToggleLocalMute(it)
                        }
                        CcSwitchRow("游戏英文键盘锁", "游戏按键不触发中文输入法", snap.gameImeEnglish) {
                            manager.toggleGameImeEnglish()
                        }

                        HorizontalDivider(color = Color(0x22FFFFFF))
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text("双向麦克风语音上行", color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.Medium)
                                Text("Opus 48kHz 低延迟直通电脑虚拟麦 · ${snap.micState.label}", color = Color(0xFF94A3B8), fontSize = 11.sp)
                            }
                            IconButton(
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
                            ) {
                                Icon(
                                    if (snap.micState == MicUplinkState.ACTIVE) Icons.Rounded.Mic else Icons.Rounded.MicOff,
                                    contentDescription = "麦克风",
                                    tint = if (snap.micState == MicUplinkState.ACTIVE) p.online else Color.White,
                                )
                            }
                        }
                        if (snap.micState == MicUplinkState.ACTIVE) {
                            LinearProgressIndicator(
                                progress = { snap.micLevel.coerceIn(0f, 1f) },
                                modifier = Modifier.fillMaxWidth().height(5.dp).clip(CircleShape),
                                color = p.online,
                            )
                        }
                    }

                    ControlCenterSection.TOOLS -> {
                        Text("双向剪贴板（文字 + 图片）", color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 13.sp)
                        OutlinedTextField(
                            value = clipInput,
                            onValueChange = { clipInput = it },
                            label = { Text("输入发送给电脑的文字") },
                            maxLines = 3,
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(12.dp),
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Button(
                                onClick = {
                                    manager.pushClipboardTextToHost(clipInput)
                                    clipInput = ""
                                },
                                enabled = clipInput.isNotEmpty(),
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(10.dp),
                            ) { Text("发送到电脑", fontSize = 12.sp) }
                            OutlinedButton(
                                onClick = { manager.pullClipboardFromHost() },
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(10.dp),
                            ) { Text("读取电脑", color = Color.White, fontSize = 12.sp) }
                        }
                        OutlinedButton(
                            onClick = {
                                imageClipPicker.launch(
                                    PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly),
                                )
                            },
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(10.dp),
                        ) {
                            Icon(Icons.Rounded.PhotoLibrary, contentDescription = null, tint = p.cyan, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("选取手机图片发送到电脑剪贴板", color = Color.White, fontSize = 12.sp)
                        }

                        HorizontalDivider(color = Color(0x22FFFFFF))
                        Button(
                            onClick = onOpenFiles,
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(12.dp),
                        ) {
                            Icon(Icons.Rounded.FolderOpen, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("打开远程文件传输管理")
                        }
                        OutlinedButton(
                            onClick = onOpenTerminal,
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(12.dp),
                        ) {
                            Icon(Icons.Rounded.Terminal, contentDescription = null, tint = p.cyan, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("打开远程 PTY 终端", color = Color.White)
                        }
                    }

                    ControlCenterSection.QUICK -> {
                        Text("系统安全热键与电源控制", color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 13.sp)
                        OutlinedButton(
                            onClick = { manager.sendCtrlAltDel() },
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(12.dp),
                        ) {
                            Icon(Icons.Rounded.Security, contentDescription = null, tint = p.warn, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("发送 Ctrl + Alt + Del", color = Color.White)
                        }
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(
                                onClick = { manager.lockRemotePc() },
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(12.dp),
                            ) {
                                Icon(Icons.Rounded.Lock, contentDescription = null, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(4.dp))
                                Text("锁定电脑", color = Color.White, fontSize = 12.sp)
                            }
                            OutlinedButton(
                                onClick = {
                                    manager.touchController.sendVirtualKeyState(0xA4, 0x38, true)
                                    manager.touchController.sendVirtualKeyTap(0x09, 0x0F)
                                    manager.touchController.sendVirtualKeyState(0xA4, 0x38, false)
                                },
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(12.dp),
                            ) { Text("Alt + Tab", color = Color.White, fontSize = 12.sp) }
                        }

                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            OutlinedButton(
                                onClick = { confirmPowerAction = "restart" },
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(12.dp),
                            ) { Text("重启电脑", color = p.warn, fontSize = 12.sp) }
                            OutlinedButton(
                                onClick = { confirmPowerAction = "shutdown" },
                                modifier = Modifier.weight(1f),
                                shape = RoundedCornerShape(12.dp),
                            ) { Text("关闭电脑", color = p.danger, fontSize = 12.sp) }
                        }

                        Spacer(Modifier.height(12.dp))
                        Button(
                            onClick = onDisconnect,
                            colors = ButtonDefaults.buttonColors(containerColor = p.danger),
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(14.dp),
                        ) {
                            Icon(Icons.Rounded.PowerSettingsNew, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("断开本次远程连接", fontWeight = FontWeight.SemiBold)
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
            title = { Text(if (act == "restart") "确认重启电脑？" else "确认关闭电脑？", color = Color.White) },
            text = { Text("该指令将立即下发至被控主机执行，未保存工作可能丢失。", color = Color(0xFF94A3B8), fontSize = 13.sp) },
            confirmButton = {
                Button(
                    onClick = {
                        confirmPowerAction = null
                        manager.sendPowerAction(act)
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = p.danger),
                ) { Text("确认执行") }
            },
            dismissButton = { TextButton(onClick = { confirmPowerAction = null }) { Text("取消") } },
        )
    }
}

@Composable
private fun CcSwitchRow(
    title: String,
    subtitle: String,
    checked: Boolean,
    enabled: Boolean = true,
    onToggle: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f).padding(end = 8.dp)) {
            Text(title, color = if (enabled) Color.White else Color.Gray, fontSize = 13.sp, fontWeight = FontWeight.Medium)
            Text(subtitle, color = Color(0xFF94A3B8), fontSize = 11.sp)
        }
        Switch(checked = checked, enabled = enabled, onCheckedChange = onToggle)
    }
}

@Composable
private fun HeadlessWorkspaceScreen(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    onExit: () -> Unit,
) {
    val p = LocalStrataPalette.current
    var tabIndex by remember { mutableIntStateOf(0) }

    LaunchedEffect(snap.phase) {
        if (snap.phase == ConnectionPhase.CONNECTED) {
            manager.browseRemotePath("")
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(p.canvas)
            .windowInsetsPadding(ComposeWindowInsets.safeDrawing),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                IconButton(onClick = onExit) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "断开返回", tint = p.textPrimary)
                }
                Column {
                    Text("${snap.peerName} · 无画面管理", fontWeight = FontWeight.Bold, fontSize = 16.sp, color = p.textPrimary)
                    Text("${snap.phase.displayTitle} ${if (snap.routeLabel.isNotBlank()) "· ${snap.routeLabel}" else ""}", fontSize = 12.sp, color = p.textSecondary)
                }
            }
        }

        if (snap.phase != ConnectionPhase.CONNECTED) {
            Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                ConnectingOrErrorOverlay(snap = snap, onRetry = { manager.retryActiveConnection() }, onCancel = onExit)
            }
        } else {
            TabRow(selectedTabIndex = tabIndex, containerColor = p.card) {
                Tab(selected = tabIndex == 0, onClick = { tabIndex = 0 }, text = { Text("远程文件传输") })
                Tab(
                    selected = tabIndex == 1,
                    onClick = {
                        tabIndex = 1
                        if (snap.terminalState == TerminalUiState.IDLE) manager.openTerminal()
                    },
                    text = { Text("远程终端 PTY") },
                )
            }
            Box(modifier = Modifier.weight(1f)) {
                if (tabIndex == 0) {
                    FileTransferContent(manager = manager, snap = snap)
                } else {
                    RemoteTerminalContent(manager = manager, snap = snap)
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FileTransferModal(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    onDismiss: () -> Unit,
) {
    val p = LocalStrataPalette.current
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        containerColor = p.card,
    ) {
        Box(modifier = Modifier.fillMaxWidth().height(540.dp)) {
            FileTransferContent(manager = manager, snap = snap)
        }
    }
}

@Composable
private fun FileTransferContent(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
) {
    val p = LocalStrataPalette.current
    val uploadPicker = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenDocument(),
    ) { uri ->
        if (uri != null) manager.uploadUriToRemote(uri)
    }

    Column(
        modifier = Modifier.fillMaxSize().padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(
                onClick = {
                    val norm = snap.remotePath.replace('\\', '/').trimEnd('/')
                    val parent = norm.substringBeforeLast('/', "")
                    manager.browseRemotePath(parent)
                },
            ) {
                Icon(Icons.Rounded.ArrowUpward, contentDescription = "上级目录", tint = p.textPrimary)
            }
            Text(
                snap.remotePath.ifBlank { "此电脑 / 主目录" },
                modifier = Modifier.weight(1f),
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                fontFamily = FontFamily.Monospace,
                fontSize = 12.sp,
                color = p.textPrimary,
            )
            IconButton(onClick = { manager.browseRemotePath(snap.remotePath) }) {
                Icon(Icons.Rounded.Refresh, contentDescription = "刷新", tint = p.brand)
            }
            Button(
                onClick = { uploadPicker.launch(arrayOf("*/*")) },
                shape = RoundedCornerShape(10.dp),
                contentPadding = PaddingValues(horizontal = 10.dp, vertical = 6.dp),
            ) {
                Icon(Icons.Rounded.UploadFile, contentDescription = null, modifier = Modifier.size(16.dp))
                Spacer(Modifier.width(4.dp))
                Text("上传", fontSize = 12.sp)
            }
        }

        snap.activeTransfer?.let { tx ->
            Surface(
                shape = RoundedCornerShape(12.dp),
                color = p.surface2,
                border = BorderStroke(1.dp, if (tx.error != null) p.danger else p.brand.copy(alpha = 0.4f)),
            ) {
                Column(modifier = Modifier.fillMaxWidth().padding(10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                        Text("${if (tx.isUpload) "上传" else "下载"}：${tx.name}", fontSize = 12.sp, color = p.textPrimary, fontWeight = FontWeight.Medium)
                        Text(
                            when {
                                tx.error != null -> tx.error
                                tx.completed -> "校验通过 · 已完成"
                                else -> "${FilePathGuard.formatBytes(tx.doneBytes)} / ${FilePathGuard.formatBytes(tx.totalBytes)}"
                            },
                            fontSize = 11.sp,
                            color = if (tx.error != null) p.danger else if (tx.completed) p.online else p.cyan,
                        )
                    }
                    if (!tx.completed && tx.error == null && tx.totalBytes > 0) {
                        LinearProgressIndicator(
                            progress = { (tx.doneBytes.toFloat() / tx.totalBytes.toFloat()).coerceIn(0f, 1f) },
                            modifier = Modifier.fillMaxWidth().height(4.dp),
                        )
                    }
                    tx.savedLocalPath?.takeIf { tx.completed }?.let { localPath ->
                        Text("已保存：$localPath", fontSize = 10.sp, color = p.textSecondary)
                    }
                }
            }
        }

        if (snap.fileListLoading) {
            LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
        }
        snap.fileError?.let { err ->
            Text(err, color = p.danger, fontSize = 12.sp)
        }

        LazyColumn(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            items(snap.remoteFiles) { entry ->
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = p.surface2,
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable {
                            if (entry.isDir) {
                                manager.browseRemotePath(entry.path)
                            } else {
                                manager.downloadRemoteFile(entry)
                            }
                        },
                ) {
                    Row(
                        modifier = Modifier.padding(12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Icon(
                            if (entry.isDir) Icons.Rounded.Folder else Icons.AutoMirrored.Rounded.InsertDriveFile,
                            contentDescription = null,
                            tint = if (entry.isDir) p.warn else p.cyan,
                        )
                        Column(modifier = Modifier.weight(1f)) {
                            Text(entry.name, fontSize = 13.sp, color = p.textPrimary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            Text(
                                if (entry.isDir) "文件夹" else FilePathGuard.formatBytes(entry.sizeBytes),
                                fontSize = 11.sp,
                                color = p.textSecondary,
                            )
                        }
                        if (!entry.isDir) {
                            Icon(Icons.Rounded.Download, contentDescription = "下载", tint = p.brand, modifier = Modifier.size(18.dp))
                        }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun RemoteTerminalModal(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
    onDismiss: () -> Unit,
) {
    val p = LocalStrataPalette.current
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        containerColor = p.card,
    ) {
        Box(modifier = Modifier.fillMaxWidth().height(540.dp)) {
            RemoteTerminalContent(manager = manager, snap = snap)
        }
    }
}

@Composable
private fun RemoteTerminalContent(
    manager: StrataSessionManager,
    snap: SessionUiSnapshot,
) {
    val p = LocalStrataPalette.current
    val listState = rememberLazyListState()
    var cmdText by remember { mutableStateOf("") }

    LaunchedEffect(snap.terminalLines.size) {
        if (snap.terminalLines.isNotEmpty()) {
            listState.animateScrollToItem(snap.terminalLines.lastIndex)
        }
    }

    Column(
        modifier = Modifier.fillMaxSize().padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                FilterChip(
                    selected = snap.terminalShell == "cmd",
                    onClick = { manager.openTerminal("cmd") },
                    label = { Text("CMD", fontSize = 11.sp) },
                )
                FilterChip(
                    selected = snap.terminalShell == "powershell",
                    onClick = { manager.openTerminal("powershell") },
                    label = { Text("PowerShell", fontSize = 11.sp) },
                )
            }
            Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                TextButton(onClick = { manager.sendTerminalInput("\u0003") }) { Text("Ctrl+C", color = p.warn, fontSize = 11.sp) }
                TextButton(onClick = { manager.clearTerminalOutput() }) { Text("清屏", fontSize = 11.sp) }
            }
        }

        if (snap.terminalState == TerminalUiState.UNAVAILABLE) {
            Text(snap.terminalError ?: "远程终端启动失败", color = p.danger, fontSize = 12.sp)
        }

        Surface(
            modifier = Modifier.weight(1f).fillMaxWidth(),
            shape = RoundedCornerShape(12.dp),
            color = Color(0xFF0A0E17),
            border = BorderStroke(1.dp, Color(0x22FFFFFF)),
        ) {
            LazyColumn(
                state = listState,
                modifier = Modifier.fillMaxSize().padding(10.dp),
            ) {
                items(snap.terminalLines) { line ->
                    Text(
                        text = line,
                        color = Color(0xFFE2E8F0),
                        fontFamily = FontFamily.Monospace,
                        fontSize = 12.sp,
                        lineHeight = 16.sp,
                    )
                }
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedTextField(
                value = cmdText,
                onValueChange = { cmdText = it },
                placeholder = { Text("输入命令后回车执行…") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                keyboardActions = KeyboardActions(
                    onSend = {
                        manager.sendTerminalInput(cmdText + "\r\n")
                        cmdText = ""
                    },
                ),
                modifier = Modifier.weight(1f),
                shape = RoundedCornerShape(12.dp),
            )
            IconButton(
                onClick = {
                    manager.sendTerminalInput(cmdText + "\r\n")
                    cmdText = ""
                },
            ) {
                Icon(Icons.AutoMirrored.Rounded.Send, contentDescription = "执行命令", tint = p.cyan)
            }
        }
    }
}

@SuppressLint("ViewConstructor")
private class PeripheralInputView(
    context: Context,
    var controller: TouchAndPeripheralController,
) : View(context) {
    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (!hasFocus()) requestFocus()
        return controller.onTouchOrMouseEvent(event) || super.onTouchEvent(event)
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        return controller.onGenericMotion(event) || super.onGenericMotionEvent(event)
    }

    override fun onCapturedPointerEvent(event: MotionEvent): Boolean {
        return controller.onCapturedPointer(event)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (controller.onKeyEvent(event)) return true
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean {
        if (controller.onKeyEvent(event)) return true
        return super.onKeyUp(keyCode, event)
    }
}
