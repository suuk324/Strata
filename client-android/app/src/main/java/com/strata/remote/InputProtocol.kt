package com.strata.remote

import android.view.KeyEvent
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder

object TouchPhase {
    const val DOWN = 0
    const val MOVE = 1
    const val UP = 2
    const val CANCEL = 3
    const val HOVER = 4
}

object MouseBtn {
    const val LEFT = 1
    const val RIGHT = 2
    const val MIDDLE = 3
    const val BACK = 4
    const val FORWARD = 5
}

object GamepadBits {
    const val DPAD_UP = 0x0001
    const val DPAD_DOWN = 0x0002
    const val DPAD_LEFT = 0x0004
    const val DPAD_RIGHT = 0x0008
    const val START = 0x0010
    const val BACK = 0x0020
    const val L_THUMB = 0x0040
    const val R_THUMB = 0x0080
    const val LB = 0x0100
    const val RB = 0x0200
    const val GUIDE = 0x0400
    const val A = 0x1000
    const val B = 0x2000
    const val X = 0x4000
    const val Y = 0x8000
}

sealed class BinaryInputItem {
    data class MouseMoveAbs(val xNorm: Int, val yNorm: Int) : BinaryInputItem()
    data class MouseMoveRel(val dx: Int, val dy: Int) : BinaryInputItem()
    data class MouseButton(val button: Int, val down: Boolean) : BinaryInputItem()
    data class MouseWheel(val dx: Int, val dy: Int) : BinaryInputItem()
    data class Key(
        val vk: Int,
        val scancode: Int,
        val down: Boolean,
        val extended: Boolean = false,
    ) : BinaryInputItem()

    data class GamepadState(
        val buttons: Int,
        val lt: Int,
        val rt: Int,
        val lx: Int,
        val ly: Int,
        val rx: Int,
        val ry: Int,
    ) : BinaryInputItem()

    data class UnicodeText(val text: String) : BinaryInputItem()
    data class LockStateSync(val capsLock: Boolean, val numLock: Boolean) : BinaryInputItem()
    data class TouchContact(
        val id: Long,
        val phase: Int,
        val xNorm: Int,
        val yNorm: Int,
    ) : BinaryInputItem()

    data class PenContact(
        val phase: Int,
        val xNorm: Int,
        val yNorm: Int,
        val pressure: Int,
        val tiltX: Int,
        val tiltY: Int,
        val buttons: Int,
    ) : BinaryInputItem()
}

object InputBinaryCodec {
    fun encodeBatch(items: List<BinaryInputItem>): ByteArray {
        if (items.isEmpty()) return ByteArray(0)
        val clampedCount = items.size.coerceAtMost(255)
        val out = ByteArrayOutputStream(1 + clampedCount * 14)
        out.write(clampedCount)
        for (i in 0 until clampedCount) {
            when (val item = items[i]) {
                is BinaryInputItem.MouseMoveAbs -> {
                    out.write(1)
                    writeU16LE(out, item.xNorm.coerceIn(0, 65535))
                    writeU16LE(out, item.yNorm.coerceIn(0, 65535))
                }
                is BinaryInputItem.MouseMoveRel -> {
                    out.write(2)
                    writeI16LE(out, item.dx.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()))
                    writeI16LE(out, item.dy.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()))
                }
                is BinaryInputItem.MouseButton -> {
                    out.write(3)
                    out.write(item.button and 0xFF)
                    out.write(if (item.down) 1 else 0)
                }
                is BinaryInputItem.MouseWheel -> {
                    out.write(4)
                    writeI16LE(out, item.dx.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()))
                    writeI16LE(out, item.dy.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()))
                }
                is BinaryInputItem.Key -> {
                    out.write(5)
                    writeU16LE(out, item.vk and 0xFFFF)
                    writeU16LE(out, item.scancode and 0xFFFF)
                    out.write(if (item.down) 1 else 0)
                    out.write(if (item.extended) 1 else 0)
                }
                is BinaryInputItem.GamepadState -> {
                    out.write(6)
                    writeU16LE(out, item.buttons and 0xFFFF)
                    out.write(item.lt.coerceIn(0, 255))
                    out.write(item.rt.coerceIn(0, 255))
                    writeI16LE(out, item.lx.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()))
                    writeI16LE(out, item.ly.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()))
                    writeI16LE(out, item.rx.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()))
                    writeI16LE(out, item.ry.coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()))
                }
                is BinaryInputItem.UnicodeText -> {
                    val utf8 = item.text.toByteArray(Charsets.UTF_8)
                    val len = utf8.size.coerceAtMost(65535)
                    out.write(7)
                    writeU16LE(out, len)
                    out.write(utf8, 0, len)
                }
                is BinaryInputItem.LockStateSync -> {
                    out.write(8)
                    var flags = 0
                    if (item.capsLock) flags = flags or 0x01
                    if (item.numLock) flags = flags or 0x02
                    out.write(flags)
                }
                is BinaryInputItem.TouchContact -> {
                    out.write(9)
                    writeU32LE(out, item.id)
                    out.write(item.phase and 0xFF)
                    writeU16LE(out, item.xNorm.coerceIn(0, 65535))
                    writeU16LE(out, item.yNorm.coerceIn(0, 65535))
                }
                is BinaryInputItem.PenContact -> {
                    out.write(10)
                    out.write(item.phase and 0xFF)
                    writeU16LE(out, item.xNorm.coerceIn(0, 65535))
                    writeU16LE(out, item.yNorm.coerceIn(0, 65535))
                    writeU16LE(out, item.pressure.coerceIn(0, 65535))
                    out.write(item.tiltX.coerceIn(-128, 127) and 0xFF)
                    out.write(item.tiltY.coerceIn(-128, 127) and 0xFF)
                    out.write(item.buttons and 0xFF)
                }
            }
        }
        return out.toByteArray()
    }

    private fun writeU16LE(out: ByteArrayOutputStream, v: Int) {
        out.write(v and 0xFF)
        out.write((v ushr 8) and 0xFF)
    }

    private fun writeI16LE(out: ByteArrayOutputStream, v: Int) {
        writeU16LE(out, v and 0xFFFF)
    }

    private fun writeU32LE(out: ByteArrayOutputStream, v: Long) {
        out.write((v and 0xFF).toInt())
        out.write(((v ushr 8) and 0xFF).toInt())
        out.write(((v ushr 16) and 0xFF).toInt())
        out.write(((v ushr 24) and 0xFF).toInt())
    }
}

sealed class CursorPacket {
    data class Position(
        val visible: Boolean,
        val shapeId: Long,
        val xNorm: Int,
        val yNorm: Int,
        val seq: Long,
    ) : CursorPacket()

    data class Shape(
        val shapeId: Long,
        val width: Int,
        val height: Int,
        val hotspotX: Int,
        val hotspotY: Int,
        val rgba: ByteArray,
    ) : CursorPacket()
}

object CursorPacketParser {
    fun parse(bytes: ByteArray): CursorPacket? {
        if (bytes.isEmpty()) return null
        val buf = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        return when (bytes[0].toInt() and 0xFF) {
            0x01 -> {
                if (bytes.size < 14) return null
                buf.position(1)
                val visible = (buf.get().toInt() and 0xFF) != 0
                val shapeId = buf.int.toLong() and 0xFFFFFFFFL
                val xNorm = buf.short.toInt() and 0xFFFF
                val yNorm = buf.short.toInt() and 0xFFFF
                val seq = buf.int.toLong() and 0xFFFFFFFFL
                CursorPacket.Position(visible, shapeId, xNorm, yNorm, seq)
            }
            0x02 -> {
                if (bytes.size < 13) return null
                buf.position(1)
                val shapeId = buf.int.toLong() and 0xFFFFFFFFL
                val width = buf.short.toInt() and 0xFFFF
                val height = buf.short.toInt() and 0xFFFF
                val hotspotX = buf.short.toInt()
                val hotspotY = buf.short.toInt()
                val expected = width * height * 4
                if (width <= 0 || height <= 0 || expected <= 0 || bytes.size < 13 + expected) {
                    return null
                }
                val rgba = ByteArray(expected)
                System.arraycopy(bytes, 13, rgba, 0, expected)
                CursorPacket.Shape(shapeId, width, height, hotspotX, hotspotY, rgba)
            }
            else -> null
        }
    }
}

data class WinKeyMapping(
    val vk: Int,
    val scan: Int,
    val extended: Boolean = false,
)

object WindowsVkMap {
    private val map: Map<Int, WinKeyMapping> = mapOf(
        // Letters A-Z
        KeyEvent.KEYCODE_A to WinKeyMapping(0x41, 0x1E),
        KeyEvent.KEYCODE_B to WinKeyMapping(0x42, 0x30),
        KeyEvent.KEYCODE_C to WinKeyMapping(0x43, 0x2E),
        KeyEvent.KEYCODE_D to WinKeyMapping(0x44, 0x20),
        KeyEvent.KEYCODE_E to WinKeyMapping(0x45, 0x12),
        KeyEvent.KEYCODE_F to WinKeyMapping(0x46, 0x21),
        KeyEvent.KEYCODE_G to WinKeyMapping(0x47, 0x22),
        KeyEvent.KEYCODE_H to WinKeyMapping(0x48, 0x23),
        KeyEvent.KEYCODE_I to WinKeyMapping(0x49, 0x17),
        KeyEvent.KEYCODE_J to WinKeyMapping(0x4A, 0x24),
        KeyEvent.KEYCODE_K to WinKeyMapping(0x4B, 0x25),
        KeyEvent.KEYCODE_L to WinKeyMapping(0x4C, 0x26),
        KeyEvent.KEYCODE_M to WinKeyMapping(0x4D, 0x32),
        KeyEvent.KEYCODE_N to WinKeyMapping(0x4E, 0x31),
        KeyEvent.KEYCODE_O to WinKeyMapping(0x4F, 0x18),
        KeyEvent.KEYCODE_P to WinKeyMapping(0x50, 0x19),
        KeyEvent.KEYCODE_Q to WinKeyMapping(0x51, 0x10),
        KeyEvent.KEYCODE_R to WinKeyMapping(0x52, 0x13),
        KeyEvent.KEYCODE_S to WinKeyMapping(0x53, 0x1F),
        KeyEvent.KEYCODE_T to WinKeyMapping(0x54, 0x14),
        KeyEvent.KEYCODE_U to WinKeyMapping(0x55, 0x16),
        KeyEvent.KEYCODE_V to WinKeyMapping(0x56, 0x2F),
        KeyEvent.KEYCODE_W to WinKeyMapping(0x57, 0x11),
        KeyEvent.KEYCODE_X to WinKeyMapping(0x58, 0x2D),
        KeyEvent.KEYCODE_Y to WinKeyMapping(0x59, 0x15),
        KeyEvent.KEYCODE_Z to WinKeyMapping(0x5A, 0x2C),
        // Numbers 0-9
        KeyEvent.KEYCODE_0 to WinKeyMapping(0x30, 0x0B),
        KeyEvent.KEYCODE_1 to WinKeyMapping(0x31, 0x02),
        KeyEvent.KEYCODE_2 to WinKeyMapping(0x32, 0x03),
        KeyEvent.KEYCODE_3 to WinKeyMapping(0x33, 0x04),
        KeyEvent.KEYCODE_4 to WinKeyMapping(0x34, 0x05),
        KeyEvent.KEYCODE_5 to WinKeyMapping(0x35, 0x06),
        KeyEvent.KEYCODE_6 to WinKeyMapping(0x36, 0x07),
        KeyEvent.KEYCODE_7 to WinKeyMapping(0x37, 0x08),
        KeyEvent.KEYCODE_8 to WinKeyMapping(0x38, 0x09),
        KeyEvent.KEYCODE_9 to WinKeyMapping(0x39, 0x0A),
        // Function keys
        KeyEvent.KEYCODE_F1 to WinKeyMapping(0x70, 0x3B),
        KeyEvent.KEYCODE_F2 to WinKeyMapping(0x71, 0x3C),
        KeyEvent.KEYCODE_F3 to WinKeyMapping(0x72, 0x3D),
        KeyEvent.KEYCODE_F4 to WinKeyMapping(0x73, 0x3E),
        KeyEvent.KEYCODE_F5 to WinKeyMapping(0x74, 0x3F),
        KeyEvent.KEYCODE_F6 to WinKeyMapping(0x75, 0x40),
        KeyEvent.KEYCODE_F7 to WinKeyMapping(0x76, 0x41),
        KeyEvent.KEYCODE_F8 to WinKeyMapping(0x77, 0x42),
        KeyEvent.KEYCODE_F9 to WinKeyMapping(0x78, 0x43),
        KeyEvent.KEYCODE_F10 to WinKeyMapping(0x79, 0x44),
        KeyEvent.KEYCODE_F11 to WinKeyMapping(0x7A, 0x57),
        KeyEvent.KEYCODE_F12 to WinKeyMapping(0x7B, 0x58),
        // Control & editing
        KeyEvent.KEYCODE_ESCAPE to WinKeyMapping(0x1B, 0x01),
        KeyEvent.KEYCODE_TAB to WinKeyMapping(0x09, 0x0F),
        KeyEvent.KEYCODE_CAPS_LOCK to WinKeyMapping(0x14, 0x3A),
        KeyEvent.KEYCODE_SHIFT_LEFT to WinKeyMapping(0xA0, 0x2A),
        KeyEvent.KEYCODE_SHIFT_RIGHT to WinKeyMapping(0xA1, 0x36),
        KeyEvent.KEYCODE_CTRL_LEFT to WinKeyMapping(0xA2, 0x1D),
        KeyEvent.KEYCODE_CTRL_RIGHT to WinKeyMapping(0xA3, 0x1D, true),
        KeyEvent.KEYCODE_ALT_LEFT to WinKeyMapping(0xA4, 0x38),
        KeyEvent.KEYCODE_ALT_RIGHT to WinKeyMapping(0xA5, 0x38, true),
        KeyEvent.KEYCODE_META_LEFT to WinKeyMapping(0x5B, 0x5B, true),
        KeyEvent.KEYCODE_META_RIGHT to WinKeyMapping(0x5C, 0x5C, true),
        KeyEvent.KEYCODE_SPACE to WinKeyMapping(0x20, 0x39),
        KeyEvent.KEYCODE_ENTER to WinKeyMapping(0x0D, 0x1C),
        KeyEvent.KEYCODE_DEL to WinKeyMapping(0x08, 0x0E),
        KeyEvent.KEYCODE_FORWARD_DEL to WinKeyMapping(0x2E, 0x53, true),
        KeyEvent.KEYCODE_INSERT to WinKeyMapping(0x2D, 0x52, true),
        KeyEvent.KEYCODE_MOVE_HOME to WinKeyMapping(0x24, 0x47, true),
        KeyEvent.KEYCODE_MOVE_END to WinKeyMapping(0x23, 0x4F, true),
        KeyEvent.KEYCODE_PAGE_UP to WinKeyMapping(0x21, 0x49, true),
        KeyEvent.KEYCODE_PAGE_DOWN to WinKeyMapping(0x22, 0x51, true),
        KeyEvent.KEYCODE_DPAD_LEFT to WinKeyMapping(0x25, 0x4B, true),
        KeyEvent.KEYCODE_DPAD_UP to WinKeyMapping(0x26, 0x48, true),
        KeyEvent.KEYCODE_DPAD_RIGHT to WinKeyMapping(0x27, 0x4D, true),
        KeyEvent.KEYCODE_DPAD_DOWN to WinKeyMapping(0x28, 0x50, true),
        KeyEvent.KEYCODE_SYSRQ to WinKeyMapping(0x2C, 0x37, true),
        KeyEvent.KEYCODE_SCROLL_LOCK to WinKeyMapping(0x91, 0x46),
        KeyEvent.KEYCODE_BREAK to WinKeyMapping(0x13, 0x45),
        // Punctuation
        KeyEvent.KEYCODE_GRAVE to WinKeyMapping(0xC0, 0x29),
        KeyEvent.KEYCODE_MINUS to WinKeyMapping(0xBD, 0x0C),
        KeyEvent.KEYCODE_EQUALS to WinKeyMapping(0xBB, 0x0D),
        KeyEvent.KEYCODE_LEFT_BRACKET to WinKeyMapping(0xDB, 0x1A),
        KeyEvent.KEYCODE_RIGHT_BRACKET to WinKeyMapping(0xDD, 0x1B),
        KeyEvent.KEYCODE_BACKSLASH to WinKeyMapping(0xDC, 0x2B),
        KeyEvent.KEYCODE_SEMICOLON to WinKeyMapping(0xBA, 0x27),
        KeyEvent.KEYCODE_APOSTROPHE to WinKeyMapping(0xDE, 0x28),
        KeyEvent.KEYCODE_COMMA to WinKeyMapping(0xBC, 0x33),
        KeyEvent.KEYCODE_PERIOD to WinKeyMapping(0xBE, 0x34),
        KeyEvent.KEYCODE_SLASH to WinKeyMapping(0xBF, 0x35),
        // Numpad
        KeyEvent.KEYCODE_NUM_LOCK to WinKeyMapping(0x90, 0x45),
        KeyEvent.KEYCODE_NUMPAD_0 to WinKeyMapping(0x60, 0x52),
        KeyEvent.KEYCODE_NUMPAD_1 to WinKeyMapping(0x61, 0x4F),
        KeyEvent.KEYCODE_NUMPAD_2 to WinKeyMapping(0x62, 0x50),
        KeyEvent.KEYCODE_NUMPAD_3 to WinKeyMapping(0x63, 0x51),
        KeyEvent.KEYCODE_NUMPAD_4 to WinKeyMapping(0x64, 0x4B),
        KeyEvent.KEYCODE_NUMPAD_5 to WinKeyMapping(0x65, 0x4C),
        KeyEvent.KEYCODE_NUMPAD_6 to WinKeyMapping(0x66, 0x4D),
        KeyEvent.KEYCODE_NUMPAD_7 to WinKeyMapping(0x67, 0x47),
        KeyEvent.KEYCODE_NUMPAD_8 to WinKeyMapping(0x68, 0x48),
        KeyEvent.KEYCODE_NUMPAD_9 to WinKeyMapping(0x69, 0x49),
        KeyEvent.KEYCODE_NUMPAD_DIVIDE to WinKeyMapping(0x6F, 0x35, true),
        KeyEvent.KEYCODE_NUMPAD_MULTIPLY to WinKeyMapping(0x6A, 0x37),
        KeyEvent.KEYCODE_NUMPAD_SUBTRACT to WinKeyMapping(0x6D, 0x4A),
        KeyEvent.KEYCODE_NUMPAD_ADD to WinKeyMapping(0x6B, 0x4E),
        KeyEvent.KEYCODE_NUMPAD_DOT to WinKeyMapping(0x6E, 0x53),
        KeyEvent.KEYCODE_NUMPAD_ENTER to WinKeyMapping(0x0D, 0x1C, true),
    )

    fun lookup(androidKeyCode: Int): WinKeyMapping? = map[androidKeyCode]
}
