package com.strata.remote.ui.components

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.view.KeyEvent
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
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
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.Send
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.ContentPaste
import androidx.compose.material.icons.rounded.Delete
import androidx.compose.material.icons.rounded.DragIndicator
import androidx.compose.material.icons.rounded.Keyboard
import androidx.compose.material.icons.rounded.KeyboardArrowDown
import androidx.compose.material.icons.rounded.KeyboardArrowUp
import androidx.compose.material.icons.rounded.Mouse
import androidx.compose.material3.Button
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.input.pointer.PointerId
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.strata.remote.MouseBtn
import com.strata.remote.TouchAndPeripheralController
import com.strata.remote.WindowsVkMap
import com.strata.remote.ui.theme.LocalStrataPalette
import org.json.JSONArray
import org.json.JSONObject
import java.util.UUID
import kotlin.math.hypot
import kotlin.math.roundToInt

enum class VirtualControlType(val wire: String, val label: String) {
    WASD_JOYSTICK("wasd_joystick", "WASD 摇杆"),
    LOOK_PAD("look_pad", "视角轮盘"),
    KEY_BUTTON("key_button", "键盘按键"),
    MOUSE_BUTTON("mouse_button", "鼠标按键"),
    MOBA_WHEEL("moba_wheel", "技能施法轮"),
    COMBO_KEYS("combo_keys", "组合热键"),
    CROSSHAIR("crosshair", "中心准星");

    companion object {
        fun fromWire(value: String): VirtualControlType =
            entries.firstOrNull { it.wire == value } ?: KEY_BUTTON
    }
}

data class VirtualControlItem(
    val id: String = UUID.randomUUID().toString().take(8),
    val type: VirtualControlType,
    val label: String,
    val xNorm: Float,
    val yNorm: Float,
    val sizeDp: Float = 62f,
    val vk: Int = 0x20,
    val scan: Int = 0x39,
    val extended: Boolean = false,
    val mouseButton: Int = MouseBtn.LEFT,
    val comboVks: List<Pair<Int, Int>> = emptyList(),
)

data class VirtualControlProfile(
    val id: String,
    val name: String,
    val opacity: Float = 0.72f,
    val items: List<VirtualControlItem> = emptyList(),
)

object VirtualControlPresets {
    val builtIns: List<VirtualControlProfile> = listOf(
        VirtualControlProfile(
            id = "clean",
            name = "纯净无遮挡",
            opacity = 0.7f,
            items = emptyList(),
        ),
        VirtualControlProfile(
            id = "fps",
            name = "FPS 射击",
            opacity = 0.72f,
            items = listOf(
                VirtualControlItem("wasd", VirtualControlType.WASD_JOYSTICK, "WASD", 0.14f, 0.68f, 124f),
                VirtualControlItem("shift", VirtualControlType.KEY_BUTTON, "跑", 0.08f, 0.38f, 54f, vk = 0xA0, scan = 0x2A),
                VirtualControlItem("look", VirtualControlType.LOOK_PAD, "视角", 0.74f, 0.52f, 150f),
                VirtualControlItem("fire", VirtualControlType.MOUSE_BUTTON, "开火", 0.87f, 0.68f, 74f, mouseButton = MouseBtn.LEFT),
                VirtualControlItem("aim", VirtualControlType.MOUSE_BUTTON, "开镜", 0.88f, 0.36f, 60f, mouseButton = MouseBtn.RIGHT),
                VirtualControlItem("jump", VirtualControlType.KEY_BUTTON, "跳", 0.74f, 0.82f, 58f, vk = 0x20, scan = 0x39),
                VirtualControlItem("reload", VirtualControlType.KEY_BUTTON, "R", 0.63f, 0.82f, 52f, vk = 0x52, scan = 0x13),
                VirtualControlItem("xhair", VirtualControlType.CROSSHAIR, "+", 0.50f, 0.50f, 26f),
            ),
        ),
        VirtualControlProfile(
            id = "moba",
            name = "MOBA 竞技",
            opacity = 0.74f,
            items = listOf(
                VirtualControlItem("wasd", VirtualControlType.WASD_JOYSTICK, "移动", 0.14f, 0.70f, 120f),
                VirtualControlItem("q", VirtualControlType.MOBA_WHEEL, "Q", 0.72f, 0.78f, 64f, vk = 0x51, scan = 0x10),
                VirtualControlItem("w", VirtualControlType.MOBA_WHEEL, "W", 0.79f, 0.59f, 64f, vk = 0x57, scan = 0x11),
                VirtualControlItem("e", VirtualControlType.MOBA_WHEEL, "E", 0.89f, 0.44f, 64f, vk = 0x45, scan = 0x12),
                VirtualControlItem("r", VirtualControlType.MOBA_WHEEL, "R", 0.90f, 0.72f, 70f, vk = 0x52, scan = 0x13),
                VirtualControlItem("a", VirtualControlType.MOUSE_BUTTON, "攻击", 0.86f, 0.86f, 58f, mouseButton = MouseBtn.RIGHT),
                VirtualControlItem("b", VirtualControlType.KEY_BUTTON, "回城 B", 0.60f, 0.84f, 52f, vk = 0x42, scan = 0x30),
                VirtualControlItem("tab", VirtualControlType.KEY_BUTTON, "Tab", 0.12f, 0.28f, 50f, vk = 0x09, scan = 0x0F),
            ),
        ),
        VirtualControlProfile(
            id = "arpg",
            name = "动作 RPG",
            opacity = 0.72f,
            items = listOf(
                VirtualControlItem("wasd", VirtualControlType.WASD_JOYSTICK, "摇杆", 0.15f, 0.70f, 120f),
                VirtualControlItem("dodge", VirtualControlType.KEY_BUTTON, "闪避", 0.87f, 0.74f, 68f, vk = 0x20, scan = 0x39),
                VirtualControlItem("lmb", VirtualControlType.MOUSE_BUTTON, "轻击", 0.75f, 0.76f, 62f, mouseButton = MouseBtn.LEFT),
                VirtualControlItem("rmb", VirtualControlType.MOUSE_BUTTON, "重击", 0.86f, 0.52f, 60f, mouseButton = MouseBtn.RIGHT),
                VirtualControlItem("f", VirtualControlType.KEY_BUTTON, "交互 F", 0.73f, 0.50f, 54f, vk = 0x46, scan = 0x21),
                VirtualControlItem("esc", VirtualControlType.KEY_BUTTON, "Esc", 0.08f, 0.18f, 48f, vk = 0x1B, scan = 0x01),
            ),
        ),
        VirtualControlProfile(
            id = "office",
            name = "高效快捷键",
            opacity = 0.78f,
            items = listOf(
                VirtualControlItem(
                    "copy",
                    VirtualControlType.COMBO_KEYS,
                    "Ctrl+C",
                    0.10f,
                    0.82f,
                    58f,
                    comboVks = listOf(0xA2 to 0x1D, 0x43 to 0x2E),
                ),
                VirtualControlItem(
                    "paste",
                    VirtualControlType.COMBO_KEYS,
                    "Ctrl+V",
                    0.19f,
                    0.82f,
                    58f,
                    comboVks = listOf(0xA2 to 0x1D, 0x56 to 0x2F),
                ),
                VirtualControlItem(
                    "alttab",
                    VirtualControlType.COMBO_KEYS,
                    "Alt+Tab",
                    0.28f,
                    0.82f,
                    60f,
                    comboVks = listOf(0xA4 to 0x38, 0x09 to 0x0F),
                ),
                VirtualControlItem("enter", VirtualControlType.KEY_BUTTON, "Enter", 0.90f, 0.82f, 58f, vk = 0x0D, scan = 0x1C),
            ),
        ),
    )

    fun toJson(profile: VirtualControlProfile): String {
        val obj = JSONObject().apply {
            put("id", profile.id)
            put("name", profile.name)
            put("opacity", profile.opacity.toDouble())
            put(
                "items",
                JSONArray().apply {
                    profile.items.forEach { item ->
                        put(
                            JSONObject().apply {
                                put("id", item.id)
                                put("type", item.type.wire)
                                put("label", item.label)
                                put("x", item.xNorm.toDouble())
                                put("y", item.yNorm.toDouble())
                                put("size", item.sizeDp.toDouble())
                                put("vk", item.vk)
                                put("scan", item.scan)
                                put("ext", item.extended)
                                put("mouse_btn", item.mouseButton)
                                if (item.comboVks.isNotEmpty()) {
                                    put(
                                        "combo",
                                        JSONArray().apply {
                                            item.comboVks.forEach { (v, s) ->
                                                put(JSONObject().put("vk", v).put("scan", s))
                                            }
                                        },
                                    )
                                }
                            },
                        )
                    }
                },
            )
        }
        return obj.toString()
    }

    fun fromJson(raw: String): VirtualControlProfile? {
        val obj = runCatching { JSONObject(raw) }.getOrNull() ?: return null
        val arr = obj.optJSONArray("items") ?: JSONArray()
        val items = mutableListOf<VirtualControlItem>()
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val comboArr = o.optJSONArray("combo")
            val combo = mutableListOf<Pair<Int, Int>>()
            if (comboArr != null) {
                for (j in 0 until comboArr.length()) {
                    val c = comboArr.optJSONObject(j) ?: continue
                    combo.add(c.optInt("vk") to c.optInt("scan"))
                }
            }
            items.add(
                VirtualControlItem(
                    id = o.optString("id", UUID.randomUUID().toString().take(8)),
                    type = VirtualControlType.fromWire(o.optString("type", "key_button")),
                    label = o.optString("label", "Key"),
                    xNorm = o.optDouble("x", 0.5).toFloat().coerceIn(0.05f, 0.95f),
                    yNorm = o.optDouble("y", 0.5).toFloat().coerceIn(0.05f, 0.95f),
                    sizeDp = o.optDouble("size", 60.0).toFloat().coerceIn(24f, 200f),
                    vk = o.optInt("vk", 0x20),
                    scan = o.optInt("scan", 0x39),
                    extended = o.optBoolean("ext", false),
                    mouseButton = o.optInt("mouse_btn", MouseBtn.LEFT),
                    comboVks = combo,
                ),
            )
        }
        return VirtualControlProfile(
            id = obj.optString("id", "custom"),
            name = obj.optString("name", "自定义预设"),
            opacity = obj.optDouble("opacity", 0.72).toFloat().coerceIn(0.2f, 1f),
            items = items,
        )
    }
}

class VirtualControlStore(context: Context) {
    private val prefs = context.applicationContext.getSharedPreferences("strata_vctrl_v5", Context.MODE_PRIVATE)

    fun loadActiveProfile(): VirtualControlProfile {
        val raw = prefs.getString("active_profile_json", null)
        return raw?.let { VirtualControlPresets.fromJson(it) } ?: VirtualControlPresets.builtIns[1]
    }

    fun saveActiveProfile(profile: VirtualControlProfile) {
        prefs.edit().putString("active_profile_json", VirtualControlPresets.toJson(profile)).apply()
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun VirtualControlsOverlay(
    profile: VirtualControlProfile,
    editMode: Boolean,
    controller: TouchAndPeripheralController,
    onProfileChange: (VirtualControlProfile) -> Unit,
    onExitEdit: () -> Unit,
    canControl: Boolean = true,
) {
    val context = LocalContext.current
    val p = LocalStrataPalette.current
    val density = LocalDensity.current
    var selectedItemId by remember(editMode) { mutableStateOf<String?>(null) }
    var importFeedback by remember { mutableStateOf<String?>(null) }

    // Active pointer states for simultaneous multi-touch play mode
    val pressedButtonIds = remember { mutableStateMapOf<String, Boolean>() }
    val activePressedItems = remember { mutableMapOf<String, VirtualControlItem>() }
    val stickOffsets = remember { mutableStateMapOf<String, Offset>() }
    val activeWasdState = remember { mutableStateOf(BooleanArray(4)) } // W, A, S, D

    fun syncWasd(w: Boolean, a: Boolean, s: Boolean, d: Boolean) {
        val prev = activeWasdState.value
        if (prev[0] != w) {
            prev[0] = w
            controller.sendVirtualKeyState(0x57, 0x11, w)
        }
        if (prev[1] != a) {
            prev[1] = a
            controller.sendVirtualKeyState(0x41, 0x1E, a)
        }
        if (prev[2] != s) {
            prev[2] = s
            controller.sendVirtualKeyState(0x53, 0x1F, s)
        }
        if (prev[3] != d) {
            prev[3] = d
            controller.sendVirtualKeyState(0x44, 0x20, d)
        }
    }

    fun triggerItemPress(item: VirtualControlItem, down: Boolean) {
        if (down) {
            pressedButtonIds[item.id] = true
            activePressedItems[item.id] = item
        } else {
            pressedButtonIds.remove(item.id)
            activePressedItems.remove(item.id)
        }
        when (item.type) {
            VirtualControlType.KEY_BUTTON, VirtualControlType.MOBA_WHEEL ->
                controller.sendVirtualKeyState(item.vk, item.scan, down, item.extended)
            VirtualControlType.MOUSE_BUTTON ->
                controller.sendMouseButton(item.mouseButton, down)
            VirtualControlType.COMBO_KEYS -> {
                if (down) {
                    item.comboVks.forEach { (v, s) -> controller.sendVirtualKeyState(v, s, true) }
                    item.comboVks.reversed().forEach { (v, s) -> controller.sendVirtualKeyState(v, s, false) }
                }
            }
            else -> Unit
        }
    }

    fun forceReleaseAllVirtualInputs() {
        syncWasd(false, false, false, false)
        stickOffsets.clear()
        val itemsToRelease = activePressedItems.values.toList()
        activePressedItems.clear()
        pressedButtonIds.clear()
        itemsToRelease.forEach { item ->
            when (item.type) {
                VirtualControlType.KEY_BUTTON, VirtualControlType.MOBA_WHEEL ->
                    controller.sendVirtualKeyState(item.vk, item.scan, false, item.extended)
                VirtualControlType.MOUSE_BUTTON ->
                    controller.sendMouseButton(item.mouseButton, false)
                else -> Unit
            }
        }
    }

    LaunchedEffect(canControl, editMode, profile.items) {
        if (!canControl || editMode) {
            forceReleaseAllVirtualInputs()
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            forceReleaseAllVirtualInputs()
        }
    }

    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .then(
                if (!editMode && canControl && profile.items.isNotEmpty()) {
                    Modifier.pointerInput(profile.items, canControl) {
                        val pointerTargets = mutableMapOf<PointerId, VirtualControlItem>()
                        val lastPositions = mutableMapOf<PointerId, Offset>()
                        awaitPointerEventScope {
                            while (true) {
                                val event = awaitPointerEvent()
                                val w = size.width.toFloat().coerceAtLeast(1f)
                                val h = size.height.toFloat().coerceAtLeast(1f)
                                for (change in event.changes) {
                                    val pid = change.id
                                    if (change.pressed && !pointerTargets.containsKey(pid)) {
                                        val hit = profile.items
                                            .filter { it.type != VirtualControlType.CROSSHAIR }
                                            .firstOrNull { item ->
                                                val cx = item.xNorm * w
                                                val cy = item.yNorm * h
                                                val rPx = with(density) { (item.sizeDp * 0.55f).dp.toPx() }
                                                hypot(change.position.x - cx, change.position.y - cy) <= rPx
                                            }
                                        if (hit != null) {
                                            pointerTargets[pid] = hit
                                            lastPositions[pid] = change.position
                                            change.consume()
                                            when (hit.type) {
                                                VirtualControlType.WASD_JOYSTICK -> Unit
                                                VirtualControlType.LOOK_PAD -> Unit
                                                else -> triggerItemPress(hit, true)
                                            }
                                        }
                                    } else if (change.pressed && pointerTargets.containsKey(pid)) {
                                        val hit = pointerTargets[pid]!!
                                        change.consume()
                                        val cx = hit.xNorm * w
                                        val cy = hit.yNorm * h
                                        when (hit.type) {
                                            VirtualControlType.WASD_JOYSTICK -> {
                                                val maxR = with(density) { (hit.sizeDp * 0.42f).dp.toPx() }
                                                val dx = change.position.x - cx
                                                val dy = change.position.y - cy
                                                val dist = hypot(dx, dy).coerceAtLeast(1f)
                                                val clamped = if (dist > maxR) Offset(dx / dist * maxR, dy / dist * maxR) else Offset(dx, dy)
                                                stickOffsets[hit.id] = clamped
                                                val nx = clamped.x / maxR
                                                val ny = clamped.y / maxR
                                                syncWasd(
                                                    w = ny < -0.25f,
                                                    a = nx < -0.25f,
                                                    s = ny > 0.25f,
                                                    d = nx > 0.25f,
                                                )
                                            }
                                            VirtualControlType.LOOK_PAD -> {
                                                val prev = lastPositions[pid] ?: change.position
                                                lastPositions[pid] = change.position
                                                val dx = ((change.position.x - prev.x) * 1.4f).roundToInt()
                                                val dy = ((change.position.y - prev.y) * 1.4f).roundToInt()
                                                if (dx != 0 || dy != 0) controller.sendMouseRel(dx, dy)
                                            }
                                            else -> Unit
                                        }
                                    } else if (!change.pressed && pointerTargets.containsKey(pid)) {
                                        val hit = pointerTargets.remove(pid)!!
                                        lastPositions.remove(pid)
                                        change.consume()
                                        when (hit.type) {
                                            VirtualControlType.WASD_JOYSTICK -> {
                                                stickOffsets.remove(hit.id)
                                                syncWasd(false, false, false, false)
                                            }
                                            VirtualControlType.LOOK_PAD -> Unit
                                            else -> triggerItemPress(hit, false)
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    Modifier
                },
            ),
    ) {
        val boxW = constraints.maxWidth.toFloat().coerceAtLeast(1f)
        val boxH = constraints.maxHeight.toFloat().coerceAtLeast(1f)
        val latestProfile by rememberUpdatedState(profile)
        val latestBoxW by rememberUpdatedState(boxW)
        val latestBoxH by rememberUpdatedState(boxH)

        profile.items.forEach { item ->
            val sizePx = with(density) { item.sizeDp.dp.toPx() }
            val posX = (item.xNorm * boxW - sizePx * 0.5f).roundToInt()
            val posY = (item.yNorm * boxH - sizePx * 0.5f).roundToInt()
            val isSelected = editMode && selectedItemId == item.id
            val isPressed = pressedButtonIds[item.id] == true
            val latestItem by rememberUpdatedState(item)

            Box(
                modifier = Modifier
                    .offset { IntOffset(posX, posY) }
                    .size(item.sizeDp.dp)
                    .alpha(if (editMode) 0.95f else profile.opacity)
                    .then(
                        if (editMode) {
                            Modifier
                                .pointerInput(item.id) {
                                    detectDragGestures { change, dragAmount ->
                                        change.consume()
                                        selectedItemId = latestItem.id
                                        val bw = latestBoxW
                                        val bh = latestBoxH
                                        val nx = ((latestItem.xNorm * bw + dragAmount.x) / bw).coerceIn(0.05f, 0.95f)
                                        val ny = ((latestItem.yNorm * bh + dragAmount.y) / bh).coerceIn(0.06f, 0.94f)
                                        onProfileChange(
                                            latestProfile.copy(
                                                items = latestProfile.items.map {
                                                    if (it.id == latestItem.id) it.copy(xNorm = nx, yNorm = ny) else it
                                                },
                                            ),
                                        )
                                    }
                                }
                                .clickable { selectedItemId = item.id }
                        } else {
                            Modifier
                        },
                    ),
                contentAlignment = Alignment.Center,
            ) {
                when (item.type) {
                    VirtualControlType.CROSSHAIR -> {
                        Canvas(modifier = Modifier.fillMaxSize()) {
                            val c = center
                            val r = size.minDimension * 0.42f
                            drawLine(Color(0xCC38BDF8), Offset(c.x - r, c.y), Offset(c.x + r, c.y), strokeWidth = 3f)
                            drawLine(Color(0xCC38BDF8), Offset(c.x, c.y - r), Offset(c.x, c.y + r), strokeWidth = 3f)
                            drawCircle(Color(0xFF10B981), radius = 3.5f, center = c)
                        }
                    }
                    VirtualControlType.WASD_JOYSTICK -> {
                        val knob = stickOffsets[item.id] ?: Offset.Zero
                        Box(
                            modifier = Modifier
                                .fillMaxSize()
                                .clip(CircleShape)
                                .background(Color(0x55121622))
                                .border(
                                    if (isSelected) 2.5.dp else 1.5.dp,
                                    if (isSelected) p.cyan else Color(0x66FFFFFF),
                                    CircleShape,
                                ),
                            contentAlignment = Alignment.Center,
                        ) {
                            Box(
                                modifier = Modifier
                                    .offset { IntOffset(knob.x.roundToInt(), knob.y.roundToInt()) }
                                    .size((item.sizeDp * 0.40f).dp)
                                    .clip(CircleShape)
                                    .background(p.brand.copy(alpha = 0.85f))
                                    .border(1.5.dp, Color.White.copy(alpha = 0.85f), CircleShape),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(item.label, color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
                            }
                        }
                    }
                    VirtualControlType.LOOK_PAD -> {
                        Box(
                            modifier = Modifier
                                .fillMaxSize()
                                .clip(CircleShape)
                                .background(Color(0x28121622))
                                .border(
                                    if (isSelected) 2.dp else 1.dp,
                                    if (isSelected) p.cyan else Color(0x40FFFFFF),
                                    CircleShape,
                                ),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(item.label, color = Color.White.copy(alpha = 0.7f), fontSize = 12.sp)
                        }
                    }
                    else -> {
                        val bgColor = when {
                            isPressed -> p.brand.copy(alpha = 0.90f)
                            item.type == VirtualControlType.MOBA_WHEEL -> Color(0x701E2638)
                            else -> Color(0x66121622)
                        }
                        Box(
                            modifier = Modifier
                                .fillMaxSize()
                                .clip(CircleShape)
                                .background(bgColor)
                                .border(
                                    if (isSelected) 2.5.dp else 1.5.dp,
                                    when {
                                        isSelected -> p.cyan
                                        isPressed -> Color.White
                                        else -> Color(0x77FFFFFF)
                                    },
                                    CircleShape,
                                ),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = item.label,
                                color = Color.White,
                                fontSize = if (item.label.length > 3) 11.sp else 14.sp,
                                fontWeight = FontWeight.Bold,
                            )
                        }
                    }
                }
            }
        }

        if (editMode) {
            Surface(
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .padding(top = 12.dp, start = 12.dp, end = 12.dp)
                    .fillMaxWidth(0.95f),
                shape = RoundedCornerShape(20.dp),
                color = Color(0xEC121622),
                border = BorderStroke(1.dp, Color(0x2EFFFFFF)),
                shadowElevation = 12.dp,
            ) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text("虚拟按键布局编辑器 · 拖动定位", color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 14.sp)
                        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            IconButton(
                                onClick = {
                                    val cm = context.getSystemService(ClipboardManager::class.java)
                                    cm?.setPrimaryClip(ClipData.newPlainText("StrataProfile", VirtualControlPresets.toJson(profile)))
                                    importFeedback = "已复制预设 JSON 到剪贴板"
                                },
                                modifier = Modifier.size(34.dp),
                            ) {
                                Icon(Icons.Rounded.ContentCopy, contentDescription = "导出", tint = p.cyan, modifier = Modifier.size(18.dp))
                            }
                            IconButton(
                                onClick = {
                                    val cm = context.getSystemService(ClipboardManager::class.java)
                                    val clipTxt = cm?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text?.toString()
                                    val imported = clipTxt?.let { VirtualControlPresets.fromJson(it) }
                                    if (imported != null) {
                                        onProfileChange(imported)
                                        importFeedback = "已导入预设：${imported.name}"
                                    } else {
                                        importFeedback = "剪贴板无有效虚拟按键 JSON"
                                    }
                                },
                                modifier = Modifier.size(34.dp),
                            ) {
                                Icon(Icons.Rounded.ContentPaste, contentDescription = "导入", tint = p.cyan, modifier = Modifier.size(18.dp))
                            }
                            Button(
                                onClick = onExitEdit,
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp),
                                shape = RoundedCornerShape(10.dp),
                            ) {
                                Icon(Icons.Rounded.Check, contentDescription = null, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(4.dp))
                                Text("完成", fontSize = 12.sp)
                            }
                        }
                    }

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        VirtualControlPresets.builtIns.forEach { preset ->
                            FilterChip(
                                selected = profile.id == preset.id,
                                onClick = {
                                    selectedItemId = null
                                    onProfileChange(preset)
                                },
                                label = { Text(preset.name, fontSize = 11.sp) },
                            )
                        }
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text("透明度 ${(profile.opacity * 100).roundToInt()}%", color = Color.White.copy(alpha = 0.8f), fontSize = 11.sp)
                        Slider(
                            value = profile.opacity,
                            onValueChange = { onProfileChange(profile.copy(opacity = it)) },
                            valueRange = 0.25f..1.0f,
                            modifier = Modifier.weight(1f),
                        )
                    }

                    val selected = profile.items.firstOrNull { it.id == selectedItemId }
                    if (selected != null) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text("尺寸 ${selected.sizeDp.roundToInt()}dp", color = p.cyan, fontSize = 11.sp)
                            Slider(
                                value = selected.sizeDp,
                                onValueChange = { newSize ->
                                    onProfileChange(
                                        profile.copy(
                                            items = profile.items.map {
                                                if (it.id == selected.id) it.copy(sizeDp = newSize) else it
                                            },
                                        ),
                                    )
                                },
                                valueRange = 28f..180f,
                                modifier = Modifier.weight(1f),
                            )
                            IconButton(
                                onClick = {
                                    selectedItemId = null
                                    onProfileChange(
                                        profile.copy(items = profile.items.filterNot { it.id == selected.id }),
                                    )
                                },
                                modifier = Modifier.size(32.dp),
                            ) {
                                Icon(Icons.Rounded.Delete, contentDescription = "删除控件", tint = p.danger, modifier = Modifier.size(18.dp))
                            }
                        }
                    }

                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        val quickAdd = listOf(
                            VirtualControlItem(type = VirtualControlType.WASD_JOYSTICK, label = "WASD", xNorm = 0.20f, yNorm = 0.62f, sizeDp = 116f),
                            VirtualControlItem(type = VirtualControlType.KEY_BUTTON, label = "Space", xNorm = 0.72f, yNorm = 0.72f, sizeDp = 58f, vk = 0x20, scan = 0x39),
                            VirtualControlItem(type = VirtualControlType.KEY_BUTTON, label = "E", xNorm = 0.65f, yNorm = 0.56f, sizeDp = 54f, vk = 0x45, scan = 0x12),
                            VirtualControlItem(type = VirtualControlType.KEY_BUTTON, label = "F", xNorm = 0.76f, yNorm = 0.56f, sizeDp = 54f, vk = 0x46, scan = 0x21),
                            VirtualControlItem(type = VirtualControlType.MOUSE_BUTTON, label = "左键", xNorm = 0.86f, yNorm = 0.62f, sizeDp = 64f, mouseButton = MouseBtn.LEFT),
                            VirtualControlItem(type = VirtualControlType.MOUSE_BUTTON, label = "右键", xNorm = 0.86f, yNorm = 0.44f, sizeDp = 58f, mouseButton = MouseBtn.RIGHT),
                            VirtualControlItem(type = VirtualControlType.LOOK_PAD, label = "视角区", xNorm = 0.72f, yNorm = 0.48f, sizeDp = 136f),
                        )
                        quickAdd.forEach { tmpl ->
                            OutlinedButton(
                                onClick = {
                                    val fresh = tmpl.copy(id = UUID.randomUUID().toString().take(8))
                                    selectedItemId = fresh.id
                                    onProfileChange(profile.copy(id = "custom", name = "自定义", items = profile.items + fresh))
                                },
                                contentPadding = PaddingValues(horizontal = 8.dp, vertical = 2.dp),
                                shape = RoundedCornerShape(8.dp),
                            ) {
                                Icon(Icons.Rounded.Add, contentDescription = null, modifier = Modifier.size(14.dp))
                                Spacer(Modifier.width(2.dp))
                                Text(tmpl.label, color = Color.White, fontSize = 11.sp)
                            }
                        }
                    }

                    importFeedback?.let {
                        Text(it, color = p.online, fontSize = 11.sp)
                    }
                }
            }
        }
    }
}

@Composable
fun FloatingMouseButtonsOverlay(
    controller: TouchAndPeripheralController,
    modifier: Modifier = Modifier,
) {
    var offsetX by remember { mutableFloatStateOf(0f) }
    var offsetY by remember { mutableFloatStateOf(0f) }
    var leftDown by remember { mutableStateOf(false) }
    var rightDown by remember { mutableStateOf(false) }

    DisposableEffect(Unit) {
        onDispose {
            if (leftDown) controller.sendMouseButton(MouseBtn.LEFT, false)
            if (rightDown) controller.sendMouseButton(MouseBtn.RIGHT, false)
        }
    }

    Surface(
        modifier = modifier
            .offset { IntOffset(offsetX.roundToInt(), offsetY.roundToInt()) }
            .pointerInput(Unit) {
                detectDragGestures { change, dragAmount ->
                    change.consume()
                    offsetX += dragAmount.x
                    offsetY += dragAmount.y
                }
            },
        shape = CircleShape,
        color = Color(0xCC121622),
        border = BorderStroke(1.dp, Color(0x30FFFFFF)),
        shadowElevation = 10.dp,
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(7.dp),
        ) {
            Icon(Icons.Rounded.DragIndicator, contentDescription = null, tint = Color(0x88FFFFFF), modifier = Modifier.size(16.dp))
            MouseHoldCircle("L", leftDown) { down ->
                if (leftDown != down) {
                    leftDown = down
                    controller.sendMouseButton(MouseBtn.LEFT, down)
                }
            }
            MouseTapPill("中", onClick = { controller.sendMouseClick(MouseBtn.MIDDLE) })
            MouseHoldCircle("R", rightDown) { down ->
                if (rightDown != down) {
                    rightDown = down
                    controller.sendMouseButton(MouseBtn.RIGHT, down)
                }
            }
            IconButton(
                onClick = { controller.sendMouseWheel(0, 120) },
                modifier = Modifier.size(30.dp),
            ) {
                Icon(Icons.Rounded.KeyboardArrowUp, contentDescription = "上滚", tint = Color.White, modifier = Modifier.size(18.dp))
            }
            IconButton(
                onClick = { controller.sendMouseWheel(0, -120) },
                modifier = Modifier.size(30.dp),
            ) {
                Icon(Icons.Rounded.KeyboardArrowDown, contentDescription = "下滚", tint = Color.White, modifier = Modifier.size(18.dp))
            }
        }
    }
}

@Composable
fun VirtualMouseSilhouetteWidget(
    controller: TouchAndPeripheralController,
    modifier: Modifier = Modifier,
) {
    var offsetX by remember { mutableFloatStateOf(0f) }
    var offsetY by remember { mutableFloatStateOf(0f) }
    var leftDown by remember { mutableStateOf(false) }
    var rightDown by remember { mutableStateOf(false) }

    DisposableEffect(Unit) {
        onDispose {
            if (leftDown) controller.sendMouseButton(MouseBtn.LEFT, false)
            if (rightDown) controller.sendMouseButton(MouseBtn.RIGHT, false)
        }
    }

    Surface(
        modifier = modifier
            .offset { IntOffset(offsetX.roundToInt(), offsetY.roundToInt()) }
            .pointerInput(Unit) {
                detectDragGestures { change, dragAmount ->
                    change.consume()
                    offsetX += dragAmount.x
                    offsetY += dragAmount.y
                }
            },
        shape = RoundedCornerShape(topStart = 32.dp, topEnd = 32.dp, bottomStart = 22.dp, bottomEnd = 22.dp),
        color = Color(0xCC121622),
        border = BorderStroke(1.dp, Color(0x38FFFFFF)),
        shadowElevation = 10.dp,
    ) {
        Column(
            modifier = Modifier
                .width(108.dp)
                .padding(8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Icon(Icons.Rounded.Mouse, contentDescription = null, tint = Color.White.copy(alpha = 0.65f), modifier = Modifier.size(12.dp))
                Text("虚拟鼠标", color = Color.White.copy(alpha = 0.7f), fontSize = 9.5.sp, fontWeight = FontWeight.Medium)
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                MouseHoldPill("左", leftDown, modifier = Modifier.weight(1f)) { down ->
                    if (leftDown != down) {
                        leftDown = down
                        controller.sendMouseButton(MouseBtn.LEFT, down)
                    }
                }
                MouseHoldPill("右", rightDown, modifier = Modifier.weight(1f)) { down ->
                    if (rightDown != down) {
                        rightDown = down
                        controller.sendMouseButton(MouseBtn.RIGHT, down)
                    }
                }
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceEvenly,
            ) {
                Text(
                    "▲",
                    color = Color.White,
                    fontSize = 11.sp,
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .clickable { controller.sendMouseWheel(0, 120) }
                        .padding(horizontal = 10.dp, vertical = 3.dp),
                )
                Text(
                    "▼",
                    color = Color.White,
                    fontSize = 11.sp,
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .clickable { controller.sendMouseWheel(0, -120) }
                        .padding(horizontal = 10.dp, vertical = 3.dp),
                )
            }
        }
    }
}

@Composable
private fun MouseHoldCircle(
    label: String,
    active: Boolean,
    onState: (Boolean) -> Unit,
) {
    val p = LocalStrataPalette.current
    Box(
        modifier = Modifier
            .size(36.dp)
            .clip(CircleShape)
            .background(if (active) p.brand else Color(0x2EFFFFFF))
            .border(1.dp, if (active) Color.White else Color(0x38FFFFFF), CircleShape)
            .pointerInput(Unit) {
                awaitPointerEventScope {
                    while (true) {
                        val ev = awaitPointerEvent()
                        val pressed = ev.changes.any { it.pressed }
                        onState(pressed)
                        ev.changes.forEach { it.consume() }
                    }
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = Color.White, fontWeight = FontWeight.Bold, fontSize = 12.sp)
    }
}

@Composable
private fun MouseHoldPill(
    label: String,
    active: Boolean,
    modifier: Modifier = Modifier,
    onState: (Boolean) -> Unit,
) {
    val p = LocalStrataPalette.current
    Box(
        modifier = modifier
            .height(32.dp)
            .clip(RoundedCornerShape(11.dp))
            .background(if (active) p.brand else Color(0x2EFFFFFF))
            .pointerInput(Unit) {
                awaitPointerEventScope {
                    while (true) {
                        val ev = awaitPointerEvent()
                        val pressed = ev.changes.any { it.pressed }
                        onState(pressed)
                        ev.changes.forEach { it.consume() }
                    }
                }
            }
            .padding(horizontal = 10.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 12.sp)
    }
}

@Composable
private fun MouseTapPill(label: String, onClick: () -> Unit) {
    Box(
        modifier = Modifier
            .height(32.dp)
            .clip(RoundedCornerShape(11.dp))
            .background(Color(0x28FFFFFF))
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = Color.White, fontSize = 11.sp)
    }
}

@Composable
fun KeyboardShortcutBar(
    controller: TouchAndPeripheralController,
    onClose: () -> Unit,
    modifier: Modifier = Modifier,
    onSwitchToNativeIme: (() -> Unit)? = null,
    onSendClipboard: (() -> Unit)? = null,
    onSendCtrlAltDel: (() -> Unit)? = null,
) {
    val p = LocalStrataPalette.current
    var ctrlLatched by remember { mutableStateOf(false) }
    var altLatched by remember { mutableStateOf(false) }
    var shiftLatched by remember { mutableStateOf(false) }
    var winLatched by remember { mutableStateOf(false) }
    var showFullQwerty by remember { mutableStateOf(true) }
    var imeDraft by remember { mutableStateOf("") }

    fun releaseLatched() {
        if (winLatched) controller.sendVirtualKeyState(0x5B, 0x5B, false, extended = true)
        if (shiftLatched) controller.sendVirtualKeyState(0xA0, 0x2A, false)
        if (altLatched) controller.sendVirtualKeyState(0xA4, 0x38, false)
        if (ctrlLatched) controller.sendVirtualKeyState(0xA2, 0x1D, false)
        ctrlLatched = false
        altLatched = false
        shiftLatched = false
        winLatched = false
    }

    DisposableEffect(Unit) {
        onDispose { releaseLatched() }
    }

    fun sendWithLatchedMods(vk: Int, scan: Int, extended: Boolean = false) {
        if (ctrlLatched) controller.sendVirtualKeyState(0xA2, 0x1D, true)
        if (altLatched) controller.sendVirtualKeyState(0xA4, 0x38, true)
        if (shiftLatched) controller.sendVirtualKeyState(0xA0, 0x2A, true)
        if (winLatched) controller.sendVirtualKeyState(0x5B, 0x5B, true, extended = true)
        controller.sendVirtualKeyTap(vk, scan, extended)
        releaseLatched()
    }

    Surface(
        modifier = modifier
            .fillMaxWidth()
            .padding(horizontal = 8.dp, vertical = 6.dp),
        shape = RoundedCornerShape(20.dp),
        color = Color(0xEA121622),
        border = BorderStroke(1.dp, Color(0x2EFFFFFF)),
        shadowElevation = 14.dp,
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            // Top bar: Quick switch to Native IME + quick text box + clipboard + Ctrl+Alt+Del + close
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (onSwitchToNativeIme != null) {
                    Surface(
                        shape = RoundedCornerShape(10.dp),
                        color = p.brand.copy(alpha = 0.25f),
                        border = BorderStroke(1.dp, p.brand.copy(alpha = 0.55f)),
                        modifier = Modifier
                            .clip(RoundedCornerShape(10.dp))
                            .clickable(onClick = onSwitchToNativeIme),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Icon(Icons.Rounded.Keyboard, contentDescription = null, tint = p.cyan, modifier = Modifier.size(14.dp))
                            Text("系统输入法", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                }
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .height(34.dp)
                        .clip(RoundedCornerShape(10.dp))
                        .background(Color(0x1EFFFFFF))
                        .padding(horizontal = 10.dp),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    if (imeDraft.isEmpty()) {
                        Text("粘贴或输入中文直发到电脑…", color = Color(0x80FFFFFF), fontSize = 11.5.sp)
                    }
                    BasicTextField(
                        value = imeDraft,
                        onValueChange = { imeDraft = it },
                        singleLine = true,
                        textStyle = TextStyle(color = Color.White, fontSize = 13.sp),
                        cursorBrush = SolidColor(p.cyan),
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                        keyboardActions = KeyboardActions(
                            onSend = {
                                if (imeDraft.isNotEmpty()) {
                                    controller.sendUnicodeText(imeDraft)
                                    imeDraft = ""
                                }
                            },
                        ),
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
                IconButton(
                    onClick = {
                        if (imeDraft.isNotEmpty()) {
                            controller.sendUnicodeText(imeDraft)
                            imeDraft = ""
                        }
                    },
                    modifier = Modifier.size(32.dp),
                ) {
                    Icon(Icons.AutoMirrored.Rounded.Send, contentDescription = "发送文本", tint = p.cyan, modifier = Modifier.size(18.dp))
                }
                TextButton(
                    onClick = { showFullQwerty = !showFullQwerty },
                    contentPadding = PaddingValues(horizontal = 7.dp, vertical = 2.dp),
                ) {
                    Text(if (showFullQwerty) "仅快捷" else "65%键盘", color = p.cyan, fontSize = 11.sp)
                }
                IconButton(onClick = onClose, modifier = Modifier.size(30.dp)) {
                    Icon(Icons.Rounded.Close, contentDescription = "收起键盘", tint = Color.White, modifier = Modifier.size(18.dp))
                }
            }

            // Quick function + latched modifier row
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                KeyCap("Esc") { sendWithLatchedMods(0x1B, 0x01) }
                KeyCap("Tab") { sendWithLatchedMods(0x09, 0x0F) }
                ModCap("Ctrl", ctrlLatched) { ctrlLatched = !ctrlLatched }
                ModCap("Alt", altLatched) { altLatched = !altLatched }
                ModCap("Shift", shiftLatched) { shiftLatched = !shiftLatched }
                ModCap("Win", winLatched) { winLatched = !winLatched }
                KeyCap("Del") { sendWithLatchedMods(0x2E, 0x53, true) }
                KeyCap("←") { sendWithLatchedMods(0x25, 0x4B, true) }
                KeyCap("↑") { sendWithLatchedMods(0x26, 0x48, true) }
                KeyCap("↓") { sendWithLatchedMods(0x28, 0x50, true) }
                KeyCap("→") { sendWithLatchedMods(0x27, 0x4D, true) }
                if (onSendClipboard != null) {
                    KeyCap("同步剪贴板") { onSendClipboard() }
                }
                if (onSendCtrlAltDel != null) {
                    KeyCap("Ctrl+Alt+Del") { onSendCtrlAltDel() }
                }
                (1..12).forEach { f ->
                    val vk = 0x6F + f
                    val scan = if (f <= 10) 0x3A + f else if (f == 11) 0x57 else 0x58
                    KeyCap("F$f") { sendWithLatchedMods(vk, scan) }
                }
            }

            if (showFullQwerty) {
                val rows = remember {
                    listOf(
                        listOf("1" to KeyEvent.KEYCODE_1, "2" to KeyEvent.KEYCODE_2, "3" to KeyEvent.KEYCODE_3, "4" to KeyEvent.KEYCODE_4, "5" to KeyEvent.KEYCODE_5, "6" to KeyEvent.KEYCODE_6, "7" to KeyEvent.KEYCODE_7, "8" to KeyEvent.KEYCODE_8, "9" to KeyEvent.KEYCODE_9, "0" to KeyEvent.KEYCODE_0, "-" to KeyEvent.KEYCODE_MINUS, "=" to KeyEvent.KEYCODE_EQUALS, "⌫" to KeyEvent.KEYCODE_DEL),
                        listOf("Q" to KeyEvent.KEYCODE_Q, "W" to KeyEvent.KEYCODE_W, "E" to KeyEvent.KEYCODE_E, "R" to KeyEvent.KEYCODE_R, "T" to KeyEvent.KEYCODE_T, "Y" to KeyEvent.KEYCODE_Y, "U" to KeyEvent.KEYCODE_U, "I" to KeyEvent.KEYCODE_I, "O" to KeyEvent.KEYCODE_O, "P" to KeyEvent.KEYCODE_P, "[" to KeyEvent.KEYCODE_LEFT_BRACKET, "]" to KeyEvent.KEYCODE_RIGHT_BRACKET),
                        listOf("A" to KeyEvent.KEYCODE_A, "S" to KeyEvent.KEYCODE_S, "D" to KeyEvent.KEYCODE_D, "F" to KeyEvent.KEYCODE_F, "G" to KeyEvent.KEYCODE_G, "H" to KeyEvent.KEYCODE_H, "J" to KeyEvent.KEYCODE_J, "K" to KeyEvent.KEYCODE_K, "L" to KeyEvent.KEYCODE_L, ";" to KeyEvent.KEYCODE_SEMICOLON, "⏎" to KeyEvent.KEYCODE_ENTER),
                        listOf("Z" to KeyEvent.KEYCODE_Z, "X" to KeyEvent.KEYCODE_X, "C" to KeyEvent.KEYCODE_C, "V" to KeyEvent.KEYCODE_V, "B" to KeyEvent.KEYCODE_B, "N" to KeyEvent.KEYCODE_N, "M" to KeyEvent.KEYCODE_M, "," to KeyEvent.KEYCODE_COMMA, "." to KeyEvent.KEYCODE_PERIOD, "/" to KeyEvent.KEYCODE_SLASH, "Space" to KeyEvent.KEYCODE_SPACE),
                    )
                }
                rows.forEach { row ->
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(3.5.dp),
                    ) {
                        row.forEach { (label, keyCode) ->
                            val weight = if (label == "Space") 1.85f else if (label == "⏎" || label == "⌫") 1.35f else 1f
                            Box(
                                modifier = Modifier
                                    .weight(weight)
                                    .height(33.dp)
                                    .clip(RoundedCornerShape(8.dp))
                                    .background(Color(0x28FFFFFF))
                                    .clickable {
                                        val m = WindowsVkMap.lookup(keyCode)
                                        if (m != null) sendWithLatchedMods(m.vk, m.scan, m.extended)
                                    },
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(label, color = Color.White, fontSize = 11.5.sp, fontWeight = FontWeight.Medium)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun KeyCap(label: String, onClick: () -> Unit) {
    Box(
        modifier = Modifier
            .height(30.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(Color(0x26FFFFFF))
            .clickable(onClick = onClick)
            .padding(horizontal = 9.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium)
    }
}

@Composable
private fun ModCap(label: String, active: Boolean, onClick: () -> Unit) {
    val p = LocalStrataPalette.current
    Box(
        modifier = Modifier
            .height(30.dp)
            .clip(RoundedCornerShape(8.dp))
            .background(if (active) p.brand else Color(0x26FFFFFF))
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
    }
}
