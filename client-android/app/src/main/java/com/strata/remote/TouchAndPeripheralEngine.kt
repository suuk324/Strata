package com.strata.remote

import android.os.Build
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.pow
import kotlin.math.roundToInt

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
        val cx = viewWidth * 0.5f
        val cy = viewHeight * 0.5f
        val z = zoom.coerceIn(1f, 5f)
        val unzoomedX = (screenX - cx - panX) / z + cx
        val unzoomedY = (screenY - cy - panY) / z + cy

        val rect = fitAspectRect(viewWidth, viewHeight, videoWidth, videoHeight, aspectMode)
        val rw = (rect[2] - rect[0]).coerceAtLeast(1f)
        val rh = (rect[3] - rect[1]).coerceAtLeast(1f)
        val nx = (((unzoomedX - rect[0]) / rw).coerceIn(0f, 1f) * 65535f).roundToInt()
        val ny = (((unzoomedY - rect[1]) / rh).coerceIn(0f, 1f) * 65535f).roundToInt()
        return nx.coerceIn(0, 65535) to ny.coerceIn(0, 65535)
    }

    fun applyTrackpadAccel(dx: Float, dy: Float, baseSensitivity: Float = 1.25f): Pair<Int, Int> {
        val dist = hypot(dx, dy)
        val gain = when {
            dist < 2f -> 0.85f
            dist < 10f -> 1.15f
            else -> (1.15f + ((dist - 10f) * 0.04f)).coerceAtMost(2.6f)
        } * baseSensitivity
        val sx = (dx * gain).roundToInt().coerceIn(-32000, 32000)
        val sy = (dy * gain).roundToInt().coerceIn(-32000, 32000)
        return sx to sy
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

class TouchAndPeripheralController(
    private val sendBinaryInput: (ByteArray) -> Unit,
    private val onToggleKeyboard: () -> Unit,
    private val onToggleControlCenter: () -> Unit,
    private val onTransformChanged: (zoom: Float, panX: Float, panY: Float) -> Unit,
) {
    @Volatile
    var touchMode: TouchControlMode = TouchControlMode.TRACKPAD

    @Volatile
    var aspectMode: AspectScaleMode = AspectScaleMode.FIT

    @Volatile
    var pinchZoomEnabled: Boolean = true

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
    private var twoFingerLastMidX = 0f
    private var twoFingerLastMidY = 0f
    private var twoFingerScrollMoved = false
    private var twoFingerDownMs = 0L
    private var twoFingerScrollAccX = 0f
    private var twoFingerScrollAccY = 0f

    private var threeFingerStartY = 0f
    private var threeFingerTriggered = false

    private var activeMultiPointers = 0

    // Hardware gamepad state
    private var padButtons = 0
    private var padLt = 0
    private var padRt = 0
    private var padLx = 0
    private var padLy = 0
    private var padRx = 0
    private var padRy = 0
    private var chordTriggered = false

    fun resetZoomAndPan() {
        zoom = 1f
        panX = 0f
        panY = 0f
        onTransformChanged(zoom, panX, panY)
    }

    fun attachPointerCaptureIfNeeded(view: View) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && touchMode == TouchControlMode.GAME_MOUSE) {
            if (view.hasWindowFocus()) {
                runCatching { view.requestPointerCapture() }
            }
        }
    }

    fun releasePointerCapture(view: View) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && view.hasPointerCapture()) {
            runCatching { view.releasePointerCapture() }
        }
    }

    fun onCapturedPointer(event: MotionEvent): Boolean {
        val action = event.actionMasked
        val dx = event.getAxisValue(MotionEvent.AXIS_RELATIVE_X)
            .let { if (it == 0f) event.x else it }
        val dy = event.getAxisValue(MotionEvent.AXIS_RELATIVE_Y)
            .let { if (it == 0f) event.y else it }
        val items = mutableListOf<BinaryInputItem>()
        if (abs(dx) > 0.01f || abs(dy) > 0.01f) {
            items.add(
                BinaryInputItem.MouseMoveRel(
                    (dx * gameMouseSensitivity).roundToInt(),
                    (dy * gameMouseSensitivity).roundToInt(),
                ),
            )
        }
        when (action) {
            MotionEvent.ACTION_BUTTON_PRESS ->
                buttonCodeFromEvent(event.actionButton)?.let { items.add(BinaryInputItem.MouseButton(it, true)) }
            MotionEvent.ACTION_BUTTON_RELEASE ->
                buttonCodeFromEvent(event.actionButton)?.let { items.add(BinaryInputItem.MouseButton(it, false)) }
            MotionEvent.ACTION_SCROLL -> {
                val vy = (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f).roundToInt()
                val hx = (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f).roundToInt()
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

        val items = mutableListOf<BinaryInputItem>()
        if (down && event.repeatCount == 0) {
            items.add(BinaryInputItem.LockStateSync(event.isCapsLockOn, event.isNumLockOn))
        }

        val mapped = WindowsVkMap.lookup(event.keyCode)
        if (mapped != null) {
            items.add(BinaryInputItem.Key(mapped.vk, mapped.scan, down, mapped.extended))
            sendBinaryInput(InputBinaryCodec.encodeBatch(items))
            return true
        }
        if (down && event.unicodeChar != 0) {
            val ch = event.unicodeChar.toChar().toString()
            items.add(BinaryInputItem.UnicodeText(ch))
            sendBinaryInput(InputBinaryCodec.encodeBatch(items))
            return true
        }
        return false
    }

    fun sendVirtualKeyTap(vk: Int, scan: Int, extended: Boolean = false) {
        val batch = InputBinaryCodec.encodeBatch(
            listOf(
                BinaryInputItem.Key(vk, scan, true, extended),
                BinaryInputItem.Key(vk, scan, false, extended),
            ),
        )
        sendBinaryInput(batch)
    }

    fun sendVirtualKeyState(vk: Int, scan: Int, down: Boolean, extended: Boolean = false) {
        sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.Key(vk, scan, down, extended))))
    }

    fun sendUnicodeText(text: String) {
        if (text.isEmpty()) return
        sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.UnicodeText(text))))
    }

    fun sendMouseButton(button: Int, down: Boolean) {
        sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseButton(button, down))))
    }

    fun sendMouseClick(button: Int) {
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
        if (dx == 0 && dy == 0) return
        sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseMoveRel(dx, dy))))
    }

    fun sendMouseWheel(dx: Int, dy: Int) {
        if (dx == 0 && dy == 0) return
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
        sendBinaryInput(
            InputBinaryCodec.encodeBatch(
                listOf(BinaryInputItem.GamepadState(buttons, lt, rt, lx, ly, rx, ry)),
            ),
        )
    }

    private fun handleMouseGenericMotion(event: MotionEvent): Boolean {
        val items = mutableListOf<BinaryInputItem>()
        when (event.actionMasked) {
            MotionEvent.ACTION_HOVER_MOVE, MotionEvent.ACTION_MOVE -> {
                val (nx, ny) = toNormalized(event.x, event.y)
                items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
            }
            MotionEvent.ACTION_SCROLL -> {
                val vy = (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f).roundToInt()
                val hx = (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f).roundToInt()
                if (vy != 0 || hx != 0) items.add(BinaryInputItem.MouseWheel(hx, vy))
            }
            MotionEvent.ACTION_BUTTON_PRESS -> {
                val (nx, ny) = toNormalized(event.x, event.y)
                items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
                buttonCodeFromEvent(event.actionButton)?.let { items.add(BinaryInputItem.MouseButton(it, true)) }
            }
            MotionEvent.ACTION_BUTTON_RELEASE -> {
                buttonCodeFromEvent(event.actionButton)?.let { items.add(BinaryInputItem.MouseButton(it, false)) }
            }
        }
        if (items.isNotEmpty()) {
            sendBinaryInput(InputBinaryCodec.encodeBatch(items))
            return true
        }
        return false
    }

    private fun handleExternalMouseTouch(event: MotionEvent): Boolean {
        val items = mutableListOf<BinaryInputItem>()
        val (nx, ny) = toNormalized(event.x, event.y)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
                val btn = buttonCodeFromState(event.buttonState) ?: MouseBtn.LEFT
                items.add(BinaryInputItem.MouseButton(btn, true))
            }
            MotionEvent.ACTION_MOVE -> items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                items.add(BinaryInputItem.MouseMoveAbs(nx, ny))
                items.add(BinaryInputItem.MouseButton(MouseBtn.LEFT, false))
            }
        }
        if (items.isNotEmpty()) sendBinaryInput(InputBinaryCodec.encodeBatch(items))
        return true
    }

    private fun handleStylusEvent(event: MotionEvent): Boolean {
        val (nx, ny) = toNormalized(event.x, event.y)
        val phase = when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> TouchPhase.DOWN
            MotionEvent.ACTION_UP -> TouchPhase.UP
            MotionEvent.ACTION_CANCEL -> TouchPhase.CANCEL
            else -> TouchPhase.MOVE
        }
        val pressure = (event.pressure.coerceIn(0f, 1f) * 65535f).roundToInt()
        val tiltRad = event.getAxisValue(MotionEvent.AXIS_TILT)
        val orient = event.getAxisValue(MotionEvent.AXIS_ORIENTATION)
        val deg = Math.toDegrees(tiltRad.toDouble()).toFloat().coerceIn(-90f, 90f)
        val tx = (deg * kotlin.math.sin(orient)).roundToInt().coerceIn(-90, 90)
        val ty = (deg * kotlin.math.cos(orient)).roundToInt().coerceIn(-90, 90)
        var buttons = 0
        if ((event.buttonState and MotionEvent.BUTTON_STYLUS_PRIMARY) != 0) buttons = buttons or 1
        if ((event.buttonState and MotionEvent.BUTTON_STYLUS_SECONDARY) != 0) buttons = buttons or 2
        if (event.getToolType(0) == MotionEvent.TOOL_TYPE_ERASER) buttons = buttons or 4
        sendBinaryInput(
            InputBinaryCodec.encodeBatch(
                listOf(BinaryInputItem.PenContact(phase, nx, ny, pressure, tx, ty, buttons)),
            ),
        )
        return true
    }

    private fun handleDirectTouch(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                primaryPointerId = event.getPointerId(0)
                primaryDownX = event.x
                primaryDownY = event.y
                primaryLastX = event.x
                primaryLastY = event.y
                primaryMoved = false
                primaryDownMs = SystemClock.uptimeMillis()
                val (nx, ny) = toNormalized(event.x, event.y)
                leftButtonDown = true
                sendBinaryInput(
                    InputBinaryCodec.encodeBatch(
                        listOf(
                            BinaryInputItem.MouseMoveAbs(nx, ny),
                            BinaryInputItem.MouseButton(MouseBtn.LEFT, true),
                        ),
                    ),
                )
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                if (leftButtonDown) {
                    leftButtonDown = false
                    sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseButton(MouseBtn.LEFT, false))))
                }
                if (event.pointerCount == 2) {
                    beginTwoFingerTransform(event)
                } else if (event.pointerCount == 3) {
                    beginThreeFingerSwipe(event)
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount == 1 && !twoFingerScrollMoved) {
                    val idx = event.findPointerIndex(primaryPointerId).takeIf { it >= 0 } ?: 0
                    val x = event.getX(idx)
                    val y = event.getY(idx)
                    val (nx, ny) = toNormalized(x, y)
                    sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseMoveAbs(nx, ny))))
                    primaryLastX = x
                    primaryLastY = y
                } else if (event.pointerCount == 2 && pinchZoomEnabled) {
                    updateTwoFingerZoomAndPan(event)
                } else if (event.pointerCount >= 3) {
                    updateThreeFingerSwipe(event)
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (leftButtonDown) {
                    leftButtonDown = false
                    val (nx, ny) = toNormalized(event.x, event.y)
                    sendBinaryInput(
                        InputBinaryCodec.encodeBatch(
                            listOf(
                                BinaryInputItem.MouseMoveAbs(nx, ny),
                                BinaryInputItem.MouseButton(MouseBtn.LEFT, false),
                            ),
                        ),
                    )
                }
                twoFingerScrollMoved = false
                threeFingerTriggered = false
            }
        }
        return true
    }

    private fun handleMultiTouchTablet(event: MotionEvent): Boolean {
        val items = mutableListOf<BinaryInputItem>()
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val idx = event.actionIndex
                val (nx, ny) = toNormalized(event.getX(idx), event.getY(idx))
                items.add(BinaryInputItem.TouchContact(event.getPointerId(idx).toLong() + 1L, TouchPhase.DOWN, nx, ny))
                activeMultiPointers = event.pointerCount
            }
            MotionEvent.ACTION_MOVE -> {
                val count = event.pointerCount.coerceAtMost(10)
                for (i in 0 until count) {
                    val (nx, ny) = toNormalized(event.getX(i), event.getY(i))
                    items.add(BinaryInputItem.TouchContact(event.getPointerId(i).toLong() + 1L, TouchPhase.MOVE, nx, ny))
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                val idx = event.actionIndex
                val (nx, ny) = toNormalized(event.getX(idx), event.getY(idx))
                items.add(BinaryInputItem.TouchContact(event.getPointerId(idx).toLong() + 1L, TouchPhase.UP, nx, ny))
            }
            MotionEvent.ACTION_CANCEL -> {
                val count = event.pointerCount.coerceAtMost(10)
                for (i in 0 until count) {
                    val (nx, ny) = toNormalized(event.getX(i), event.getY(i))
                    items.add(BinaryInputItem.TouchContact(event.getPointerId(i).toLong() + 1L, TouchPhase.CANCEL, nx, ny))
                }
            }
        }
        if (items.isNotEmpty()) sendBinaryInput(InputBinaryCodec.encodeBatch(items))
        return true
    }

    private fun handleTrackpadOrGame(event: MotionEvent): Boolean {
        val isGame = touchMode == TouchControlMode.GAME_MOUSE
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                primaryPointerId = event.getPointerId(0)
                primaryDownX = event.x
                primaryDownY = event.y
                primaryLastX = event.x
                primaryLastY = event.y
                primaryMoved = false
                primaryDownMs = SystemClock.uptimeMillis()
                val now = primaryDownMs
                if (!isGame && (now - lastTapUpMs) <= 240L) {
                    doubleTapDragging = true
                    leftButtonDown = true
                    sendBinaryInput(InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.MouseButton(MouseBtn.LEFT, true))))
                }
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                if (event.pointerCount == 2) {
                    beginTwoFingerTransform(event)
                } else if (event.pointerCount == 3) {
                    beginThreeFingerSwipe(event)
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount == 1) {
                    val idx = event.findPointerIndex(primaryPointerId).takeIf { it >= 0 } ?: 0
                    val x = event.getX(idx)
                    val y = event.getY(idx)
                    val dx = x - primaryLastX
                    val dy = y - primaryLastY
                    primaryLastX = x
                    primaryLastY = y
                    if (hypot(x - primaryDownX, y - primaryDownY) > 10f) {
                        primaryMoved = true
                    }
                    if (isGame) {
                        val rdx = (dx * gameMouseSensitivity).roundToInt()
                        val rdy = (dy * gameMouseSensitivity).roundToInt()
                        if (rdx != 0 || rdy != 0) sendMouseRel(rdx, rdy)
                    } else {
                        val (adx, ady) = TouchCoordinateMath.applyTrackpadAccel(dx, dy, trackpadSensitivity)
                        if (adx != 0 || ady != 0) sendMouseRel(adx, ady)
                    }
                } else if (event.pointerCount == 2) {
                    val midX = (event.getX(0) + event.getX(1)) * 0.5f
                    val midY = (event.getY(0) + event.getY(1)) * 0.5f
                    val dist = hypot(event.getX(0) - event.getX(1), event.getY(0) - event.getY(1))
                    if (pinchZoomEnabled && twoFingerStartDist > 10f && abs(dist - twoFingerStartDist) > 28f) {
                        twoFingerScrollMoved = true
                        updateTwoFingerZoomAndPan(event)
                    } else {
                        val dx = midX - twoFingerLastMidX
                        val dy = midY - twoFingerLastMidY
                        twoFingerLastMidX = midX
                        twoFingerLastMidY = midY
                        if (hypot(dx, dy) > 2f) twoFingerScrollMoved = true
                        twoFingerScrollAccY += dy * 3.5f
                        twoFingerScrollAccX += dx * 3.5f
                        val wheelY = twoFingerScrollAccY.toInt()
                        val wheelX = twoFingerScrollAccX.toInt()
                        if (abs(wheelY) >= 12 || abs(wheelX) >= 12) {
                            twoFingerScrollAccY -= wheelY
                            twoFingerScrollAccX -= wheelX
                            sendMouseWheel(-wheelX, wheelY)
                        }
                    }
                } else if (event.pointerCount >= 3) {
                    updateThreeFingerSwipe(event)
                }
            }
            MotionEvent.ACTION_POINTER_UP -> {
                if (event.pointerCount == 2 && !twoFingerScrollMoved && !isGame) {
                    if (SystemClock.uptimeMillis() - twoFingerDownMs < 260L) {
                        sendMouseClick(MouseBtn.RIGHT)
                    }
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (doubleTapDragging || leftButtonDown) {
                    doubleTapDragging = false
                    leftButtonDown = false
                    sendMouseButton(MouseBtn.LEFT, false)
                } else if (!primaryMoved && !twoFingerScrollMoved && !threeFingerTriggered && !isGame) {
                    val now = SystemClock.uptimeMillis()
                    if (now - primaryDownMs < 240L) {
                        sendMouseClick(MouseBtn.LEFT)
                        lastTapUpMs = now
                    }
                }
                twoFingerScrollMoved = false
                threeFingerTriggered = false
                twoFingerScrollAccX = 0f
                twoFingerScrollAccY = 0f
            }
        }
        return true
    }

    private fun beginTwoFingerTransform(event: MotionEvent) {
        twoFingerStartDist = hypot(event.getX(0) - event.getX(1), event.getY(0) - event.getY(1))
        twoFingerLastMidX = (event.getX(0) + event.getX(1)) * 0.5f
        twoFingerLastMidY = (event.getY(0) + event.getY(1)) * 0.5f
        twoFingerScrollMoved = false
        twoFingerDownMs = SystemClock.uptimeMillis()
    }

    private fun updateTwoFingerZoomAndPan(event: MotionEvent) {
        val midX = (event.getX(0) + event.getX(1)) * 0.5f
        val midY = (event.getY(0) + event.getY(1)) * 0.5f
        val dist = hypot(event.getX(0) - event.getX(1), event.getY(0) - event.getY(1))
        if (twoFingerStartDist > 10f && dist > 10f) {
            val scaleFactor = dist / twoFingerStartDist
            val newZoom = (zoom * scaleFactor).coerceIn(1f, 5f)
            val ratio = newZoom / zoom
            val cx = viewWidth * 0.5f
            val cy = viewHeight * 0.5f
            panX = ((panX + cx - midX) * ratio - cx + midX) + (midX - twoFingerLastMidX)
            panY = ((panY + cy - midY) * ratio - cy + midY) + (midY - twoFingerLastMidY)
            zoom = newZoom
            clampPan()
            twoFingerStartDist = dist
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
        val maxX = viewWidth * (zoom - 1f) * 0.5f
        val maxY = viewHeight * (zoom - 1f) * 0.5f
        panX = panX.coerceIn(-maxX, maxX)
        panY = panY.coerceIn(-maxY, maxY)
    }

    private fun beginThreeFingerSwipe(event: MotionEvent) {
        threeFingerStartY = (event.getY(0) + event.getY(1) + event.getY(2)) / 3f
        threeFingerTriggered = false
    }

    private fun updateThreeFingerSwipe(event: MotionEvent) {
        if (threeFingerTriggered || event.pointerCount < 3) return
        val y = (event.getY(0) + event.getY(1) + event.getY(2)) / 3f
        if (threeFingerStartY - y > 68f) {
            threeFingerTriggered = true
            onToggleKeyboard()
        }
    }

    private fun handleGamepadKey(event: KeyEvent): Boolean {
        val bit = when (event.keyCode) {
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
        padButtons = if (event.action == KeyEvent.ACTION_DOWN) {
            padButtons or bit
        } else {
            padButtons and bit.inv()
        }

        // L1 + R1 + START chord opens Control Center Overlay
        val chord = (padButtons and (GamepadBits.LB or GamepadBits.RB or GamepadBits.START)) ==
            (GamepadBits.LB or GamepadBits.RB or GamepadBits.START)
        if (chord && !chordTriggered) {
            chordTriggered = true
            onToggleControlCenter()
        } else if (!chord) {
            chordTriggered = false
        }

        if (event.keyCode == KeyEvent.KEYCODE_BUTTON_L2) {
            padLt = if (event.action == KeyEvent.ACTION_DOWN) 255 else 0
        } else if (event.keyCode == KeyEvent.KEYCODE_BUTTON_R2) {
            padRt = if (event.action == KeyEvent.ACTION_DOWN) 255 else 0
        }

        sendGamepadState()
        return true
    }

    private fun handleGamepadMotion(event: MotionEvent): Boolean {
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
        sendBinaryInput(
            InputBinaryCodec.encodeBatch(
                listOf(BinaryInputItem.GamepadState(padButtons, padLt, padRt, padLx, padLy, padRx, padRy)),
            ),
        )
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
