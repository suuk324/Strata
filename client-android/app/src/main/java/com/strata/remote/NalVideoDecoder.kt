package com.strata.remote

import android.graphics.Matrix
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.max
import kotlin.math.min

data class NalUnit(val offset: Int, val length: Int) {
    fun copyBytes(source: ByteArray): ByteArray = source.copyOfRange(offset, offset + length)
}

data class CodecConfigData(
    val csd0: ByteArray,
    val vps: ByteArray? = null,
    val sps: ByteArray,
    val pps: ByteArray,
    val isHevc: Boolean,
)

object NalParser {
    fun splitAnnexB(data: ByteArray): List<NalUnit> {
        val units = mutableListOf<NalUnit>()
        var i = 0
        var nalStart = -1
        while (i <= data.size - 3) {
            val startLen = when {
                data[i].toInt() == 0 && data[i + 1].toInt() == 0 && data[i + 2].toInt() == 1 -> 3
                i <= data.size - 4 &&
                    data[i].toInt() == 0 && data[i + 1].toInt() == 0 &&
                    data[i + 2].toInt() == 0 && data[i + 3].toInt() == 1 -> 4
                else -> 0
            }
            if (startLen > 0) {
                if (nalStart >= 0 && i > nalStart) {
                    units.add(NalUnit(nalStart, i - nalStart))
                }
                i += startLen
                nalStart = i
            } else {
                i++
            }
        }
        if (nalStart >= 0 && data.size > nalStart) {
            units.add(NalUnit(nalStart, data.size - nalStart))
        }
        return units
    }

    fun extractAvcConfig(accessUnit: ByteArray): CodecConfigData? {
        var sps: ByteArray? = null
        var pps: ByteArray? = null
        for (nal in splitAnnexB(accessUnit)) {
            if (nal.length <= 0) continue
            val nalType = accessUnit[nal.offset].toInt() and 0x1F
            when (nalType) {
                7 -> sps = withStartCode(nal.copyBytes(accessUnit))
                8 -> pps = withStartCode(nal.copyBytes(accessUnit))
            }
        }
        val s = sps ?: return null
        val p = pps ?: return null
        return CodecConfigData(csd0 = s + p, vps = null, sps = s, pps = p, isHevc = false)
    }

    fun extractHevcConfig(accessUnit: ByteArray): CodecConfigData? {
        var vps: ByteArray? = null
        var sps: ByteArray? = null
        var pps: ByteArray? = null
        for (nal in splitAnnexB(accessUnit)) {
            if (nal.length <= 0) continue
            val nalType = (accessUnit[nal.offset].toInt() ushr 1) and 0x3F
            when (nalType) {
                32 -> vps = withStartCode(nal.copyBytes(accessUnit))
                33 -> sps = withStartCode(nal.copyBytes(accessUnit))
                34 -> pps = withStartCode(nal.copyBytes(accessUnit))
            }
        }
        val v = vps ?: return null
        val s = sps ?: return null
        val p = pps ?: return null
        return CodecConfigData(csd0 = v + s + p, vps = v, sps = s, pps = p, isHevc = true)
    }

    fun isIdrAccessUnit(accessUnit: ByteArray, isHevc: Boolean): Boolean {
        for (nal in splitAnnexB(accessUnit)) {
            if (nal.length <= 0) continue
            val b = accessUnit[nal.offset].toInt()
            if (isHevc) {
                val nalType = (b ushr 1) and 0x3F
                if (nalType in 16..21) return true
            } else {
                val nalType = b and 0x1F
                if (nalType == 5) return true
            }
        }
        return false
    }

    private fun withStartCode(nalBody: ByteArray): ByteArray {
        val out = ByteArray(4 + nalBody.size)
        out[0] = 0
        out[1] = 0
        out[2] = 0
        out[3] = 1
        System.arraycopy(nalBody, 0, out, 4, nalBody.size)
        return out
    }
}

object VideoDecoderCapabilities {
    fun isHdr10Profile(profile: Int): Boolean =
        profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10 ||
            profile == MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10Plus

    fun supportsHevcHardware(): Boolean = findPreferredDecoder(MediaFormat.MIMETYPE_VIDEO_HEVC, false) != null

    fun supportsHdr10Hardware(): Boolean = findPreferredDecoder(MediaFormat.MIMETYPE_VIDEO_HEVC, true) != null

    fun findPreferredDecoder(mime: String, requireHdr10: Boolean): String? {
        val list = runCatching { MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos }.getOrNull()
            ?: return null
        var fallbackSoftware: String? = null
        for (info in list) {
            if (info.isEncoder) continue
            if (!info.supportedTypes.any { it.equals(mime, ignoreCase = true) }) continue
            val caps = runCatching { info.getCapabilitiesForType(mime) }.getOrNull() ?: continue
            if (requireHdr10 && mime == MediaFormat.MIMETYPE_VIDEO_HEVC) {
                val hasHdr10 = caps.profileLevels.any { isHdr10Profile(it.profile) }
                if (!hasHdr10) continue
            }
            val isSoftware = isSoftwareCodec(info)
            if (!isSoftware) {
                return info.name
            }
            if (fallbackSoftware == null && !requireHdr10) {
                fallbackSoftware = info.name
            }
        }
        return fallbackSoftware
    }

    private fun isSoftwareCodec(info: MediaCodecInfo): Boolean {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            return info.isSoftwareOnly
        }
        val lower = info.name.lowercase()
        return lower.startsWith("omx.google.") || lower.startsWith("c2.android.")
    }
}

internal object VideoFormatUtils {
    fun computeDisplaySize(
        hasCrop: Boolean,
        cropLeft: Int,
        cropRight: Int,
        cropTop: Int,
        cropBottom: Int,
        keyWidth: Int,
        keyHeight: Int,
    ): Pair<Int, Int>? {
        if (hasCrop) {
            val cw = cropRight - cropLeft + 1
            val ch = cropBottom - cropTop + 1
            if (cw > 0 && ch > 0) return cw to ch
        }
        if (keyWidth > 0 && keyHeight > 0) {
            return keyWidth to keyHeight
        }
        return null
    }

    fun extractDisplaySize(format: MediaFormat): Pair<Int, Int>? {
        val hasCrop = format.containsKey("crop-left") &&
            format.containsKey("crop-right") &&
            format.containsKey("crop-top") &&
            format.containsKey("crop-bottom")
        val cl = if (hasCrop) format.getInteger("crop-left") else 0
        val cr = if (hasCrop) format.getInteger("crop-right") else 0
        val ct = if (hasCrop) format.getInteger("crop-top") else 0
        val cb = if (hasCrop) format.getInteger("crop-bottom") else 0
        val kw = if (format.containsKey(MediaFormat.KEY_WIDTH)) format.getInteger(MediaFormat.KEY_WIDTH) else 0
        val kh = if (format.containsKey(MediaFormat.KEY_HEIGHT)) format.getInteger(MediaFormat.KEY_HEIGHT) else 0
        return computeDisplaySize(hasCrop, cl, cr, ct, cb, kw, kh)
    }

    fun shouldRecreateForStreamChange(
        hasCodec: Boolean,
        activeIsHevc: Boolean,
        incomingIsHevc: Boolean,
        incomingWidth: Int,
        incomingHeight: Int,
        configuredInputWidth: Int,
        configuredInputHeight: Int,
        incomingColorMask: Int,
        activeFlags: Int,
        configChanged: Boolean,
        hasParsedConfig: Boolean,
    ): Boolean {
        if (!hasCodec) return true
        if (activeIsHevc != incomingIsHevc) return true
        if (incomingWidth > 0 && incomingHeight > 0 &&
            (incomingWidth != configuredInputWidth || incomingHeight != configuredInputHeight)
        ) {
            return true
        }
        if (incomingColorMask != activeFlags && hasParsedConfig) return true
        return configChanged
    }

    fun buildCsdEntries(config: CodecConfigData): Map<String, ByteArray> =
        if (config.isHevc) {
            mapOf("csd-0" to config.csd0)
        } else {
            mapOf("csd-0" to config.sps, "csd-1" to config.pps)
        }
}

internal data class PendingVideoFrame(
    val data: ByteArray,
    val flags: Int,
    val codecId: Int,
    val ptsUs: Long,
    val width: Int,
    val height: Int,
)

internal class PendingVideoFrameQueue(private val maxCapacity: Int = 6) {
    private val queue = ArrayDeque<PendingVideoFrame>(maxCapacity)
    private val lock = Any()

    fun enqueue(frame: PendingVideoFrame) {
        val isKeyFlag = (frame.flags and StrataProtocolConstants.VIDEO_FLAG_KEYFRAME) != 0
        synchronized(lock) {
            if (queue.size >= maxCapacity) {
                if (isKeyFlag) {
                    // Fresh IDR supersedes queued stale non-keyframe deltas.
                    val iter = queue.iterator()
                    while (iter.hasNext()) {
                        val item = iter.next()
                        if ((item.flags and StrataProtocolConstants.VIDEO_FLAG_KEYFRAME) == 0) {
                            iter.remove()
                        }
                    }
                    if (queue.size >= maxCapacity) {
                        queue.removeFirst()
                    }
                } else {
                    // Backpressure: drop oldest non-keyframe rather than letting messages pile up.
                    val idx = queue.indexOfFirst {
                        (it.flags and StrataProtocolConstants.VIDEO_FLAG_KEYFRAME) == 0
                    }
                    if (idx >= 0) {
                        queue.removeAt(idx)
                    } else {
                        return
                    }
                }
            }
            queue.addLast(frame)
        }
    }

    fun peek(): PendingVideoFrame? = synchronized(lock) { queue.firstOrNull() }

    fun poll(): PendingVideoFrame? = synchronized(lock) { queue.removeFirstOrNull() }

    fun clear() {
        synchronized(lock) { queue.clear() }
    }

    fun size(): Int = synchronized(lock) { queue.size }
}

internal enum class DecodeFailureAction {
    NONE,
    REQUEST_KEYFRAME,
    RESET_AND_KEYFRAME,
    FALLBACK_YUV444,
}

internal class DecoderWatchdogState(
    private val nowMs: () -> Long = { System.currentTimeMillis() },
) {
    companion object {
        val KEYFRAME_RETRY_INTERVALS_MS = longArrayOf(650L, 1100L, 1800L)
        const val MAX_CONSECUTIVE_SILENT_DROPS = 3
        const val STALL_TIMEOUT_MS = 900L
        const val MAX_YUV444_DECODE_ERRORS = 2
    }

    var waitingForKeyframe = true
    var lastKeyframeRequestAt = 0L
    var keyframeRetryStep = 0
    var consecutiveSilentDrops = 0
    var consecutiveDecodeErrors = 0
    var lastDecodedOutputAt = 0L
    var stallStartAt = 0L

    @Volatile
    var decodeSuspended = false

    fun resetForCodecRecreate() {
        waitingForKeyframe = true
        lastKeyframeRequestAt = 0L
        keyframeRetryStep = 0
        consecutiveSilentDrops = 0
        consecutiveDecodeErrors = 0
        stallStartAt = 0L
    }

    fun currentRetryIntervalMs(): Long =
        KEYFRAME_RETRY_INTERVALS_MS[keyframeRetryStep.coerceIn(0, KEYFRAME_RETRY_INTERVALS_MS.lastIndex)]

    fun shouldRetryKeyframe(): Boolean {
        if (decodeSuspended || !waitingForKeyframe) return false
        val now = nowMs()
        val interval = currentRetryIntervalMs()
        if (lastKeyframeRequestAt == 0L || (now - lastKeyframeRequestAt) >= interval) {
            lastKeyframeRequestAt = now
            if (keyframeRetryStep + 1 < KEYFRAME_RETRY_INTERVALS_MS.size) {
                keyframeRetryStep++
            }
            return true
        }
        return false
    }

    fun onDecodedOutput() {
        waitingForKeyframe = false
        consecutiveDecodeErrors = 0
        consecutiveSilentDrops = 0
        keyframeRetryStep = 0
        lastKeyframeRequestAt = 0L
        stallStartAt = 0L
        lastDecodedOutputAt = nowMs()
    }

    fun onInputStarvation(): Boolean {
        val now = nowMs()
        consecutiveSilentDrops++
        if (stallStartAt == 0L) {
            stallStartAt = now
        }
        return consecutiveSilentDrops >= MAX_CONSECUTIVE_SILENT_DROPS ||
            (now - stallStartAt) >= STALL_TIMEOUT_MS
    }

    fun onInputQueuedWithoutOutput(): Boolean {
        val now = nowMs()
        if (stallStartAt == 0L) {
            stallStartAt = now
        }
        return (now - stallStartAt) >= STALL_TIMEOUT_MS
    }

    fun onConfigFailed(isYuv444: Boolean): DecodeFailureAction {
        waitingForKeyframe = true
        return if (isYuv444) DecodeFailureAction.FALLBACK_YUV444 else DecodeFailureAction.REQUEST_KEYFRAME
    }

    fun onDecodeException(isYuv444: Boolean): DecodeFailureAction {
        waitingForKeyframe = true
        consecutiveDecodeErrors++
        return if (isYuv444 && consecutiveDecodeErrors >= MAX_YUV444_DECODE_ERRORS) {
            consecutiveDecodeErrors = 0
            DecodeFailureAction.FALLBACK_YUV444
        } else if (consecutiveDecodeErrors >= 2) {
            consecutiveDecodeErrors = 0
            DecodeFailureAction.RESET_AND_KEYFRAME
        } else {
            DecodeFailureAction.REQUEST_KEYFRAME
        }
    }
}

class LowLatencyVideoDecoder(
    private val onSizeChanged: (width: Int, height: Int, hdr10: Boolean, isHevc: Boolean) -> Unit,
    private val onStatsSample: (decodedFps: Double, decodeMs: Double) -> Unit,
    private val onNeedKeyframe: () -> Unit,
    var onYuv444Fallback: (() -> Unit)? = null,
    var onFirstFramePresented: (() -> Unit)? = null,
) {
    private val decodeThread = HandlerThread("StrataVideoDecode", Process.THREAD_PRIORITY_DISPLAY).apply { start() }
    private val decodeHandler = Handler(decodeThread.looper)
    private val watchdog = DecoderWatchdogState()
    private val pendingQueue = PendingVideoFrameQueue(MAX_PENDING_FRAMES)
    private val drainScheduled = AtomicBoolean(false)

    @Volatile
    var framePacingMode: FramePacingMode = FramePacingMode.ULTRA_LOW_LATENCY

    @Volatile
    private var decodeSuspended = false

    @Volatile
    private var released = false

    // Exclusive to decodeHandler thread:
    private var surface: Surface? = null
    private var codec: MediaCodec? = null
    private var activeCodecGen = 0L
    private var activeIsHevc = true
    private var configuredInputWidth = 0
    private var configuredInputHeight = 0
    private var outputDisplayWidth = 0
    private var outputDisplayHeight = 0
    private var activeFlags = 0
    private var lastConfig: CodecConfigData? = null
    private var firstFrameNotified = false

    private val availableInputIndices = ArrayDeque<Int>(8)
    private val ptsSubmitNs = LinkedHashMap<Long, Long>(64)
    private var currentCodecOutputCount = 0
    private var currentCodecKeyframeReqs = 0
    private var currentCodecFirstInputAtMs = 0L
    private var stallWatchScheduled = false

    private var frameCounter = 0
    private var statsWindowStartNs = System.nanoTime()
    private var emaDecodeMs = 0.0
    private var lastEnqueueNs = 0L
    private var expectedFrameIntervalNs = 16_666_667L
    private var lastRenderTimestampNs = 0L

    private val drainRunnable = Runnable {
        drainScheduled.set(false)
        if (released || decodeSuspended || watchdog.decodeSuspended) {
            pendingQueue.clear()
            return@Runnable
        }
        drainPendingOnDecodeThread()
    }

    private val stallWatchRunnable = Runnable {
        stallWatchScheduled = false
        checkSilentStallOnDecodeThread()
    }

    fun attachSurface(newSurface: Surface) {
        if (released) return
        decodeHandler.post {
            if (released) return@post
            surface = newSurface
            firstFrameNotified = false
            recreateOnDecodeThread(requestKeyframe = true)
            drainPendingOnDecodeThread()
        }
    }

    fun detachSurface() {
        if (released) return
        val latch = CountDownLatch(1)
        val posted = decodeHandler.post {
            try {
                surface = null
                pendingQueue.clear()
                releaseCodecOnDecodeThread()
                watchdog.resetForCodecRecreate()
            } finally {
                latch.countDown()
            }
        }
        if (posted && Thread.currentThread() !== decodeThread) {
            runCatching { latch.await(250L, TimeUnit.MILLISECONDS) }
        }
    }

    fun setDecodeSuspended(suspended: Boolean) {
        if (decodeSuspended == suspended && watchdog.decodeSuspended == suspended) return
        decodeSuspended = suspended
        watchdog.decodeSuspended = suspended
        if (suspended) {
            pendingQueue.clear()
        }
        decodeHandler.post {
            if (released) return@post
            watchdog.decodeSuspended = suspended
            if (suspended) {
                pendingQueue.clear()
                releaseCodecOnDecodeThread()
                watchdog.resetForCodecRecreate()
            } else {
                watchdog.resetForCodecRecreate()
                if (watchdog.shouldRetryKeyframe()) {
                    onNeedKeyframe()
                }
            }
        }
    }

    fun resetForRecovery() {
        if (released) return
        pendingQueue.clear()
        decodeHandler.post {
            if (released) return@post
            firstFrameNotified = false
            releaseCodecOnDecodeThread()
            watchdog.resetForCodecRecreate()
            if (watchdog.shouldRetryKeyframe()) {
                onNeedKeyframe()
            }
        }
    }

    fun submitFrame(
        data: ByteArray,
        flags: Int,
        codecId: Int,
        ptsUs: Long,
        width: Int,
        height: Int,
    ) {
        if (data.isEmpty() || decodeSuspended || released) return
        pendingQueue.enqueue(PendingVideoFrame(data, flags, codecId, ptsUs, width, height))
        scheduleDrain()
    }

    fun release() {
        if (released) return
        released = true
        pendingQueue.clear()
        val latch = CountDownLatch(1)
        val posted = decodeHandler.post {
            try {
                surface = null
                releaseCodecOnDecodeThread()
                watchdog.resetForCodecRecreate()
            } finally {
                latch.countDown()
            }
        }
        if (posted && Thread.currentThread() !== decodeThread) {
            runCatching { latch.await(300L, TimeUnit.MILLISECONDS) }
        }
        decodeThread.quitSafely()
    }

    private fun scheduleDrain() {
        if (drainScheduled.compareAndSet(false, true)) {
            if (!decodeHandler.post(drainRunnable)) {
                drainScheduled.set(false)
            }
        }
    }

    private fun scheduleStallWatchOnDecodeThread() {
        if (!stallWatchScheduled && codec != null && currentCodecOutputCount == 0 && !released && !decodeSuspended) {
            stallWatchScheduled = true
            decodeHandler.postDelayed(stallWatchRunnable, STALL_WATCH_INTERVAL_MS)
        }
    }

    private fun cancelStallWatchOnDecodeThread() {
        if (stallWatchScheduled) {
            stallWatchScheduled = false
            decodeHandler.removeCallbacks(stallWatchRunnable)
        }
    }

    private fun drainPendingOnDecodeThread() {
        val targetSurface = surface?.takeIf { it.isValid } ?: return
        while (!released && !decodeSuspended && !watchdog.decodeSuspended) {
            val frame = pendingQueue.peek() ?: break
            val isHevc = frame.codecId == StrataProtocolConstants.VIDEO_CODEC_HEVC
            val isKey = (frame.flags and StrataProtocolConstants.VIDEO_FLAG_KEYFRAME) != 0 ||
                NalParser.isIdrAccessUnit(frame.data, isHevc)
            val isHdr10 = (frame.flags and StrataProtocolConstants.VIDEO_FLAG_HDR10) != 0
            val colorMask = frame.flags and (
                StrataProtocolConstants.VIDEO_FLAG_FULL_RANGE or
                    StrataProtocolConstants.VIDEO_FLAG_HDR10 or
                    StrataProtocolConstants.VIDEO_FLAG_YUV444
                )
            val isYuv444 = (colorMask and StrataProtocolConstants.VIDEO_FLAG_YUV444) != 0

            val parsedConfig = if (isHevc) {
                NalParser.extractHevcConfig(frame.data)
            } else {
                NalParser.extractAvcConfig(frame.data)
            }

            val prevCfg = lastConfig
            val configChanged = parsedConfig != null && (
                prevCfg == null ||
                    prevCfg.isHevc != parsedConfig.isHevc ||
                    !prevCfg.csd0.contentEquals(parsedConfig.csd0) ||
                    !prevCfg.pps.contentEquals(parsedConfig.pps)
                )

            val streamChanged = VideoFormatUtils.shouldRecreateForStreamChange(
                hasCodec = codec != null,
                activeIsHevc = activeIsHevc,
                incomingIsHevc = isHevc,
                incomingWidth = frame.width,
                incomingHeight = frame.height,
                configuredInputWidth = configuredInputWidth,
                configuredInputHeight = configuredInputHeight,
                incomingColorMask = colorMask,
                activeFlags = activeFlags,
                configChanged = configChanged,
                hasParsedConfig = parsedConfig != null,
            )

            if (parsedConfig != null) {
                lastConfig = parsedConfig
            }

            if (streamChanged) {
                val cfg = lastConfig
                if (cfg == null || cfg.isHevc != isHevc) {
                    pendingQueue.poll()
                    watchdog.waitingForKeyframe = true
                    if (watchdog.shouldRetryKeyframe()) {
                        requestKeyframeOnDecodeThread(isYuv444)
                    }
                    continue
                }
                val w = if (frame.width > 0) frame.width else maxOf(configuredInputWidth, 1280)
                val h = if (frame.height > 0) frame.height else maxOf(configuredInputHeight, 720)
                if (!configureCodecOnDecodeThread(targetSurface, cfg, w, h, colorMask, isHdr10)) {
                    pendingQueue.poll()
                    releaseCodecOnDecodeThread()
                    watchdog.resetForCodecRecreate()
                    when (watchdog.onConfigFailed(isYuv444)) {
                        DecodeFailureAction.FALLBACK_YUV444 -> onYuv444Fallback?.invoke()
                        DecodeFailureAction.REQUEST_KEYFRAME, DecodeFailureAction.RESET_AND_KEYFRAME -> {
                            if (watchdog.shouldRetryKeyframe()) requestKeyframeOnDecodeThread(isYuv444)
                        }
                        DecodeFailureAction.NONE -> Unit
                    }
                    return
                }
                activeIsHevc = isHevc
                configuredInputWidth = w
                configuredInputHeight = h
                activeFlags = colorMask
                if (outputDisplayWidth <= 0 || outputDisplayHeight <= 0) {
                    outputDisplayWidth = w
                    outputDisplayHeight = h
                }
                watchdog.waitingForKeyframe = true
                onSizeChanged(w, h, isHdr10, isHevc)
                // Wait for async MediaCodec.Callback.onInputBufferAvailable to deliver the first input slot.
                break
            }

            if (watchdog.waitingForKeyframe && !isKey) {
                pendingQueue.poll()
                if (watchdog.shouldRetryKeyframe()) {
                    requestKeyframeOnDecodeThread(isYuv444)
                }
                continue
            }

            val mc = codec ?: break
            if (availableInputIndices.isEmpty()) {
                if (pendingQueue.size() >= MAX_PENDING_FRAMES && watchdog.onInputStarvation()) {
                    val activeYuv444 = (activeFlags and StrataProtocolConstants.VIDEO_FLAG_YUV444) != 0
                    val zeroOutputs = currentCodecOutputCount == 0
                    releaseCodecOnDecodeThread()
                    watchdog.resetForCodecRecreate()
                    if (activeYuv444 && zeroOutputs) {
                        onYuv444Fallback?.invoke()
                    } else {
                        onNeedKeyframe()
                    }
                }
                break
            }

            val consumed = pendingQueue.poll() ?: break
            val inputIndex = availableInputIndices.removeFirst()
            queueFrameToCodecOnDecodeThread(mc, inputIndex, consumed, isKey)
        }
    }

    private fun queueFrameToCodecOnDecodeThread(
        mc: MediaCodec,
        inputIndex: Int,
        frame: PendingVideoFrame,
        isKey: Boolean,
    ) {
        val nowNs = System.nanoTime()
        if (lastEnqueueNs > 0L) {
            val dt = nowNs - lastEnqueueNs
            if (dt in 6_666_667L..66_666_667L) {
                expectedFrameIntervalNs = ((expectedFrameIntervalNs * 0.85) + (dt * 0.15)).toLong()
            }
        }
        lastEnqueueNs = nowNs

        try {
            val buf = mc.getInputBuffer(inputIndex)
            if (buf != null && buf.capacity() >= frame.data.size) {
                buf.clear()
                buf.put(frame.data)
                if (ptsSubmitNs.size >= 64) {
                    val oldestKey = ptsSubmitNs.entries.firstOrNull()?.key
                    if (oldestKey != null) ptsSubmitNs.remove(oldestKey)
                }
                ptsSubmitNs[frame.ptsUs] = nowNs
                if (currentCodecFirstInputAtMs == 0L) {
                    currentCodecFirstInputAtMs = System.currentTimeMillis()
                }
                val codecFlags = if (isKey) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                mc.queueInputBuffer(inputIndex, 0, frame.data.size, frame.ptsUs, codecFlags)
                watchdog.waitingForKeyframe = false
                if (currentCodecOutputCount == 0) {
                    scheduleStallWatchOnDecodeThread()
                }
            } else {
                mc.queueInputBuffer(inputIndex, 0, 0, 0, 0)
            }
        } catch (_: Throwable) {
            handleCodecErrorOnDecodeThread()
        }
    }

    private fun checkSilentStallOnDecodeThread() {
        if (released || decodeSuspended || watchdog.decodeSuspended) return
        if (codec == null || currentCodecOutputCount > 0) return
        val firstAt = currentCodecFirstInputAtMs
        if (firstAt == 0L) return

        val elapsed = System.currentTimeMillis() - firstAt
        val activeYuv444 = (activeFlags and StrataProtocolConstants.VIDEO_FLAG_YUV444) != 0
        if (activeYuv444 && (currentCodecKeyframeReqs >= 2 || elapsed >= YUV444_SILENT_DROP_TIMEOUT_MS)) {
            releaseCodecOnDecodeThread()
            watchdog.resetForCodecRecreate()
            onYuv444Fallback?.invoke()
            return
        }
        if (elapsed >= DecoderWatchdogState.STALL_TIMEOUT_MS) {
            if (activeYuv444) {
                if (watchdog.shouldRetryKeyframe()) {
                    requestKeyframeOnDecodeThread(true)
                }
            } else if (watchdog.onInputQueuedWithoutOutput()) {
                releaseCodecOnDecodeThread()
                watchdog.resetForCodecRecreate()
                onNeedKeyframe()
                return
            }
        }
        scheduleStallWatchOnDecodeThread()
    }

    private fun requestKeyframeOnDecodeThread(isYuv444: Boolean) {
        if (isYuv444) {
            currentCodecKeyframeReqs++
        }
        onNeedKeyframe()
    }

    private fun handleCodecErrorOnDecodeThread() {
        val activeYuv444 = (activeFlags and StrataProtocolConstants.VIDEO_FLAG_YUV444) != 0
        // Immediately release dead MediaCodec on the 1st CodecException.
        releaseCodecOnDecodeThread()
        val action = watchdog.onDecodeException(activeYuv444)
        watchdog.resetForCodecRecreate()
        when (action) {
            DecodeFailureAction.FALLBACK_YUV444 -> onYuv444Fallback?.invoke()
            DecodeFailureAction.RESET_AND_KEYFRAME,
            DecodeFailureAction.REQUEST_KEYFRAME,
            DecodeFailureAction.NONE,
            -> onNeedKeyframe()
        }
    }

    private fun createCodecCallback(gen: Long): MediaCodec.Callback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(mc: MediaCodec, index: Int) {
            if (gen != activeCodecGen || codec !== mc || released || decodeSuspended) return
            availableInputIndices.addLast(index)
            drainPendingOnDecodeThread()
        }

        override fun onOutputBufferAvailable(mc: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
            if (gen != activeCodecGen || codec !== mc || released || decodeSuspended) {
                runCatching { mc.releaseOutputBuffer(index, false) }
                return
            }
            if ((info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0 || info.size <= 0) {
                runCatching { mc.releaseOutputBuffer(index, false) }
                return
            }

            val submitNs = ptsSubmitNs.remove(info.presentationTimeUs)
            val renderOk = runCatching {
                if (framePacingMode == FramePacingMode.SMOOTH) {
                    val nowNs = System.nanoTime()
                    val minNextNs = lastRenderTimestampNs + (expectedFrameIntervalNs * 0.72).toLong()
                    val targetNs = minOf(maxOf(nowNs, minNextNs), nowNs + expectedFrameIntervalNs)
                    lastRenderTimestampNs = targetNs
                    mc.releaseOutputBuffer(index, targetNs)
                } else {
                    lastRenderTimestampNs = System.nanoTime()
                    mc.releaseOutputBuffer(index, true)
                }
                true
            }.getOrDefault(false)

            if (!renderOk) {
                handleCodecErrorOnDecodeThread()
                return
            }

            currentCodecOutputCount++
            currentCodecKeyframeReqs = 0
            currentCodecFirstInputAtMs = 0L
            cancelStallWatchOnDecodeThread()
            watchdog.onDecodedOutput()

            if (!firstFrameNotified) {
                firstFrameNotified = true
                onFirstFramePresented?.invoke()
            }

            val nowNs = System.nanoTime()
            if (submitNs != null) {
                val elapsedMs = ((nowNs - submitNs) / 1_000_000.0).coerceAtLeast(0.0)
                emaDecodeMs = if (emaDecodeMs == 0.0) elapsedMs else (emaDecodeMs * 0.8 + elapsedMs * 0.2)
            }
            frameCounter++
            val windowSec = (nowNs - statsWindowStartNs) / 1_000_000_000.0
            if (windowSec >= 0.5) {
                val fps = frameCounter / windowSec
                frameCounter = 0
                statsWindowStartNs = nowNs
                onStatsSample(fps, emaDecodeMs)
            }
        }

        override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) {
            if (gen != activeCodecGen || codec !== mc || released) return
            handleCodecErrorOnDecodeThread()
        }

        override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) {
            if (gen != activeCodecGen || codec !== mc || released) return
            val displaySize = VideoFormatUtils.extractDisplaySize(format) ?: return
            val (dispW, dispH) = displaySize
            // NEVER overwrite configuredInputWidth / configuredInputHeight with padded output size (e.g. 1088).
            if (dispW > 0 && dispH > 0 && (dispW != outputDisplayWidth || dispH != outputDisplayHeight)) {
                outputDisplayWidth = dispW
                outputDisplayHeight = dispH
                onSizeChanged(
                    dispW,
                    dispH,
                    (activeFlags and StrataProtocolConstants.VIDEO_FLAG_HDR10) != 0,
                    activeIsHevc,
                )
            }
        }
    }

    private fun buildFormat(
        mime: String,
        config: CodecConfigData,
        width: Int,
        height: Int,
        colorMask: Int,
        isHdr10: Boolean,
        minimal: Boolean,
    ): MediaFormat = MediaFormat.createVideoFormat(mime, width, height).apply {
        for ((key, bytes) in VideoFormatUtils.buildCsdEntries(config)) {
            setByteBuffer(key, ByteBuffer.wrap(bytes))
        }
        if (!minimal) {
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            if (isHdr10 && config.isHevc) {
                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_ST2084)
            } else {
                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
            }
            val fullRange = (colorMask and StrataProtocolConstants.VIDEO_FLAG_FULL_RANGE) != 0
            setInteger(
                MediaFormat.KEY_COLOR_RANGE,
                if (fullRange) MediaFormat.COLOR_RANGE_FULL else MediaFormat.COLOR_RANGE_LIMITED,
            )
            // Vendor low-latency hints wrapped safely for cross-SoC stability.
            runCatching { setInteger(MediaFormat.KEY_OPERATING_RATE, Short.MAX_VALUE.toInt()) }
            runCatching { setInteger("vendor.qti-ext-dec-low-latency.enable", 1) }
            runCatching { setInteger("vendor.rtc-ext-dec-low-latency.enable", 1) }
        }
    }

    private fun tryStartDecoder(
        codecFactory: () -> MediaCodec,
        targetSurface: Surface,
        format: MediaFormat,
    ): Boolean {
        val gen = ++activeCodecGen
        val cb = createCodecCallback(gen)
        var created: MediaCodec? = null
        return try {
            created = codecFactory()
            created.setCallback(cb, decodeHandler)
            created.configure(format, targetSurface, null, 0)
            created.start()
            codec = created
            true
        } catch (_: Throwable) {
            runCatching { created?.release() }
            if (codec === created) codec = null
            false
        }
    }

    private fun configureCodecOnDecodeThread(
        targetSurface: Surface,
        config: CodecConfigData,
        width: Int,
        height: Int,
        colorMask: Int,
        isHdr10: Boolean,
    ): Boolean {
        releaseCodecOnDecodeThread()
        val mime = if (config.isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val preferredName = VideoDecoderCapabilities.findPreferredDecoder(mime, isHdr10)
            ?: if (isHdr10) VideoDecoderCapabilities.findPreferredDecoder(mime, false) else null

        val primaryFormat = buildFormat(mime, config, width, height, colorMask, isHdr10, minimal = false)
        val startedPrimary = if (preferredName != null) {
            tryStartDecoder({ MediaCodec.createByCodecName(preferredName) }, targetSurface, primaryFormat)
        } else {
            tryStartDecoder({ MediaCodec.createDecoderByType(mime) }, targetSurface, primaryFormat)
        }
        if (startedPrimary) return true

        // Retry with clean minimal MediaFormat (no vendor keys / KEY_OPERATING_RATE).
        val minimalFormat = buildFormat(mime, config, width, height, colorMask, isHdr10, minimal = true)
        return tryStartDecoder({ MediaCodec.createDecoderByType(mime) }, targetSurface, minimalFormat)
    }

    private fun recreateOnDecodeThread(requestKeyframe: Boolean): Boolean {
        val targetSurface = surface?.takeIf { it.isValid } ?: return false
        val cfg = lastConfig
        releaseCodecOnDecodeThread()
        if (cfg != null && configuredInputWidth > 0 && configuredInputHeight > 0) {
            configureCodecOnDecodeThread(
                targetSurface,
                cfg,
                configuredInputWidth,
                configuredInputHeight,
                activeFlags,
                (activeFlags and StrataProtocolConstants.VIDEO_FLAG_HDR10) != 0,
            )
        }
        watchdog.resetForCodecRecreate()
        val needKf = if (requestKeyframe) watchdog.shouldRetryKeyframe() else false
        if (needKf) {
            onNeedKeyframe()
        }
        return needKf
    }

    private fun releaseCodecOnDecodeThread() {
        activeCodecGen++
        cancelStallWatchOnDecodeThread()
        availableInputIndices.clear()
        ptsSubmitNs.clear()
        currentCodecOutputCount = 0
        currentCodecKeyframeReqs = 0
        currentCodecFirstInputAtMs = 0L
        val existing = codec ?: return
        codec = null
        runCatching { existing.stop() }
        runCatching { existing.release() }
    }

    companion object {
        private const val MAX_PENDING_FRAMES = 6
        private const val STALL_WATCH_INTERVAL_MS = 450L
        private const val YUV444_SILENT_DROP_TIMEOUT_MS = 1800L
    }
}

object RenderedVideoViewport {
    fun computeBaseRect(
        viewW: Float,
        viewH: Float,
        videoW: Int,
        videoH: Int,
        mode: AspectScaleMode,
    ): FloatArray {
        if (viewW <= 0f || viewH <= 0f || videoW <= 0 || videoH <= 0) {
            return floatArrayOf(0f, 0f, viewW.coerceAtLeast(1f), viewH.coerceAtLeast(1f))
        }
        val scaleX = viewW / videoW.toFloat()
        val scaleY = viewH / videoH.toFloat()
        val scale = if (mode == AspectScaleMode.FILL) max(scaleX, scaleY) else min(scaleX, scaleY)
        val drawW = videoW * scale
        val drawH = videoH * scale
        val left = (viewW - drawW) * 0.5f
        val top = (viewH - drawH) * 0.5f
        return floatArrayOf(left, top, left + drawW, top + drawH)
    }

    fun computeRenderedRect(
        viewW: Float,
        viewH: Float,
        videoW: Int,
        videoH: Int,
        mode: AspectScaleMode,
        zoom: Float,
        panX: Float,
        panY: Float,
    ): FloatArray {
        val base = computeBaseRect(viewW, viewH, videoW, videoH, mode)
        val cx = viewW * 0.5f
        val cy = viewH * 0.5f
        val z = zoom.coerceIn(1f, 5f)
        val left = (base[0] - cx) * z + cx + panX
        val top = (base[1] - cy) * z + cy + panY
        val right = (base[2] - cx) * z + cx + panX
        val bottom = (base[3] - cy) * z + cy + panY
        return floatArrayOf(left, top, right, bottom)
    }

    fun computeNormalizedRect(
        viewW: Float,
        viewH: Float,
        videoW: Int,
        videoH: Int,
        mode: AspectScaleMode,
        zoom: Float,
        panX: Float,
        panY: Float,
    ): FloatArray {
        if (viewW <= 0f || viewH <= 0f) return floatArrayOf(0f, 0f, 1f, 1f)
        val px = computeRenderedRect(viewW, viewH, videoW, videoH, mode, zoom, panX, panY)
        return floatArrayOf(px[0] / viewW, px[1] / viewH, px[2] / viewW, px[3] / viewH)
    }

    fun computeTextureTransformMatrix(
        viewW: Float,
        viewH: Float,
        videoW: Int,
        videoH: Int,
        mode: AspectScaleMode,
        zoom: Float,
        panX: Float,
        panY: Float,
        outMatrix: Matrix = Matrix(),
    ): Matrix {
        outMatrix.reset()
        if (viewW <= 0f || viewH <= 0f) return outMatrix
        val base = computeBaseRect(viewW, viewH, videoW, videoH, mode)
        val drawW = (base[2] - base[0]).coerceAtLeast(1f)
        val drawH = (base[3] - base[1]).coerceAtLeast(1f)
        val z = zoom.coerceIn(1f, 5f)
        val sx = (drawW / viewW) * z
        val sy = (drawH / viewH) * z
        val cx = viewW * 0.5f
        val cy = viewH * 0.5f
        outMatrix.setScale(sx, sy, cx, cy)
        outMatrix.postTranslate(panX, panY)
        return outMatrix
    }
}

fun fitAspectRect(
    viewW: Float,
    viewH: Float,
    videoW: Int,
    videoH: Int,
    mode: AspectScaleMode,
): FloatArray = RenderedVideoViewport.computeBaseRect(viewW, viewH, videoW, videoH, mode)
