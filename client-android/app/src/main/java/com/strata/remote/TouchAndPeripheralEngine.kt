package com.strata.remote

import android.graphics.Rect
import android.os.Build
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.pow
import kotlin.math.roundToInt

data class StylusPacketFields(
    val phase: Int,
    val pressure: Int,
    val buttons: Int,
)

object StylusInputMath {
    const val PEN_FLAG_BARREL = 0x01
    const val PEN_FLAG_ERASER = 0x02

    fun computeFields(
        actionMasked: Int,
        toolType: Int,
        buttonState: Int,
        rawPressure: Float,
    ): StylusPacketFields {
        val phase = when (actionMasked) {
            MotionEvent.ACTION_DOWN -> TouchPhase.DOWN
            MotionEvent.ACTION_UP -> TouchPhase.UP
            MotionEvent.ACTION_CANCEL -> TouchPhase.CANCEL
            MotionEvent.ACTION_HOVER_ENTER,
            MotionEvent.ACTION_HOVER_MOVE,
            MotionEvent.ACTION_HOVER_EXIT -> TouchPhase.HOVER
            else -> TouchPhase.MOVE
        }
        val pressure = if (phase == TouchPhase.DOWN || phase == TouchPhase.MOVE) {
            (rawPressure.coerceIn(0f, 1f) * 1024f).roundToInt().coerceIn(0, 1024)
        } else {
            0
        }
        var buttons = 0
        if ((buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY) != 0) {
            buttons = buttons or PEN_FLAG_BARREL
        }
        if (toolType == MotionEvent.TOOL_TYPE_ERASER ||
            (buttonState and MotionEvent.BUTTON_STYLUS_SECONDARY) != 0
        ) {
            if (toolType == MotionEvent.TOOL_TYPE_ERASER) {
                buttons = buttons or PEN_FLAG_ERASER
            } else {
                buttons = buttons or PEN_FLAG_BARREL
            }
        }
        return StylusPacketFields(phase = phase, pressure = pressure, buttons = buttons)
    }
}

object TouchCoordinateMath {
    fun screenToNormalized(
        screenX: Float,
        screenY: Float,
        viewWidth: Float,
        viewHeight: Float,
        videoWidth: Int,
        videoHeight: Int,
        aspectMode: AspectScaleMode,
        zoom: Float,
        panX: Float,
        panY: Float,
    ): Pair<Int, Int> {
        if (viewWidth <= 0f || viewHeight <= 0f) return 32768 to 32768
        val rendered = RenderedVideoViewport.computeRenderedRect(
            viewW = viewWidth,
            viewH = viewHeight,
            videoW = videoWidth,
            videoH = videoHeight,
            mode = aspectMode,
            zoom = zoom,
            panX = panX,
            panY = panY,
        )
        val rw = (rendered[2] - rendered[0]).coerceAtLeast(1f)
        val rh = (rendered[3] - rendered[1]).coerceAtLeast(1f)
        val nx = (((screenX - rendered[0]) / rw).coerceIn(0f, 1f) * 65535f).roundToInt()
        val ny = (((screenY - rendered[1]) / rh).coerceIn(0f, 1f) * 65535f).roundToInt()
        return nx.coerceIn(0, 65535) to ny.coerceIn(0, 65535)
    }

    fun applyTrackpadAccelFloat(dx: Float, dy: Float, baseSensitivity: Float = 1.25f): Pair<Float, Float> {
        val dist = hypot(dx, dy)
        val gain = when {
            dist < 2f -> 0.85f
            dist < 10f -> 1.15f
            else -> (1.15f + ((dist - 10f) * 0.04f)).coerceAtMost(2.6f)
        } * baseSensitivity
        val sx = (dx * gain).coerceIn(-32000f, 32000f)
        val sy = (dy * gain).coerceIn(-32000f, 32000f)
        return sx to sy
    }

    fun applyTrackpadAccel(dx: Float, dy: Float, baseSensitivity: Float = 1.25f): Pair<Int, Int> {
        val (sx, sy) = applyTrackpadAccelFloat(dx, dy, baseSensitivity)
        return sx.roundToInt() to sy.roundToInt()
    }
}

object GamepadAxisMapper {
    const val STICK_DEADZONE = 0.12f

    fun mapStickAxis(raw: Float, invertY: Boolean = false): Int {
        val v = if (invertY) -raw else raw
        val mag = abs(v)
        if (mag <= STICK_DEADZONE) return 0
        val scaled = ((mag - STICK_DEADZONE) / (1f - STICK_DEADZONE)).coerceIn(0f, 1f)
        val curved = scaled.pow(1.15f) * if (v < 0f) -1f else 1f
        return (curved * 32767f).roundToInt().coerceIn(-32767, 32767)
    }

    fun mapTriggerAxis(raw: Float): Int = (raw.coerceIn(0f, 1f) * 255f).roundToInt().coerceIn(0, 255)
}

data class TouchPointerPoint(
    val id: Int,
    val x: Float,
    val y: Float,
)

class TouchAndPeripheralController(
    private val sendBinaryInput: (ByteArray) -> Unit,
    private val onToggleKeyboard: () -> Unit,
    private val onToggleControlCenter: () -> Unit,
    private val onTransformChanged: (zoom: Float, panX: Float, panY: Float) -> Unit,
    private val sendReliableInput: ((List<BinaryInputItem>) -> Unit)? = null,
) {
    @Volatile
    var canControl: Boolean = true

    @Volatile
    var touchMode: TouchControlMode = TouchControlMode.TRACKPAD

    @Volatile
    var aspectMode: AspectScaleMode = AspectScaleMode.FIT

    @Volatile
    var pinchZoomEnabled: Boolean = true

    @Volatile
    var cmdMapsToWin: Boolean = true

    @Volatile
    var fnMapsToEsc: Boolean = true

    @Volatile
    var naturalScrolling: Boolean = true

    @Volatile
    var gameMouseSensitivity: Float = 1.1f

    @Volatile
    var trackpadSensitivity: Float = 1.25f

    var videoWidth: Int = 1920
    var videoHeight: Int = 1080
    var viewWidth: Float = 1920f
    var viewHeight: Float = 1080f

    var zoom: Float = 1f
        private set
    var panX: Float = 0f
        private set
    var panY: Float = 0f
        private set

    // Touch gesture state
    private var primaryPointerId = -1
    private var primaryDownX = 0f
    private var primaryDownY = 0f
    private var primaryLastX = 0f
    private var primaryLastY = 0f
    private var primaryMoved = false
    private var primaryDownMs = 0L

    private var lastTapUpMs = 0L
    private var doubleTapDragging = false
    private var leftButtonDown = false

    private var twoFingerStartDist = 0f
    private var twoFingerStartZoom = 1f
    private var twoFingerStartPanX = 0f
    private var twoFingerStartPanY = 0f
    private var twoFingerStartMidX = 0f
    private var twoFingerStartMidY = 0f
    private var twoFingerLastMidX = 0f
    private var twoFingerLastMidY = 0f
    private var twoFingerScrollMoved = false
    private var twoFingerPinched = false
    private var twoFingerDownMs = 0L
    private var twoFingerScrollAccX = 0f
    private var twoFingerScrollAccY = 0f
    private var pendingDirectLeftDown = false
    private var pendingDirectDownNorm: Pair<Int, Int>? = null
    private var capturedRelRemX = 0f
    private var capturedRelRemY = 0f
    private var touchRelRemX = 0f
    private var touchRelRemY = 0f

    @Volatile
    var externalMouseActive: Boolean = false
        private set

    @Volatile
    var overlaysOpen: Boolean = false

    var onExternalMouseChanged: ((Boolean) -> Unit)? = null

    private fun setExternalMouseActive(active: Boolean) {
        if (externalMouseActive != active) {
            externalMouseActive = active
            onExternalMouseChanged?.invoke(active)
        }
    }

    private var threeFingerStartY = 0f
    private var threeFingerTriggered = false

    // Active multi-touch, stylus, external mouse, and virtual key tracking for leak-free releaseAllInputs()
    private val activeMultiTouchNorm = LinkedHashMap<Long, Pair<Int, Int>>()
    private var activeStylusDown = false
    private var lastStylusNorm: Pair<Int, Int> = 32768 to 32768
    private val heldExternalMouseButtons = LinkedHashSet<Int>()
    private val heldCapturedMouseButtons = LinkedHashSet<Int>()
    private val heldVirtualMouseButtons = LinkedHashSet<Int>()
    private val heldVirtualKeys = LinkedHashMap<Pair<Int, Int>, Boolean>() // (vk, scan) -> extended

    // Hardware keyboard tracking
    private val heldKeys = LinkedHashMap<Int, WinKeyMapping>()
    private val physicalModifiers = LinkedHashSet<Int>()
    private val deferredGuiKeys = LinkedHashSet<Int>()
    private val suppressedModifiers = LinkedHashSet<Int>()

    // Hardware gamepad state
    private var padButtons = 0
    private var padLt = 0
    private var padRt = 0
    private var padLx = 0
    private var padLy = 0
    private var padRx = 0
    private var padRy = 0
    private var chordTriggered = false
    private var lastGamepadNeutralSent = true
    private var lastGamepadTuple: IntArray? = null

    fun resetZoomAndPan() {
        zoom = 1f
        panX = 0f
        panY = 0f
        onTransformChanged(zoom, panX, panY)
    }

    fun onViewportSizeChanged(widthPx: Float, heightPx: Float) {
        viewWidth = widthPx.coerceAtLeast(1f)
        viewHeight = heightPx.coerceAtLeast(1f)
        val oldZoom = zoom
        val oldPanX = panX
        val oldPanY = panY
        clampPan()
        if (zoom != oldZoom || panX != oldPanX || panY != oldPanY) {
            onTransformChanged(zoom, panX, panY)
        }
    }

    fun attachPointerCaptureIfNeeded(view: View) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
            canControl &&
            !overlaysOpen &&
            touchMode == TouchControlMode.GAME_MOUSE
        ) {
            if (view.hasWindowFocus()) {
                runCatching { view.requestPointerCapture() }
            }
        } else {
            releasePointerCapture(view)
        }
    }

    fun releasePointerCapture(view: View) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && view.hasPointerCapture()) {
            runCatching { view.releasePointerCapture() }
        }
    }

    fun updateSystemGestureExclusion(
        view: View,
        extraRects: List<Rect> = emptyList(),
    ) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        val w = view.width
        val h = view.height
        if (w <= 0 || h <= 0) return
        val density = view.resources.displayMetrics.density
        val rects = mutableListOf<Rect>()
        // Protect right-edge action rail zone (<= 200dp vertical budget per Android Q+ edge rule)
        val edgeWidthPx = (36f * density).roundToInt().coerceAtMost(w / 4)
        val maxBandHeightPx = (196f * density).roundToInt().coerceAtMost(h)
        val bandTop = ((h - maxBandHeightPx) / 2).coerceAtLeast(0)
        rects.add(Rect(w - edgeWidthPx, bandTop, w, bandTop + maxBandHeightPx))
        // Protect left-edge virtual joystick lower band if space remains
        val leftBandHeightPx = (160f * density).roundToInt().coerceAtMost(h)
        val leftBandTop = (h - leftBandHeightPx - (24f * density).roundToInt()).coerceAtLeast(0)
        rects.add(Rect(0, leftBandTop, edgeWidthPx, (leftBandTop + leftBandHeightPx).coerceAtMost(h)))
        for (r in extraRects) {
            if (!r.isEmpty) rects.add(r)
        }
        view.systemGestureExclusionRects = rects
    }

    fun releaseAllInputs() {
        val releases = mutableListOf<BinaryInputItem>()

        if (leftButtonDown || doubleTapDragging) {
            leftButtonDown = false
            doubleTapDragging = false
            releases.add(BinaryInputItem.MouseButton(MouseBtn.LEFT, false))
        }
        if (heldExternalMouseButtons.isNotEmpty()) {
            for (btn in heldExternalMouseButtons) {
                releases.add(BinaryInputItem.MouseButton(btn, false))
            }
            heldExternalMouseButtons.clear()
        }
        if (heldCapturedMouseButtons.isNotEmpty()) {
            for (btn in heldCapturedMouseButtons) {
                releases.add(BinaryInputItem.MouseButton(btn, false))
            }
            heldCapturedMouseButtons.clear()
        }
        if (heldVirtualMouseButtons.isNotEmpty()) {
            for (btn in heldVirtualMouseButtons) {
                releases.add(BinaryInputItem.MouseButton(btn, false))
            }
            heldVirtualMouseButtons.clear()
        }

        if (activeMultiTouchNorm.isNotEmpty()) {
            for ((tid, pos) in activeMultiTouchNorm) {
                releases.add(BinaryInputItem.TouchContact(tid, TouchPhase.CANCEL, pos.first, pos.second))
            }
            activeMultiTouchNorm.clear()
        }

        if (activeStylusDown) {
            activeStylusDown = false
            releases.add(
                BinaryInputItem.PenContact(
                    TouchPhase.CANCEL,
                    lastStylusNorm.first,
                    lastStylusNorm.second,
                    0,
                    0,
                    0,
                    0,
                ),
            )
        }

        if (heldKeys.isNotEmpty()) {
            for (k in heldKeys.values) {
                releases.add(BinaryInputItem.Key(k.vk, k.scan, down = false, extended = k.extended))
            }
            heldKeys.clear()
        }
        physicalModifiers.clear()
        deferredGuiKeys.clear()
        suppressedModifiers.clear()

        if (heldVirtualKeys.isNotEmpty()) {
            for ((keyPair, ext) in heldVirtualKeys) {
                releases.add(BinaryInputItem.Key(keyPair.first, keyPair.second, down = false, extended = ext))
            }
            heldVirtualKeys.clear()
        }

        val hadGamepadActivity = padButtons != 0 || padLt != 0 || padRt != 0 ||
            padLx != 0 || padLy != 0 || padRx != 0 || padRy != 0 || !lastGamepadNeutralSent
        padButtons = 0
        padLt = 0
        padRt = 0
        padLx = 0
        padLy = 0
        padRx = 0
        padRy = 0
        chordTriggered = false
        if (hadGamepadActivity) {
            val neutral = BinaryInputItem.GamepadState(0, 0, 0, 0, 0, 0, 0)
            releases.add(neutral)
            lastGamepadNeutralSent = true
            lastGamepadTuple = intArrayOf(0, 0, 0, 0, 0, 0, 0)
        }

        primaryPointerId = -1
        primaryMoved = false
        pendingDirectLeftDown = false
        pendingDirectDownNorm = null
        twoFingerScrollMoved = false
        twoFingerPinched = false
        threeFingerTriggered = false
        twoFingerScrollAccX = 0f
        twoFingerScrollAccY = 0f
        capturedRelRemX = 0f
        capturedRelRemY = 0f
        touchRelRemX = 0f
        touchRelRemY = 0f

        if (releases.isNotEmpty()) {
            dispatchInputItems(releases, reliable = true)
        }
    }

    fun onCapturedPointer(event: MotionEvent): Boolean {
        val action = event.actionMasked
        val items = mutableListOf<BinaryInputItem>()
        if (canControl) {
            val isTouchpad = event.isFromSource(InputDevice.SOURCE_TOUCHPAD)
            val rawDx = event.getAxisValue(MotionEvent.AXIS_RELATIVE_X)
            val rawDy = event.getAxisValue(MotionEvent.AXIS_RELATIVE_Y)
            // Touchpad stationary/gesture events report AXIS_RELATIVE_X == 0 while event.x is absolute position!
            val dx = if (!isTouchpad && rawDx == 0f && rawDy == 0f) event.x else rawDx
            val dy = if (!isTouchpad && rawDx == 0f && rawDy == 0f) event.y else rawDy
            val totalX = dx * gameMouseSensitivity + capturedRelRemX
            val totalY = dy * gameMouseSensitivity + capturedRelRemY
            val idx = totalX.toInt()
            val idy = totalY.toInt()
            capturedRelRemX = totalX - idx
            capturedRelRemY = totalY - idy
            if (idx != 0 || idy != 0) {
                items.add(BinaryInputItem.MouseMoveRel(idx, idy))
            }
        }
        when (action) {
            MotionEvent.ACTION_BUTTON_PRESS -> if (canControl) {
                buttonCodeFromEvent(event.actionButton)?.let { btn ->
                    heldCapturedMouseButtons.add(btn)
                    items.add(BinaryInputItem.MouseButton(btn, true))
                }
            }
            MotionEvent.ACTION_BUTTON_RELEASE -> {
                buttonCodeFromEvent(event.actionButton)?.let { btn ->
                    if (heldCapturedMouseButtons.remove(btn) || canControl) {
                        items.add(BinaryInputItem.MouseButton(btn, false))
                    }
                }
            }
            MotionEvent.ACTION_SCROLL -> if (canControl) {
                val sign = if (naturalScrolling) 1f else -1f
                val vy = (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f * sign).roundToInt()
                val hx = (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f * sign).roundToInt()
                if (vy != 0 || hx != 0) items.add(BinaryInputItem.MouseWheel(hx, vy))
            }
        }
        if (items.isNotEmpty()) {
            sendBinaryInput(InputBinaryCodec.encodeBatch(items))
        }
        return true
    }

    fun onGenericMotion(event: MotionEvent): Boolean {
        if (event.isFromSource(InputDevice.SOURCE_GAMEPAD) || event.isFromSource(InputDevice.SOURCE_JOYSTICK)) {
            return handleGamepadMotion(event)
        }
        val toolType = if (event.pointerCount > 0) event.getToolType(0) else MotionEvent.TOOL_TYPE_FINGER
        if (toolType == MotionEvent.TOOL_TYPE_STYLUS || toolType == MotionEvent.TOOL_TYPE_ERASER) {
            return handleStylusEvent(event)
        }
        if (event.isFromSource(InputDevice.SOURCE_MOUSE) || event.isFromSource(InputDevice.SOURCE_TOUCHPAD)) {
            return handleMouseGenericMotion(event)
        }
        return false
    }

    fun onTouchOrMouseEvent(event: MotionEvent): Boolean {
        if (event.isFromSource(InputDevice.SOURCE_MOUSE)) {
            return handleExternalMouseTouch(event)
        }
        val toolType = if (event.pointerCount > 0) event.getToolType(0) else MotionEvent.TOOL_TYPE_FINGER
        if (toolType == MotionEvent.TOOL_TYPE_STYLUS || toolType == MotionEvent.TOOL_TYPE_ERASER) {
            return handleStylusEvent(event)
        }
        return when (touchMode) {
            TouchControlMode.TABLET_MULTI -> handleMultiTouchTablet(event)
            TouchControlMode.DIRECT_TOUCH -> handleDirectTouch(event)
            TouchControlMode.TRACKPAD, TouchControlMode.GAME_MOUSE -> handleTrackpadOrGame(event)
        }
    }

    fun onKeyEvent(event: KeyEvent): Boolean {
        if (event.isFromSource(InputDevice.SOURCE_GAMEPAD) || event.isFromSource(InputDevice.SOURCE_JOYSTICK)) {
            return handleGamepadKey(event)
        }
        val down = event.action == KeyEvent.ACTION_DOWN
        val up = event.action == KeyEvent.ACTION_UP
        if (!down && !up) return false
        return handleHardwareKeyStep(
            keyCode = event.keyCode,
            isDown = down,
            repeatCount = event.repeatCount,
            isCapsLockOn = event.isCapsLockOn,
            isNumLockOn = event.isNumLockOn,
            unicodeChar = if (down) event.unicodeChar else 0,
        )
    }

    fun handleHardwareKeyStep(
        keyCode: Int,
        isDown: Boolean,
        repeatCount: Int = 0,
        isCapsLockOn: Boolean = false,
        isNumLockOn: Boolean = false,
        unicodeChar: Int = 0,
    ): Boolean {
        val isGui = keyCode == KeyEvent.KEYCODE_META_LEFT || keyCode == KeyEvent.KEYCODE_META_RIGHT
        val isCtrl = keyCode == KeyEvent.KEYCODE_CTRL_LEFT || keyCode == KeyEvent.KEYCODE_CTRL_RIGHT

        if (!isDown) {
            physicalModifiers.remove(keyCode)
            val wasSuppressed = suppressedModifiers.remove(keyCode)
            val held = heldKeys.remove(keyCode)
            if (held != null) {
                dispatchInputItems(listOf(BinaryInputItem.Key(held.vk, held.scan, down = false, extended = held.extended)), reliable = true)
                return true
            }
            if (deferredGuiKeys.remove(keyCode)) {
                if (!wasSuppressed && canControl) {
                    val mapped = resolveHardwareMapping(keyCode)
                    if (mapped != null) {
                        dispatchInputItems(
                            listOf(
                                BinaryInputItem.Key(mapped.vk, mapped.scan, down = true, extended = mapped.extended),
                                BinaryInputItem.Key(mapped.vk, mapped.scan, down = false, extended = mapped.extended),
                            ),
                            reliable = true,
                        )
                    }
                }
                return true
            }
            return wasSuppressed
        }

        if (!canControl) return false
        if (isGui || isCtrl) {
            physicalModifiers.add(keyCode)
        }
        if (suppressedModifiers.contains(keyCode)) return true

        val cmdDown = physicalModifiers.contains(KeyEvent.KEYCODE_META_LEFT) ||
            physicalModifiers.contains(KeyEvent.KEYCODE_META_RIGHT)
        val ctrlDown = physicalModifiers.contains(KeyEvent.KEYCODE_CTRL_LEFT) ||
            physicalModifiers.contains(KeyEvent.KEYCODE_CTRL_RIGHT)

        // Cmd + . or Ctrl + [ acts as universal Esc fallback without triggering Windows Start menu
        if (fnMapsToEsc && ((cmdDown && keyCode == KeyEvent.KEYCODE_PERIOD) || (ctrlDown && keyCode == KeyEvent.KEYCODE_LEFT_BRACKET))) {
            val batch = mutableListOf<BinaryInputItem>()
            for (mod in listOf(
                KeyEvent.KEYCODE_META_LEFT,
                KeyEvent.KEYCODE_META_RIGHT,
                KeyEvent.KEYCODE_CTRL_LEFT,
                KeyEvent.KEYCODE_CTRL_RIGHT,
            )) {
                if (physicalModifiers.contains(mod)) {
                    deferredGuiKeys.remove(mod)
                    suppressedModifiers.add(mod)
                    heldKeys.remove(mod)?.let { k ->
                        batch.add(BinaryInputItem.Key(k.vk, k.scan, down = false, extended = k.extended))
                    }
                }
            }
            batch.add(BinaryInputItem.Key(0x1B, 0x01, down = true, extended = false))
            batch.add(BinaryInputItem.Key(0x1B, 0x01, down = false, extended = false))
            suppressedModifiers.add(keyCode)
            dispatchInputItems(batch, reliable = true)
            return true
        }

        // Isolated Win tap opens Start; defer emitting Win until another key arrives or isolated release occurs.
        if (isGui && cmdMapsToWin && fnMapsToEsc && !heldKeys.containsKey(keyCode)) {
            deferredGuiKeys.add(keyCode)
            return true
        }

        val mapped = heldKeys[keyCode] ?: resolveHardwareMapping(keyCode)
        if (mapped != null) {
            val items = mutableListOf<BinaryInputItem>()
            val isLockKey = keyCode == KeyEvent.KEYCODE_CAPS_LOCK || keyCode == KeyEvent.KEYCODE_NUM_LOCK
            // Never emit LockStateSync + VK_CAPITAL/VK_NUMLOCK in the same keystroke (would double-toggle on Windows).
            if (repeatCount == 0 && !isLockKey) {
                items.add(BinaryInputItem.LockStateSync(isCapsLockOn, isNumLockOn))
            }
            if (deferredGuiKeys.isNotEmpty()) {
                for (mod in deferredGuiKeys.toList()) {
                    resolveHardwareMapping(mod)?.let { m ->
                        heldKeys[mod] = m
                        items.add(BinaryInputItem.Key(m.vk, m.scan, down = true, extended = m.extended))
                    }
                }
                deferredGuiKeys.clear()
            }
            heldKeys[keyCode] = mapped
            items.add(BinaryInputItem.Key(mapped.vk, mapped.scan, down = true, extended = mapped.extended))
            sendBinaryInput(InputBinaryCodec.encodeBatch(items))
            return true
        }

        if ((unicodeChar and KeyCharacterMap.COMBINING_ACCENT) != 0) {
            return false
        }
        val cleanUnicode = unicodeChar and KeyCharacterMap.COMBINING_ACCENT_MASK
        if (cleanUnicode != 0) {
            val ch = cleanUnicode.toChar().toString()
            sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.UnicodeText(ch))))
            return true
        }
        return false
    }

    private fun resolveHardwareMapping(keyCode: Int): WinKeyMapping? {
        if (fnMapsToEsc && keyCode == KeyEvent.KEYCODE_FUNCTION) {
            return WinKeyMapping(0x1B, 0x01, extended = false)
        }
        if (!cmdMapsToWin) {
            if (keyCode == KeyEvent.KEYCODE_META_LEFT) return WinKeyMapping(0xA2, 0x1D, extended = false)
            if (keyCode == KeyEvent.KEYCODE_META_RIGHT) return WinKeyMapping(0xA3, 0x1D, extended = true)
        }
        return WindowsVkMap.lookup(keyCode)
    }

    fun sendVirtualKeyTap(vk: Int, scan: Int, extended: Boolean = false) {
        if (!canControl) return
        val batch = InputBinaryCodec.encodeBatch(
            listOf(
                BinaryInputItem.Key(vk, scan, true, extended),
                BinaryInputItem.Key(vk, scan, false, extended),
            ),
        )
        sendBinaryInput(batch)
    }

    fun sendVirtualKeyState(vk: Int, scan: Int, down: Boolean, extended: Boolean = false) {
        if (down) {
            if (!canControl) return
            heldVirtualKeys[vk to scan] = extended
        } else {
            heldVirtualKeys.remove(vk to scan)
        }
        sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.Key(vk, scan, down, extended))))
    }

    fun sendUnicodeText(text: String) {
        if (!canControl || text.isEmpty()) return
        val items = listOf(BinaryInputItem.UnicodeText(text))
        if (sendReliableInput != null) {
            sendReliableInput.invoke(items)
        } else {
            sendBinaryInput(InputBinaryCodec.encodeBatch(items))
        }
    }

    fun sendMouseButton(button: Int, down: Boolean) {
        if (down) {
            if (!canControl) return
            heldVirtualMouseButtons.add(button)
        } else {
            heldVirtualMouseButtons.remove(button)
        }
        sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseButton(button, down))))
    }

    fun sendMouseClick(button: Int) {
        if (!canControl) return
        sendBinaryInput(
            InputBinaryCodec.encodeBatch(
                listOf(
                    BinaryInputItem.MouseButton(button, true),
                    BinaryInputItem.MouseButton(button, false),
                ),
            ),
        )
    }

    fun sendMouseRel(dx: Int, dy: Int) {
        if (!canControl || (dx == 0 && dy == 0)) return
        sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseMoveRel(dx, dy))))
    }

    fun sendMouseWheel(dx: Int, dy: Int) {
        if (!canControl || (dx == 0 && dy == 0)) return
        sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseWheel(dx, dy))))
    }

    fun sendVirtualGamepad(
        buttons: Int,
        lt: Int,
        rt: Int,
        lx: Int,
        ly: Int,
        rx: Int,
        ry: Int,
    ) {
        if (!canControl) return
        sendBinaryInput(
            InputBinaryCodec.encodeBatch(
                listOf(BinaryInputItem.GamepadState(buttons, lt, rt, lx, ly, rx, ry)),
            ),
        )
    }

    private fun syncExternalMouseButtonState(
        buttonState: Int,
        fallbackPrimaryIfEmpty: Boolean,
        items: MutableList<BinaryInputItem>,
    ) {
        val desired = LinkedHashSet<Int>()
        if ((buttonState and MotionEvent.BUTTON_PRIMARY) != 0) desired.add(MouseBtn.LEFT)
        if ((buttonState and MotionEvent.BUTTON_SECONDARY) != 0) desired.add(MouseBtn.RIGHT)
        if ((buttonState and MotionEvent.BUTTON_TERTIARY) != 0) desired.add(MouseBtn.MIDDLE)
        if ((buttonState and MotionEvent.BUTTON_BACK) != 0) desired.add(MouseBtn.BACK)
        if ((buttonState and MotionEvent.BUTTON_FORWARD) != 0) desired.add(MouseBtn.FORWARD)
        if (desired.isEmpty() && fallbackPrimaryIfEmpty) {
            desired.add(MouseBtn.LEFT)
        }

        for (held in heldExternalMouseButtons.toList()) {
            if (held !in desired) {
                heldExternalMouseButtons.remove(held)
                items.add(BinaryInputItem.MouseButton(held, false))
            }
        }
        for (btn in desired) {
            if (heldExternalMouseButtons.add(btn)) {
                items.add(BinaryInputItem.MouseButton(btn, true))
            }
        }
    }

    private fun handleMouseGenericMotion(event: MotionEvent): Boolean {
        val items = mutableListOf<BinaryInputItem>()
        when (event.actionMasked) {
            MotionEvent.ACTION_HOVER_ENTER,
            MotionEvent.ACTION_HOVER_MOVE,
            MotionEvent.ACTION_MOVE -> {
                setExternalMouseActive(true)
                if (canControl) {
                    val (nx, ny) = toNormalized(event.x, event.y)
                    items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
                }
            }
            MotionEvent.ACTION_HOVER_EXIT -> {
                if (heldExternalMouseButtons.isEmpty()) {
                    setExternalMouseActive(false)
                }
            }
            MotionEvent.ACTION_SCROLL -> {
                setExternalMouseActive(true)
                if (canControl) {
                    val sign = if (naturalScrolling) 1f else -1f
                    val vy = (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f * sign).roundToInt()
                    val hx = (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f * sign).roundToInt()
                    if (vy != 0 || hx != 0) items.add(BinaryInputItem.MouseWheel(hx, vy))
                }
            }
            MotionEvent.ACTION_BUTTON_PRESS -> {
                setExternalMouseActive(true)
                if (canControl) {
                    val (nx, ny) = toNormalized(event.x, event.y)
                    items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
                    buttonCodeFromEvent(event.actionButton)?.let { btn ->
                        heldExternalMouseButtons.add(btn)
                        items.add(BinaryInputItem.MouseButton(btn, true))
                    } ?: syncExternalMouseButtonState(event.buttonState, fallbackPrimaryIfEmpty = true, items = items)
                }
            }
            MotionEvent.ACTION_BUTTON_RELEASE -> {
                buttonCodeFromEvent(event.actionButton)?.let { btn ->
                    if (heldExternalMouseButtons.remove(btn) || canControl) {
                        items.add(BinaryInputItem.MouseButton(btn, false))
                    }
                } ?: syncExternalMouseButtonState(event.buttonState, fallbackPrimaryIfEmpty = false, items = items)
            }
        }
        if (items.isNotEmpty()) {
            sendBinaryInput(InputBinaryCodec.encodeBatch(items))
            return true
        }
        return event.actionMasked == MotionEvent.ACTION_HOVER_ENTER ||
            event.actionMasked == MotionEvent.ACTION_HOVER_EXIT ||
            event.actionMasked == MotionEvent.ACTION_HOVER_MOVE
    }

    private fun handleExternalMouseTouch(event: MotionEvent): Boolean {
        setExternalMouseActive(true)
        val items = mutableListOf<BinaryInputItem>()
        val (nx, ny) = toNormalized(event.x, event.y)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> if (canControl) {
                items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
                syncExternalMouseButtonState(event.buttonState, fallbackPrimaryIfEmpty = true, items = items)
            }
            MotionEvent.ACTION_MOVE -> if (canControl) {
                items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
                syncExternalMouseButtonState(event.buttonState, fallbackPrimaryIfEmpty = false, items = items)
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (canControl) {
                    items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
                }
                if (heldExternalMouseButtons.isNotEmpty()) {
                    for (btn in heldExternalMouseButtons) {
                        items.add(BinaryInputItem.MouseButton(btn, false))
                    }
                    heldExternalMouseButtons.clear()
                } else if (canControl && event.actionMasked == MotionEvent.ACTION_UP) {
                    items.add(BinaryInputItem.MouseButton(MouseBtn.LEFT, false))
                }
            }
        }
        if (items.isNotEmpty()) sendBinaryInput(InputBinaryCodec.encodeBatch(items))
        return true
    }

    private fun handleStylusEvent(event: MotionEvent): Boolean {
        val (nx, ny) = toNormalized(event.x, event.y)
        val toolType = if (event.pointerCount > 0) event.getToolType(0) else MotionEvent.TOOL_TYPE_STYLUS
        val fields = StylusInputMath.computeFields(
            actionMasked = event.actionMasked,
            toolType = toolType,
            buttonState = event.buttonState,
            rawPressure = event.pressure,
        )
        when (fields.phase) {
            TouchPhase.DOWN, TouchPhase.MOVE -> {
                if (!canControl) return false
                activeStylusDown = true
                lastStylusNorm = nx to ny
            }
            TouchPhase.HOVER -> {
                if (!canControl) return false
                activeStylusDown = false
                lastStylusNorm = nx to ny
            }
            else -> {
                if (!activeStylusDown && !canControl) return false
                activeStylusDown = false
            }
        }
        val tiltRad = event.getAxisValue(MotionEvent.AXIS_TILT)
        val orient = event.getAxisValue(MotionEvent.AXIS_ORIENTATION)
        val deg = Math.toDegrees(tiltRad.toDouble()).toFloat().coerceIn(-90f, 90f)
        val tx = (deg * kotlin.math.sin(orient)).roundToInt().coerceIn(-90, 90)
        val ty = (deg * kotlin.math.cos(orient)).roundToInt().coerceIn(-90, 90)
        sendBinaryInput(
            InputBinaryCodec.encodeBatch(
                listOf(BinaryInputItem.PenContact(fields.phase, nx, ny, fields.pressure, tx, ty, fields.buttons)),
            ),
        )
        return true
    }

    private fun handleDirectTouch(event: MotionEvent): Boolean {
        val points = extractPointers(event)
        return handleDirectTouchStep(
            actionMasked = event.actionMasked,
            actionIndex = event.actionIndex,
            pointers = points,
            eventTimeMs = event.eventTime,
        )
    }

    fun handleDirectTouchStep(
        actionMasked: Int,
        actionIndex: Int,
        pointers: List<TouchPointerPoint>,
        eventTimeMs: Long = SystemClock.uptimeMillis(),
    ): Boolean {
        if (pointers.isEmpty()) return false
        when (actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val p0 = pointers[0]
                primaryPointerId = p0.id
                primaryDownX = p0.x
                primaryDownY = p0.y
                primaryLastX = p0.x
                primaryLastY = p0.y
                primaryMoved = false
                primaryDownMs = eventTimeMs
                twoFingerScrollMoved = false
                twoFingerPinched = false
                threeFingerTriggered = false
                // Defer emitting LEFT down until 1-finger drag begins or tap commits on UP so
                // 2-finger pinch/scroll/right-tap gestures never misfire a stray left-down click.
                leftButtonDown = false
                pendingDirectLeftDown = canControl
                pendingDirectDownNorm = if (canControl) toNormalized(p0.x, p0.y) else null
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                pendingDirectLeftDown = false
                pendingDirectDownNorm = null
                if (leftButtonDown) {
                    leftButtonDown = false
                    dispatchInputItems(listOf(BinaryInputItem.MouseButton(MouseBtn.LEFT, false)), reliable = true)
                }
                if (pointers.size == 2) {
                    beginTwoFingerTransform(pointers[0], pointers[1], eventTimeMs)
                } else if (pointers.size >= 3) {
                    beginThreeFingerSwipe(pointers)
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (pointers.size == 1 && !twoFingerScrollMoved && !twoFingerPinched) {
                    val active = pointers.firstOrNull { it.id == primaryPointerId } ?: pointers[0]
                    val dx = active.x - primaryLastX
                    val dy = active.y - primaryLastY
                    primaryLastX = active.x
                    primaryLastY = active.y
                    if (!primaryMoved && hypot(active.x - primaryDownX, active.y - primaryDownY) > 10f) {
                        primaryMoved = true
                    }
                    if (!canControl) {
                        if (zoom > 1.01f) {
                            panX += dx
                            panY += dy
                            clampPan()
                            onTransformChanged(zoom, panX, panY)
                        }
                    } else if (pendingDirectLeftDown && primaryMoved) {
                        val downNorm = pendingDirectDownNorm ?: toNormalized(primaryDownX, primaryDownY)
                        pendingDirectLeftDown = false
                        pendingDirectDownNorm = null
                        leftButtonDown = true
                        val (nx, ny) = toNormalized(active.x, active.y)
                        dispatchInputItems(
                            listOf(
                                BinaryInputItem.MouseMoveAbs(downNorm.first, downNorm.second),
                                BinaryInputItem.MouseButton(MouseBtn.LEFT, true),
                                BinaryInputItem.MouseMoveAbs(nx, ny),
                            ),
                            reliable = true,
                        )
                    } else if (leftButtonDown) {
                        val (nx, ny) = toNormalized(active.x, active.y)
                        sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseMoveAbs(nx, ny))))
                    }
                } else if (pointers.size == 2) {
                    val p0 = pointers[0]
                    val p1 = pointers[1]
                    val dist = hypot(p0.x - p1.x, p0.y - p1.y)
                    val midX = (p0.x + p1.x) * 0.5f
                    val midY = (p0.y + p1.y) * 0.5f
                    if (pinchZoomEnabled &&
                        twoFingerStartDist > 10f &&
                        (twoFingerPinched || (!twoFingerScrollMoved && abs(dist - twoFingerStartDist) > 22f))
                    ) {
                        twoFingerPinched = true
                        twoFingerScrollMoved = true
                        updateTwoFingerZoomAndPan(p0, p1)
                    } else {
                        val dx = midX - twoFingerLastMidX
                        val dy = midY - twoFingerLastMidY
                        twoFingerLastMidX = midX
                        twoFingerLastMidY = midY
                        if (hypot(dx, dy) > 4f) twoFingerScrollMoved = true
                        if (canControl && twoFingerScrollMoved) {
                            val sign = if (naturalScrolling) 1f else -1f
                            twoFingerScrollAccY += dy * 3.5f * sign
                            twoFingerScrollAccX += dx * 3.5f * sign
                            val wheelY = twoFingerScrollAccY.toInt()
                            val wheelX = twoFingerScrollAccX.toInt()
                            if (abs(wheelY) >= 12 || abs(wheelX) >= 12) {
                                twoFingerScrollAccY -= wheelY
                                twoFingerScrollAccX -= wheelX
                                sendMouseWheel(-wheelX, wheelY)
                            }
                        }
                    }
                } else if (pointers.size >= 3 && canControl) {
                    updateThreeFingerSwipe(pointers)
                }
            }
            MotionEvent.ACTION_POINTER_UP -> {
                pendingDirectLeftDown = false
                pendingDirectDownNorm = null
                if (leftButtonDown) {
                    leftButtonDown = false
                    dispatchInputItems(listOf(BinaryInputItem.MouseButton(MouseBtn.LEFT, false)), reliable = true)
                }
                if (pointers.size == 2) {
                    val liftedIdx = actionIndex.coerceIn(0, 1)
                    val remIdx = if (liftedIdx == 0) 1 else 0
                    val rem = pointers[remIdx]
                    if (canControl && !twoFingerScrollMoved && !twoFingerPinched && (eventTimeMs - twoFingerDownMs) < 280L) {
                        val midX = (pointers[0].x + pointers[1].x) * 0.5f
                        val midY = (pointers[0].y + pointers[1].y) * 0.5f
                        val (nx, ny) = toNormalized(midX, midY)
                        sendBinaryInput(
                            InputBinaryCodec.encodeBatch(
                                listOf(
                                    BinaryInputItem.MouseMoveAbs(nx, ny),
                                    BinaryInputItem.MouseButton(MouseBtn.RIGHT, true),
                                    BinaryInputItem.MouseButton(MouseBtn.RIGHT, false),
                                ),
                            ),
                        )
                    }
                    primaryPointerId = rem.id
                    primaryDownX = rem.x
                    primaryDownY = rem.y
                    primaryLastX = rem.x
                    primaryLastY = rem.y
                    primaryMoved = true
                    twoFingerScrollAccX = 0f
                    twoFingerScrollAccY = 0f
                } else if (pointers.size == 3) {
                    val remaining = pointers.filterIndexed { index, _ -> index != actionIndex }
                    if (remaining.size == 2) {
                        beginTwoFingerTransform(remaining[0], remaining[1], eventTimeMs)
                    }
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                val hadPendingTap = pendingDirectLeftDown
                pendingDirectLeftDown = false
                pendingDirectDownNorm = null
                val active = pointers.firstOrNull { it.id == primaryPointerId } ?: pointers[0]
                if (leftButtonDown) {
                    leftButtonDown = false
                    val items = if (actionMasked == MotionEvent.ACTION_UP) {
                        val (nx, ny) = toNormalized(active.x, active.y)
                        listOf(
                            BinaryInputItem.MouseMoveAbs(nx, ny),
                            BinaryInputItem.MouseButton(MouseBtn.LEFT, false),
                        )
                    } else {
                        listOf(BinaryInputItem.MouseButton(MouseBtn.LEFT, false))
                    }
                    dispatchInputItems(items, reliable = true)
                } else if (
                    actionMasked == MotionEvent.ACTION_UP &&
                    hadPendingTap &&
                    canControl &&
                    !twoFingerScrollMoved &&
                    !twoFingerPinched &&
                    !threeFingerTriggered
                ) {
                    val (nx, ny) = toNormalized(active.x, active.y)
                    dispatchInputItems(
                        listOf(
                            BinaryInputItem.MouseMoveAbs(nx, ny),
                            BinaryInputItem.MouseButton(MouseBtn.LEFT, true),
                            BinaryInputItem.MouseButton(MouseBtn.LEFT, false),
                        ),
                        reliable = true,
                    )
                }
                primaryPointerId = -1
                twoFingerScrollMoved = false
                twoFingerPinched = false
                threeFingerTriggered = false
                twoFingerScrollAccX = 0f
                twoFingerScrollAccY = 0f
            }
        }
        return true
    }

    private fun handleMultiTouchTablet(event: MotionEvent): Boolean =
        handleMultiTouchTabletStep(
            actionMasked = event.actionMasked,
            actionIndex = event.actionIndex,
            pointers = extractPointers(event),
        )

    fun handleMultiTouchTabletStep(
        actionMasked: Int,
        actionIndex: Int,
        pointers: List<TouchPointerPoint>,
    ): Boolean {
        if (pointers.isEmpty()) return false
        val count = pointers.size.coerceAtMost(10)
        val items = mutableListOf<BinaryInputItem>()
        var isRelease = false
        when (actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                if (!canControl) return false
                for (i in 0 until count) {
                    val p = pointers[i]
                    val tid = p.id.toLong() + 1L
                    val (nx, ny) = toNormalized(p.x, p.y)
                    activeMultiTouchNorm[tid] = nx to ny
                    val phase = if (i == actionIndex) TouchPhase.DOWN else TouchPhase.MOVE
                    items.add(BinaryInputItem.TouchContact(tid, phase, nx, ny))
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (!canControl) return false
                for (i in 0 until count) {
                    val p = pointers[i]
                    val tid = p.id.toLong() + 1L
                    val (nx, ny) = toNormalized(p.x, p.y)
                    activeMultiTouchNorm[tid] = nx to ny
                    items.add(BinaryInputItem.TouchContact(tid, TouchPhase.MOVE, nx, ny))
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                isRelease = true
                for (i in 0 until count) {
                    val p = pointers[i]
                    val tid = p.id.toLong() + 1L
                    val (nx, ny) = toNormalized(p.x, p.y)
                    if (i == actionIndex) {
                        val wasActive = activeMultiTouchNorm.remove(tid) != null
                        if (wasActive || canControl) {
                            items.add(BinaryInputItem.TouchContact(tid, TouchPhase.UP, nx, ny))
                        }
                    } else if (canControl) {
                        activeMultiTouchNorm[tid] = nx to ny
                        items.add(BinaryInputItem.TouchContact(tid, TouchPhase.MOVE, nx, ny))
                    }
                }
            }
            MotionEvent.ACTION_CANCEL -> {
                isRelease = true
                val seen = HashSet<Long>(count)
                for (i in 0 until count) {
                    val p = pointers[i]
                    val tid = p.id.toLong() + 1L
                    seen.add(tid)
                    val (nx, ny) = toNormalized(p.x, p.y)
                    val wasActive = activeMultiTouchNorm.remove(tid) != null
                    if (wasActive || canControl) {
                        items.add(BinaryInputItem.TouchContact(tid, TouchPhase.CANCEL, nx, ny))
                    }
                }
                if (activeMultiTouchNorm.isNotEmpty()) {
                    for ((tid, pos) in activeMultiTouchNorm.entries.toList()) {
                        if (seen.add(tid)) {
                            items.add(BinaryInputItem.TouchContact(tid, TouchPhase.CANCEL, pos.first, pos.second))
                        }
                    }
                    activeMultiTouchNorm.clear()
                }
            }
        }
        if (items.isNotEmpty()) {
            val reliable = isRelease || actionMasked == MotionEvent.ACTION_DOWN || actionMasked == MotionEvent.ACTION_POINTER_DOWN
            dispatchInputItems(items, reliable = reliable)
        }
        return true
    }

    private fun handleTrackpadOrGame(event: MotionEvent): Boolean {
        val isGame = touchMode == TouchControlMode.GAME_MOUSE
        val pointers = extractPointers(event)
        if (pointers.isEmpty()) return false
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val p0 = pointers[0]
                primaryPointerId = p0.id
                primaryDownX = p0.x
                primaryDownY = p0.y
                primaryLastX = p0.x
                primaryLastY = p0.y
                primaryMoved = false
                primaryDownMs = event.eventTime
                twoFingerScrollMoved = false
                twoFingerPinched = false
                threeFingerTriggered = false
                touchRelRemX = 0f
                touchRelRemY = 0f
                val now = primaryDownMs
                if (canControl && !isGame && (now - lastTapUpMs) <= 240L) {
                    doubleTapDragging = true
                    leftButtonDown = true
                    sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseButton(MouseBtn.LEFT, true))))
                }
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                if (doubleTapDragging || leftButtonDown) {
                    doubleTapDragging = false
                    leftButtonDown = false
                    dispatchInputItems(listOf(BinaryInputItem.MouseButton(MouseBtn.LEFT, false)), reliable = true)
                }
                if (pointers.size == 2) {
                    beginTwoFingerTransform(pointers[0], pointers[1], event.eventTime)
                } else if (pointers.size >= 3) {
                    beginThreeFingerSwipe(pointers)
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (pointers.size == 1) {
                    val active = pointers.firstOrNull { it.id == primaryPointerId } ?: pointers[0]
                    val dx = active.x - primaryLastX
                    val dy = active.y - primaryLastY
                    primaryLastX = active.x
                    primaryLastY = active.y
                    if (hypot(active.x - primaryDownX, active.y - primaryDownY) > 10f) {
                        primaryMoved = true
                    }
                    if (!canControl) {
                        if (zoom > 1.01f) {
                            panX += dx
                            panY += dy
                            clampPan()
                            onTransformChanged(zoom, panX, panY)
                        }
                    } else if (isGame) {
                        val totalX = dx * gameMouseSensitivity + touchRelRemX
                        val totalY = dy * gameMouseSensitivity + touchRelRemY
                        val rdx = totalX.toInt()
                        val rdy = totalY.toInt()
                        touchRelRemX = totalX - rdx
                        touchRelRemY = totalY - rdy
                        if (rdx != 0 || rdy != 0) sendMouseRel(rdx, rdy)
                    } else {
                        val (fx, fy) = TouchCoordinateMath.applyTrackpadAccelFloat(dx, dy, trackpadSensitivity)
                        val totalX = fx + touchRelRemX
                        val totalY = fy + touchRelRemY
                        val adx = totalX.toInt()
                        val ady = totalY.toInt()
                        touchRelRemX = totalX - adx
                        touchRelRemY = totalY - ady
                        if (adx != 0 || ady != 0) sendMouseRel(adx, ady)
                    }
                } else if (pointers.size == 2) {
                    val p0 = pointers[0]
                    val p1 = pointers[1]
                    val midX = (p0.x + p1.x) * 0.5f
                    val midY = (p0.y + p1.y) * 0.5f
                    val dist = hypot(p0.x - p1.x, p0.y - p1.y)
                    if (pinchZoomEnabled &&
                        twoFingerStartDist > 10f &&
                        (twoFingerPinched || (!twoFingerScrollMoved && abs(dist - twoFingerStartDist) > 28f))
                    ) {
                        twoFingerPinched = true
                        twoFingerScrollMoved = true
                        updateTwoFingerZoomAndPan(p0, p1)
                    } else {
                        val dx = midX - twoFingerLastMidX
                        val dy = midY - twoFingerLastMidY
                        twoFingerLastMidX = midX
                        twoFingerLastMidY = midY
                        if (hypot(dx, dy) > 2f) twoFingerScrollMoved = true
                        if (canControl) {
                            val sign = if (naturalScrolling) 1f else -1f
                            twoFingerScrollAccY += dy * 3.5f * sign
                            twoFingerScrollAccX += dx * 3.5f * sign
                            val wheelY = twoFingerScrollAccY.toInt()
                            val wheelX = twoFingerScrollAccX.toInt()
                            if (abs(wheelY) >= 12 || abs(wheelX) >= 12) {
                                twoFingerScrollAccY -= wheelY
                                twoFingerScrollAccX -= wheelX
                                sendMouseWheel(-wheelX, wheelY)
                            }
                        }
                    }
                } else if (pointers.size >= 3 && canControl) {
                    updateThreeFingerSwipe(pointers)
                }
            }
            MotionEvent.ACTION_POINTER_UP -> {
                if (pointers.size == 2) {
                    if (canControl && !twoFingerScrollMoved && !twoFingerPinched && !isGame) {
                        if (event.eventTime - twoFingerDownMs < 260L) {
                            sendMouseClick(MouseBtn.RIGHT)
                        }
                    }
                    val liftedIdx = event.actionIndex.coerceIn(0, 1)
                    val remIdx = if (liftedIdx == 0) 1 else 0
                    val rem = pointers[remIdx]
                    primaryPointerId = rem.id
                    primaryDownX = rem.x
                    primaryDownY = rem.y
                    primaryLastX = rem.x
                    primaryLastY = rem.y
                    primaryMoved = true
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (doubleTapDragging || leftButtonDown) {
                    doubleTapDragging = false
                    leftButtonDown = false
                    dispatchInputItems(listOf(BinaryInputItem.MouseButton(MouseBtn.LEFT, false)), reliable = true)
                } else if (canControl && !primaryMoved && !twoFingerScrollMoved && !twoFingerPinched && !threeFingerTriggered && !isGame) {
                    val now = event.eventTime
                    if (now - primaryDownMs < 240L) {
                        sendMouseClick(MouseBtn.LEFT)
                        lastTapUpMs = now
                    }
                }
                primaryPointerId = -1
                twoFingerScrollMoved = false
                twoFingerPinched = false
                threeFingerTriggered = false
                twoFingerScrollAccX = 0f
                twoFingerScrollAccY = 0f
                touchRelRemX = 0f
                touchRelRemY = 0f
            }
        }
        return true
    }

    private fun extractPointers(event: MotionEvent): List<TouchPointerPoint> {
        val count = event.pointerCount
        val list = ArrayList<TouchPointerPoint>(count)
        for (i in 0 until count) {
            list.add(TouchPointerPoint(event.getPointerId(i), event.getX(i), event.getY(i)))
        }
        return list
    }

    private fun beginTwoFingerTransform(p0: TouchPointerPoint, p1: TouchPointerPoint, eventTimeMs: Long) {
        twoFingerStartDist = hypot(p0.x - p1.x, p0.y - p1.y)
        twoFingerStartZoom = zoom
        twoFingerStartPanX = panX
        twoFingerStartPanY = panY
        twoFingerStartMidX = (p0.x + p1.x) * 0.5f
        twoFingerStartMidY = (p0.y + p1.y) * 0.5f
        twoFingerLastMidX = twoFingerStartMidX
        twoFingerLastMidY = twoFingerStartMidY
        twoFingerScrollMoved = false
        twoFingerPinched = false
        twoFingerDownMs = eventTimeMs
    }

    private fun updateTwoFingerZoomAndPan(p0: TouchPointerPoint, p1: TouchPointerPoint) {
        val midX = (p0.x + p1.x) * 0.5f
        val midY = (p0.y + p1.y) * 0.5f
        val dist = hypot(p0.x - p1.x, p0.y - p1.y)
        if (twoFingerStartDist > 10f && dist > 10f) {
            // Compute target zoom strictly relative to fixed gesture-start baseline (breaks 1.0x deadlock).
            val rawZoom = (twoFingerStartZoom * (dist / twoFingerStartDist)).coerceIn(1f, 5f)
            val newZoom = if (rawZoom <= 1.02f) 1f else rawZoom
            val ratio = newZoom / twoFingerStartZoom.coerceAtLeast(1f)
            val cx = viewWidth * 0.5f
            val cy = viewHeight * 0.5f
            panX = ((twoFingerStartPanX + cx - twoFingerStartMidX) * ratio - cx + twoFingerStartMidX) +
                (midX - twoFingerStartMidX)
            panY = ((twoFingerStartPanY + cy - twoFingerStartMidY) * ratio - cy + twoFingerStartMidY) +
                (midY - twoFingerStartMidY)
            zoom = newZoom
            clampPan()
            twoFingerLastMidX = midX
            twoFingerLastMidY = midY
            onTransformChanged(zoom, panX, panY)
        }
    }

    private fun clampPan() {
        if (zoom <= 1.01f) {
            zoom = 1f
            panX = 0f
            panY = 0f
            return
        }
        val base = RenderedVideoViewport.computeBaseRect(viewWidth, viewHeight, videoWidth, videoHeight, aspectMode)
        val drawW = (base[2] - base[0]).coerceAtLeast(1f)
        val drawH = (base[3] - base[1]).coerceAtLeast(1f)
        val maxX = ((drawW * zoom - viewWidth) * 0.5f).coerceAtLeast(0f)
        val maxY = ((drawH * zoom - viewHeight) * 0.5f).coerceAtLeast(0f)
        panX = panX.coerceIn(-maxX, maxX)
        panY = panY.coerceIn(-maxY, maxY)
    }

    private fun beginThreeFingerSwipe(pointers: List<TouchPointerPoint>) {
        if (pointers.size < 3) return
        threeFingerStartY = (pointers[0].y + pointers[1].y + pointers[2].y) / 3f
        threeFingerTriggered = false
    }

    private fun updateThreeFingerSwipe(pointers: List<TouchPointerPoint>) {
        if (threeFingerTriggered || pointers.size < 3) return
        val y = (pointers[0].y + pointers[1].y + pointers[2].y) / 3f
        if (threeFingerStartY - y > 68f) {
            threeFingerTriggered = true
            onToggleKeyboard()
        }
    }

    private fun handleGamepadKey(event: KeyEvent): Boolean {
        val isDown = event.action == KeyEvent.ACTION_DOWN
        val isUp = event.action == KeyEvent.ACTION_UP
        if (!isDown && !isUp) return false
        return handleGamepadKeyStep(event.keyCode, isDown)
    }

    fun handleGamepadKeyStep(keyCode: Int, isDown: Boolean): Boolean {
        // Handle L2/R2 trigger digital buttons BEFORE bitmask lookup so they are never truncated!
        if (keyCode == KeyEvent.KEYCODE_BUTTON_L2) {
            if (!canControl && isDown) return false
            padLt = if (isDown) 255 else 0
            sendGamepadState()
            return true
        }
        if (keyCode == KeyEvent.KEYCODE_BUTTON_R2) {
            if (!canControl && isDown) return false
            padRt = if (isDown) 255 else 0
            sendGamepadState()
            return true
        }

        val bit = when (keyCode) {
            KeyEvent.KEYCODE_BUTTON_A -> GamepadBits.A
            KeyEvent.KEYCODE_BUTTON_B -> GamepadBits.B
            KeyEvent.KEYCODE_BUTTON_X -> GamepadBits.X
            KeyEvent.KEYCODE_BUTTON_Y -> GamepadBits.Y
            KeyEvent.KEYCODE_BUTTON_L1 -> GamepadBits.LB
            KeyEvent.KEYCODE_BUTTON_R1 -> GamepadBits.RB
            KeyEvent.KEYCODE_BUTTON_SELECT -> GamepadBits.BACK
            KeyEvent.KEYCODE_BUTTON_START -> GamepadBits.START
            KeyEvent.KEYCODE_BUTTON_THUMBL -> GamepadBits.L_THUMB
            KeyEvent.KEYCODE_BUTTON_THUMBR -> GamepadBits.R_THUMB
            KeyEvent.KEYCODE_BUTTON_MODE -> GamepadBits.GUIDE
            KeyEvent.KEYCODE_DPAD_UP -> GamepadBits.DPAD_UP
            KeyEvent.KEYCODE_DPAD_DOWN -> GamepadBits.DPAD_DOWN
            KeyEvent.KEYCODE_DPAD_LEFT -> GamepadBits.DPAD_LEFT
            KeyEvent.KEYCODE_DPAD_RIGHT -> GamepadBits.DPAD_RIGHT
            else -> 0
        }
        if (bit == 0) return false
        if (!canControl && isDown) return false

        padButtons = if (isDown) {
            padButtons or bit
        } else {
            padButtons and bit.inv()
        }

        // L1 + R1 + START chord opens Control Center Overlay
        val chordMask = GamepadBits.LB or GamepadBits.RB or GamepadBits.START
        val chord = (padButtons and chordMask) == chordMask
        if (chord && !chordTriggered) {
            chordTriggered = true
            padButtons = padButtons and chordMask.inv()
            sendGamepadState()
            onToggleControlCenter()
            return true
        } else if (!chord) {
            chordTriggered = false
        }

        sendGamepadState()
        return true
    }

    private fun handleGamepadMotion(event: MotionEvent): Boolean {
        if (!canControl) return false
        padLx = GamepadAxisMapper.mapStickAxis(event.getAxisValue(MotionEvent.AXIS_X))
        padLy = GamepadAxisMapper.mapStickAxis(event.getAxisValue(MotionEvent.AXIS_Y), invertY = true)
        padRx = GamepadAxisMapper.mapStickAxis(event.getAxisValue(MotionEvent.AXIS_Z))
        padRy = GamepadAxisMapper.mapStickAxis(event.getAxisValue(MotionEvent.AXIS_RZ), invertY = true)

        val lTrig = maxOf(
            event.getAxisValue(MotionEvent.AXIS_LTRIGGER),
            event.getAxisValue(MotionEvent.AXIS_BRAKE),
        )
        val rTrig = maxOf(
            event.getAxisValue(MotionEvent.AXIS_RTRIGGER),
            event.getAxisValue(MotionEvent.AXIS_GAS),
        )
        padLt = GamepadAxisMapper.mapTriggerAxis(lTrig)
        padRt = GamepadAxisMapper.mapTriggerAxis(rTrig)

        val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
        val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
        val dpadMask = GamepadBits.DPAD_LEFT or GamepadBits.DPAD_RIGHT or
            GamepadBits.DPAD_UP or GamepadBits.DPAD_DOWN
        var hatBits = 0
        if (hatX < -0.5f) hatBits = hatBits or GamepadBits.DPAD_LEFT
        if (hatX > 0.5f) hatBits = hatBits or GamepadBits.DPAD_RIGHT
        if (hatY < -0.5f) hatBits = hatBits or GamepadBits.DPAD_UP
        if (hatY > 0.5f) hatBits = hatBits or GamepadBits.DPAD_DOWN
        padButtons = (padButtons and dpadMask.inv()) or hatBits

        sendGamepadState()
        return true
    }

    private fun sendGamepadState() {
        val neutral = padButtons == 0 && padLt == 0 && padRt == 0 &&
            padLx == 0 && padLy == 0 && padRx == 0 && padRy == 0
        if (neutral && lastGamepadNeutralSent) return
        val tuple = intArrayOf(padButtons, padLt, padRt, padLx, padLy, padRx, padRy)
        val prev = lastGamepadTuple
        if (prev != null && prev.contentEquals(tuple)) return
        lastGamepadTuple = tuple
        lastGamepadNeutralSent = neutral
        sendBinaryInput(
            InputBinaryCodec.encodeBatch(
                listOf(BinaryInputItem.GamepadState(padButtons, padLt, padRt, padLx, padLy, padRx, padRy)),
            ),
        )
    }

    private fun dispatchInputItems(items: List<BinaryInputItem>, reliable: Boolean = false) {
        if (items.isEmpty()) return
        sendBinaryInput(InputBinaryCodec.encodeBatch(items))
        if (reliable) {
            sendReliableInput?.invoke(items)
        }
    }

    private fun toNormalized(x: Float, y: Float): Pair<Int, Int> =
        TouchCoordinateMath.screenToNormalized(
            x,
            y,
            viewWidth,
            viewHeight,
            videoWidth,
            videoHeight,
            aspectMode,
            zoom,
            panX,
            panY,
        )

    private fun buttonCodeFromEvent(actionButton: Int): Int? = when (actionButton) {
        MotionEvent.BUTTON_PRIMARY -> MouseBtn.LEFT
        MotionEvent.BUTTON_SECONDARY -> MouseBtn.RIGHT
        MotionEvent.BUTTON_TERTIARY -> MouseBtn.MIDDLE
        MotionEvent.BUTTON_BACK -> MouseBtn.BACK
        MotionEvent.BUTTON_FORWARD -> MouseBtn.FORWARD
        else -> null
    }

    private fun buttonCodeFromState(state: Int): Int? = when {
        (state and MotionEvent.BUTTON_SECONDARY) != 0 -> MouseBtn.RIGHT
        (state and MotionEvent.BUTTON_TERTIARY) != 0 -> MouseBtn.MIDDLE
        (state and MotionEvent.BUTTON_PRIMARY) != 0 -> MouseBtn.LEFT
        else -> null
    }
}
