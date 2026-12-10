package com.strata.remote

import android.content.Context
import android.graphics.Rect
import android.os.Build
import android.text.Editable
import android.text.InputType
import android.text.SpannableStringBuilder
import android.view.KeyEvent
import android.view.View
import android.view.WindowInsets
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.viewinterop.AndroidView

enum class ImeStickyModifier(val vk: Int, val scan: Int, val extended: Boolean) {
    CTRL(0xA2, 0x1D, false),
    ALT(0xA4, 0x38, false),
    SHIFT(0xA0, 0x2A, false),
    WIN(0x5B, 0x5B, true),
}

/**
 * Pure Kotlin IME commit/shortcut dispatcher aligned with iOS `NativeKeyboardBridge.swift`.
 * Separates composing state from final committed text so Chinese Pinyin / Wubi / Handwriting /
 * Voice IMEs stream zero-latency UTF-8 text via reliable `UnicodeText`, while single ASCII chars
 * combined with armed sticky modifiers emit real Windows hardware key combos.
 */
internal class ImeCommitDispatcher(
    private val sendReliableInput: (List<BinaryInputItem>) -> Unit,
) {
    private var stickyCtrl = false
    private var stickyAlt = false
    private var stickyShift = false
    private var stickyWin = false

    fun isStickyActive(mod: ImeStickyModifier): Boolean = when (mod) {
        ImeStickyModifier.CTRL -> stickyCtrl
        ImeStickyModifier.ALT -> stickyAlt
        ImeStickyModifier.SHIFT -> stickyShift
        ImeStickyModifier.WIN -> stickyWin
    }

    fun toggleSticky(mod: ImeStickyModifier): Boolean {
        val next = when (mod) {
            ImeStickyModifier.CTRL -> { stickyCtrl = !stickyCtrl; stickyCtrl }
            ImeStickyModifier.ALT -> { stickyAlt = !stickyAlt; stickyAlt }
            ImeStickyModifier.SHIFT -> { stickyShift = !stickyShift; stickyShift }
            ImeStickyModifier.WIN -> { stickyWin = !stickyWin; stickyWin }
        }
        sendReliableInput(listOf(BinaryInputItem.Key(mod.vk, mod.scan, next, mod.extended)))
        return next
    }

    fun releaseAllStickyModifiers() {
        val releases = takeStickyReleases()
        if (releases.isNotEmpty()) {
            sendReliableInput(releases)
        }
    }

    fun dispatchHardwareKeyTap(vk: Int, scan: Int, extended: Boolean = false) {
        sendReliableInput(
            listOf(
                BinaryInputItem.Key(vk, scan, true, extended),
                BinaryInputItem.Key(vk, scan, false, extended),
            ),
        )
        releaseStickyAfterComboIfNeeded()
    }

    fun dispatchCommittedText(rawText: String) {
        if (rawText.isEmpty()) return
        if (rawText == "\n") {
            dispatchHardwareKeyTap(0x0D, 0x1C, extended = false)
            return
        }
        if (rawText == "\t") {
            dispatchHardwareKeyTap(0x09, 0x0F, extended = false)
            return
        }

        if ((stickyCtrl || stickyAlt || stickyShift || stickyWin) && rawText.length == 1) {
            val ch = rawText[0].lowercaseChar()
            val mapped = asciiKeyMap[ch]
            if (mapped != null) {
                dispatchHardwareKeyTap(mapped.vk, mapped.scan, mapped.extended)
                return
            }
        }

        releaseAllStickyModifiers()
        val normalized = rawText.replace("\r\n", "\n")
        val parts = normalized.split('\n')
        for ((index, part) in parts.withIndex()) {
            if (index > 0) {
                sendReliableInput(
                    listOf(
                        BinaryInputItem.Key(0x0D, 0x1C, true, false),
                        BinaryInputItem.Key(0x0D, 0x1C, false, false),
                    ),
                )
            }
            if (part.isNotEmpty()) {
                var off = 0
                while (off < part.length) {
                    val end = minOf(off + 64, part.length)
                    sendReliableInput(listOf(BinaryInputItem.UnicodeText(part.substring(off, end))))
                    off = end
                }
            }
        }
    }

    private fun releaseStickyAfterComboIfNeeded() {
        if (stickyCtrl || stickyAlt || stickyShift || stickyWin) {
            releaseAllStickyModifiers()
        }
    }

    private fun takeStickyReleases(): List<BinaryInputItem> {
        val list = mutableListOf<BinaryInputItem>()
        if (stickyCtrl) {
            stickyCtrl = false
            list.add(BinaryInputItem.Key(ImeStickyModifier.CTRL.vk, ImeStickyModifier.CTRL.scan, false, ImeStickyModifier.CTRL.extended))
        }
        if (stickyAlt) {
            stickyAlt = false
            list.add(BinaryInputItem.Key(ImeStickyModifier.ALT.vk, ImeStickyModifier.ALT.scan, false, ImeStickyModifier.ALT.extended))
        }
        if (stickyShift) {
            stickyShift = false
            list.add(BinaryInputItem.Key(ImeStickyModifier.SHIFT.vk, ImeStickyModifier.SHIFT.scan, false, ImeStickyModifier.SHIFT.extended))
        }
        if (stickyWin) {
            stickyWin = false
            list.add(BinaryInputItem.Key(ImeStickyModifier.WIN.vk, ImeStickyModifier.WIN.scan, false, ImeStickyModifier.WIN.extended))
        }
        return list
    }

    companion object {
        private val asciiKeyMap = mapOf(
            '1' to WinKeyMapping(0x31, 0x02),
            '2' to WinKeyMapping(0x32, 0x03),
            '3' to WinKeyMapping(0x33, 0x04),
            '4' to WinKeyMapping(0x34, 0x05),
            '5' to WinKeyMapping(0x35, 0x06),
            '6' to WinKeyMapping(0x36, 0x07),
            '7' to WinKeyMapping(0x37, 0x08),
            '8' to WinKeyMapping(0x38, 0x09),
            '9' to WinKeyMapping(0x39, 0x0A),
            '0' to WinKeyMapping(0x30, 0x0B),
            '-' to WinKeyMapping(0xBD, 0x0C),
            '=' to WinKeyMapping(0xBB, 0x0D),
            'q' to WinKeyMapping(0x51, 0x10),
            'w' to WinKeyMapping(0x57, 0x11),
            'e' to WinKeyMapping(0x45, 0x12),
            'r' to WinKeyMapping(0x52, 0x13),
            't' to WinKeyMapping(0x54, 0x14),
            'y' to WinKeyMapping(0x59, 0x15),
            'u' to WinKeyMapping(0x55, 0x16),
            'i' to WinKeyMapping(0x49, 0x17),
            'o' to WinKeyMapping(0x4F, 0x18),
            'p' to WinKeyMapping(0x50, 0x19),
            '[' to WinKeyMapping(0xDB, 0x1A),
            ']' to WinKeyMapping(0xDD, 0x1B),
            'a' to WinKeyMapping(0x41, 0x1E),
            's' to WinKeyMapping(0x53, 0x1F),
            'd' to WinKeyMapping(0x44, 0x20),
            'f' to WinKeyMapping(0x46, 0x21),
            'g' to WinKeyMapping(0x47, 0x22),
            'h' to WinKeyMapping(0x48, 0x23),
            'j' to WinKeyMapping(0x4A, 0x24),
            'k' to WinKeyMapping(0x4B, 0x25),
            'l' to WinKeyMapping(0x4C, 0x26),
            ';' to WinKeyMapping(0xBA, 0x27),
            '\'' to WinKeyMapping(0xDE, 0x28),
            '`' to WinKeyMapping(0xC0, 0x29),
            '\\' to WinKeyMapping(0xDC, 0x2B),
            'z' to WinKeyMapping(0x5A, 0x2C),
            'x' to WinKeyMapping(0x58, 0x2D),
            'c' to WinKeyMapping(0x43, 0x2E),
            'v' to WinKeyMapping(0x56, 0x2F),
            'b' to WinKeyMapping(0x42, 0x30),
            'n' to WinKeyMapping(0x4E, 0x31),
            'm' to WinKeyMapping(0x4D, 0x32),
            ',' to WinKeyMapping(0xBC, 0x33),
            '.' to WinKeyMapping(0xBE, 0x34),
            '/' to WinKeyMapping(0xBF, 0x35),
            ' ' to WinKeyMapping(0x20, 0x39),
        )
    }
}

/**
 * Hidden focusable [View] bridging the native Android system IME (Chinese Pinyin / Wubi /
 * Handwriting / Voice / English / Emoji) directly to Windows via reliable `UnicodeText` and
 * hardware `KeyEvent` forwarding (Backspace, Enter, Arrow keys, sticky modifier combos).
 */
class NativeImeBridgeView(context: Context) : View(context) {
    private val imm = context.getSystemService(InputMethodManager::class.java)
    private val editableBuffer = SpannableStringBuilder()
    private val visibleRect = Rect()
    private var imeActive = false
    private var lastReportedInsetPx = 0

    var sendReliableInput: ((List<BinaryInputItem>) -> Unit)? = null
    var onKeyboardInsetChanged: ((Int) -> Unit)? = null
    var onImeDismissed: (() -> Unit)? = null
    var onUnhandledKeyEvent: ((KeyEvent) -> Boolean)? = null

    private val dispatcher = ImeCommitDispatcher { items ->
        sendReliableInput?.invoke(items)
    }

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        alpha = 0f

        viewTreeObserver.addOnGlobalLayoutListener {
            reportKeyboardHeightIfChanged()
        }
    }

    override fun onCheckIsTextEditor(): Boolean = true

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_ACTION_NONE
        outAttrs.initialSelStart = 0
        outAttrs.initialSelEnd = 0
        return BridgeInputConnection(this)
    }

    fun setImeActive(active: Boolean) {
        if (imeActive == active) return
        imeActive = active
        if (active) {
            post {
                if (!imeActive) return@post
                requestFocus()
                imm?.restartInput(this)
                imm?.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
            }
        } else {
            dispatcher.releaseAllStickyModifiers()
            editableBuffer.clear()
            imm?.hideSoftInputFromWindow(windowToken, 0)
            clearFocus()
            if (lastReportedInsetPx != 0) {
                lastReportedInsetPx = 0
                onKeyboardInsetChanged?.invoke(0)
            }
        }
    }

    fun toggleStickyModifier(mod: ImeStickyModifier): Boolean = dispatcher.toggleSticky(mod)

    fun isStickyModifierActive(mod: ImeStickyModifier): Boolean = dispatcher.isStickyActive(mod)

    fun releaseAllStickyModifiers() = dispatcher.releaseAllStickyModifiers()

    fun sendHardwareKeyTap(vk: Int, scan: Int, extended: Boolean = false) =
        dispatcher.dispatchHardwareKeyTap(vk, scan, extended)

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (handleSoftOrHardwareNavKey(keyCode, isDown = true)) return true
        if (onUnhandledKeyEvent?.invoke(event) == true) return true
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean {
        if (handleSoftOrHardwareNavKey(keyCode, isDown = false)) return true
        if (onUnhandledKeyEvent?.invoke(event) == true) return true
        return super.onKeyUp(keyCode, event)
    }

    override fun onDetachedFromWindow() {
        dispatcher.releaseAllStickyModifiers()
        super.onDetachedFromWindow()
    }

    private fun handleSoftOrHardwareNavKey(keyCode: Int, isDown: Boolean): Boolean {
        if (!imeActive) return false
        if (keyCode == KeyEvent.KEYCODE_BACK && !isDown) {
            setImeActive(false)
            onImeDismissed?.invoke()
            return true
        }
        val mapped = when (keyCode) {
            KeyEvent.KEYCODE_DEL -> if (editableBuffer.isEmpty()) WinKeyMapping(0x08, 0x0E) else null
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> WinKeyMapping(0x0D, 0x1C)
            KeyEvent.KEYCODE_TAB -> WinKeyMapping(0x09, 0x0F)
            KeyEvent.KEYCODE_ESCAPE -> WinKeyMapping(0x1B, 0x01)
            KeyEvent.KEYCODE_DPAD_LEFT -> WinKeyMapping(0x25, 0x4B, extended = true)
            KeyEvent.KEYCODE_DPAD_UP -> WinKeyMapping(0x26, 0x48, extended = true)
            KeyEvent.KEYCODE_DPAD_RIGHT -> WinKeyMapping(0x27, 0x4D, extended = true)
            KeyEvent.KEYCODE_DPAD_DOWN -> WinKeyMapping(0x28, 0x50, extended = true)
            KeyEvent.KEYCODE_FORWARD_DEL -> WinKeyMapping(0x2E, 0x53, extended = true)
            else -> null
        } ?: return false

        sendReliableInput?.invoke(
            listOf(BinaryInputItem.Key(mapped.vk, mapped.scan, isDown, mapped.extended)),
        )
        if (!isDown) {
            dispatcher.releaseAllStickyModifiers()
        }
        return true
    }

    private fun reportKeyboardHeightIfChanged() {
        val root = rootView ?: return
        val insetPx = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val wi = root.rootWindowInsets ?: return
            val imeVisible = wi.isVisible(WindowInsets.Type.ime())
            if (imeVisible) {
                wi.getInsets(WindowInsets.Type.ime()).bottom
            } else {
                0
            }
        } else {
            root.getWindowVisibleDisplayFrame(visibleRect)
            val diff = root.height - visibleRect.bottom
            if (diff > root.height * 0.15f) diff else 0
        }
        if (insetPx != lastReportedInsetPx) {
            val prev = lastReportedInsetPx
            lastReportedInsetPx = insetPx
            onKeyboardInsetChanged?.invoke(insetPx)
            if (prev > 0 && insetPx == 0 && imeActive) {
                imeActive = false
                dispatcher.releaseAllStickyModifiers()
                onImeDismissed?.invoke()
            }
        }
    }

    private inner class BridgeInputConnection(targetView: View) : BaseInputConnection(targetView, true) {
        private var batchDepth = 0

        override fun getEditable(): Editable = editableBuffer

        override fun beginBatchEdit(): Boolean {
            batchDepth++
            return super.beginBatchEdit()
        }

        override fun endBatchEdit(): Boolean {
            val res = super.endBatchEdit()
            if (batchDepth > 0) batchDepth--
            if (batchDepth == 0) flushCommittedBufferIfReady()
            return res
        }

        override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
            val ok = super.commitText(text, newCursorPosition)
            if (batchDepth == 0) flushCommittedBufferIfReady()
            return ok
        }

        override fun finishComposingText(): Boolean {
            val ok = super.finishComposingText()
            if (batchDepth == 0) flushCommittedBufferIfReady()
            return ok
        }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            if (editableBuffer.isEmpty() && beforeLength > 0) {
                repeat(beforeLength.coerceAtMost(8)) {
                    dispatcher.dispatchHardwareKeyTap(0x08, 0x0E, extended = false)
                }
                return true
            }
            return super.deleteSurroundingText(beforeLength, afterLength)
        }

        override fun sendKeyEvent(event: KeyEvent): Boolean {
            val isDown = event.action == KeyEvent.ACTION_DOWN
            val isUp = event.action == KeyEvent.ACTION_UP
            if ((isDown || isUp) && handleSoftOrHardwareNavKey(event.keyCode, isDown)) {
                return true
            }
            return super.sendKeyEvent(event)
        }

        override fun performEditorAction(editorAction: Int): Boolean {
            if (editorAction == EditorInfo.IME_ACTION_SEND ||
                editorAction == EditorInfo.IME_ACTION_DONE ||
                editorAction == EditorInfo.IME_ACTION_GO ||
                editorAction == EditorInfo.IME_ACTION_NEXT
            ) {
                dispatcher.dispatchHardwareKeyTap(0x0D, 0x1C, extended = false)
                return true
            }
            return super.performEditorAction(editorAction)
        }

        private fun flushCommittedBufferIfReady() {
            if (!imeActive) return
            val compStart = getComposingSpanStart(editableBuffer)
            if (compStart != -1) return
            if (editableBuffer.isEmpty()) return
            val committed = editableBuffer.toString()
            editableBuffer.clear()
            imm?.updateSelection(this@NativeImeBridgeView, 0, 0, -1, -1)
            dispatcher.dispatchCommittedText(committed)
        }
    }
}

@Composable
fun NativeImeBridge(
    active: Boolean,
    manager: StrataSessionManager,
    modifier: Modifier = Modifier,
    onKeyboardInsetChanged: (Int) -> Unit = {},
    onDismissed: () -> Unit = {},
    onViewReady: ((NativeImeBridgeView) -> Unit)? = null,
) {
    var viewRef by remember { mutableStateOf<NativeImeBridgeView?>(null) }

    DisposableEffect(Unit) {
        onDispose {
            viewRef?.setImeActive(false)
            viewRef?.releaseAllStickyModifiers()
        }
    }

    AndroidView(
        modifier = modifier,
        factory = { ctx ->
            NativeImeBridgeView(ctx).apply {
                this.sendReliableInput = { items -> manager.sendReliableInput(items) }
                this.onKeyboardInsetChanged = onKeyboardInsetChanged
                this.onImeDismissed = onDismissed
                this.onUnhandledKeyEvent = { ev -> manager.touchController.onKeyEvent(ev) }
                viewRef = this
                onViewReady?.invoke(this)
            }
        },
        update = { view ->
            viewRef = view
            view.sendReliableInput = { items -> manager.sendReliableInput(items) }
            view.onKeyboardInsetChanged = onKeyboardInsetChanged
            view.onImeDismissed = onDismissed
            view.onUnhandledKeyEvent = { ev -> manager.touchController.onKeyEvent(ev) }
            view.setImeActive(active)
        },
    )
}
