package com.strata.remote

import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.min
import kotlin.math.roundToInt

internal sealed interface WireEvent {
    data class Control(val text: String) : WireEvent
    data class Audio(val samples: ByteArray) : WireEvent
    data class Video(val timestamp: Long, val key: Boolean, val encoded: ByteArray) : WireEvent
}

internal fun readEvents(bytes: ByteArray): List<WireEvent> {
    val input = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
    val events = mutableListOf<WireEvent>()
    while (input.hasRemaining()) {
        require(input.remaining() >= 5) { "远控消息头不完整" }
        val kind = input.get().toInt()
        val size = input.int
        require(size >= 0 && size <= input.remaining()) { "远控消息长度无效" }
        when (kind) {
            0 -> events += WireEvent.Control(ByteArray(size).also { input.get(it) }.decodeToString())
            1 -> {
                require(size >= 9) { "远控视频帧不完整" }
                val timestamp = input.long
                val key = input.get().toInt() == 1
                events += WireEvent.Video(timestamp, key, ByteArray(size - 9).also { input.get(it) })
            }
            2 -> {
                require(size > 0 && size % 4 == 0) { "远控音频采样不完整" }
                events += WireEvent.Audio(ByteArray(size).also { input.get(it) })
            }
            else -> input.position(input.position() + size)
        }
    }
    return events
}

internal fun normalizeCoordinate(position: Float, span: Int): Int {
    if (span <= 0 || !position.isFinite()) return 0
    return (position.div(span).coerceIn(0f, 1f) * 65535).roundToInt()
}

internal fun fitVideoSize(containerWidth: Int, containerHeight: Int, videoWidth: Int, videoHeight: Int): Pair<Int, Int>? {
    if (containerWidth <= 0 || containerHeight <= 0 || videoWidth <= 0 || videoHeight <= 0) return null
    val scale = min(containerWidth / videoWidth.toDouble(), containerHeight / videoHeight.toDouble())
    return (videoWidth * scale).roundToInt().coerceAtLeast(1) to
        (videoHeight * scale).roundToInt().coerceAtLeast(1)
}

internal fun avcParameterSets(data: ByteArray): Pair<ByteArray, ByteArray>? {
    val boundaries = mutableListOf<Pair<Int, Int>>()
    var at = 0
    while (at + 3 < data.size) {
        val startLength = when {
            data[at] != 0.toByte() || data[at + 1] != 0.toByte() -> 0
            data[at + 2] == 1.toByte() -> 3
            data[at + 2] == 0.toByte() && data[at + 3] == 1.toByte() -> 4
            else -> 0
        }
        if (startLength > 0) {
            boundaries += at to startLength
            at += startLength
        } else {
            at += 1
        }
    }
    var sequence: ByteArray? = null
    var picture: ByteArray? = null
    for ((index, boundary) in boundaries.withIndex()) {
        val (start, prefix) = boundary
        val first = start + prefix
        val end = boundaries.getOrNull(index + 1)?.first ?: data.size
        if (first >= end) continue
        val type = data[first].toInt() and 31
        if (type != 7 && type != 8) continue
        val nal = byteArrayOf(0, 0, 0, 1) + data.copyOfRange(first, end)
        if (type == 7) sequence = nal else picture = nal
    }
    return if (sequence != null && picture != null) sequence to picture else null
}
