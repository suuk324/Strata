package com.strata.remote

import android.graphics.Matrix
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.view.Surface
import java.nio.ByteBuffer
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
    private data class SizeNotice(
        val width: Int,
        val height: Int,
        val hdr10: Boolean,
        val isHevc: Boolean,
    )

    private val lock = Any()
    private val decodeThread = HandlerThread("StrataVideoDecode").apply { start() }
    private val decodeHandler = Handler(decodeThread.looper)
    private val watchdog = DecoderWatchdogState()

    @Volatile
    var framePacingMode: FramePacingMode = FramePacingMode.ULTRA_LOW_LATENCY

    @Volatile
    private var surface: Surface? = null
    private var codec: MediaCodec? = null
    private var activeIsHevc = true
    private var activeWidth = 0
    private var activeHeight = 0
    private var activeFlags = 0
    private var lastConfig: CodecConfigData? = null
    private var firstFrameNotified = false

    private var frameCounter = 0
    private var statsWindowStartNs = System.nanoTime()
    private var emaDecodeMs = 0.0
    private var lastEnqueueNs = 0L
    private var expectedFrameIntervalNs = 16_666_667L
    private var lastRenderTimestampNs = 0L

    fun attachSurface(newSurface: Surface) {
        var shouldNeedKeyframe = false
        synchronized(lock) {
            surface = newSurface
            firstFrameNotified = false
            shouldNeedKeyframe = recreateLocked(requestKeyframe = true)
        }
        if (shouldNeedKeyframe) {
            onNeedKeyframe()
        }
    }

    fun detachSurface() {
        synchronized(lock) {
            surface = null
            releaseCodecLocked()
            watchdog.resetForCodecRecreate()
        }
    }

    fun setDecodeSuspended(suspended: Boolean) {
        var shouldNeedKeyframe = false
        synchronized(lock) {
            if (watchdog.decodeSuspended == suspended) return
            watchdog.decodeSuspended = suspended
            releaseCodecLocked()
            watchdog.resetForCodecRecreate()
            if (!suspended) {
                shouldNeedKeyframe = watchdog.shouldRetryKeyframe()
            }
        }
        if (shouldNeedKeyframe) {
            onNeedKeyframe()
        }
    }

    fun resetForRecovery() {
        var shouldNeedKeyframe = false
        synchronized(lock) {
            firstFrameNotified = false
            releaseCodecLocked()
            watchdog.resetForCodecRecreate()
            shouldNeedKeyframe = watchdog.shouldRetryKeyframe()
        }
        if (shouldNeedKeyframe) {
            onNeedKeyframe()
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
        if (data.isEmpty() || watchdog.decodeSuspended) return
        val isHevc = codecId == StrataProtocolConstants.VIDEO_CODEC_HEVC
        val isKey = (flags and StrataProtocolConstants.VIDEO_FLAG_KEYFRAME) != 0 ||
            NalParser.isIdrAccessUnit(data, isHevc)
        val isHdr10 = (flags and StrataProtocolConstants.VIDEO_FLAG_HDR10) != 0
        val colorMask = flags and (
            StrataProtocolConstants.VIDEO_FLAG_FULL_RANGE or
                StrataProtocolConstants.VIDEO_FLAG_HDR10 or
                StrataProtocolConstants.VIDEO_FLAG_YUV444
            )

        decodeHandler.post {
            decodeOnWorker(data, isKey, isHevc, isHdr10, colorMask, ptsUs, width, height)
        }
    }

    fun release() {
        synchronized(lock) {
            surface = null
            releaseCodecLocked()
            watchdog.resetForCodecRecreate()
        }
        decodeThread.quitSafely()
    }

    private fun decodeOnWorker(
        data: ByteArray,
        isKey: Boolean,
        isHevc: Boolean,
        isHdr10: Boolean,
        colorMask: Int,
        ptsUs: Long,
        width: Int,
        height: Int,
    ) {
        var pendingSize: SizeNotice? = null
        var pendingStats: Pair<Double, Double>? = null
        var triggerNeedKeyframe = false
        var triggerYuv444Fallback = false
        var triggerFirstFrame = false

        synchronized(lock) {
            if (watchdog.decodeSuspended) return
            val targetSurface = surface?.takeIf { it.isValid } ?: return
            val isYuv444 = (colorMask and StrataProtocolConstants.VIDEO_FLAG_YUV444) != 0

            val parsedConfig = if (isHevc) {
                NalParser.extractHevcConfig(data)
            } else {
                NalParser.extractAvcConfig(data)
            }

            val configChanged = parsedConfig != null && (
                lastConfig == null ||
                    lastConfig?.isHevc != parsedConfig.isHevc ||
                    !lastConfig!!.csd0.contentEquals(parsedConfig.csd0)
                )
            val streamChanged = codec == null ||
                activeIsHevc != isHevc ||
                (width > 0 && height > 0 && (width != activeWidth || height != activeHeight)) ||
                (colorMask != activeFlags && parsedConfig != null) ||
                configChanged

            if (parsedConfig != null) {
                lastConfig = parsedConfig
            }

            if (streamChanged) {
                val cfg = lastConfig
                if (cfg == null || cfg.isHevc != isHevc) {
                    watchdog.waitingForKeyframe = true
                    triggerNeedKeyframe = watchdog.shouldRetryKeyframe()
                    // Dispatch outside lock below
                    return@synchronized
                }
                val w = if (width > 0) width else maxOf(activeWidth, 1280)
                val h = if (height > 0) height else maxOf(activeHeight, 720)
                if (!configureCodecLocked(targetSurface, cfg, w, h, colorMask, isHdr10)) {
                    releaseCodecLocked()
                    watchdog.resetForCodecRecreate()
                    when (watchdog.onConfigFailed(isYuv444)) {
                        DecodeFailureAction.FALLBACK_YUV444 -> triggerYuv444Fallback = true
                        DecodeFailureAction.REQUEST_KEYFRAME, DecodeFailureAction.RESET_AND_KEYFRAME -> {
                            triggerNeedKeyframe = watchdog.shouldRetryKeyframe()
                        }
                        DecodeFailureAction.NONE -> Unit
                    }
                    return@synchronized
                }
                activeIsHevc = isHevc
                activeWidth = w
                activeHeight = h
                activeFlags = colorMask
                watchdog.waitingForKeyframe = true
                pendingSize = SizeNotice(w, h, isHdr10, isHevc)
            }

            if (watchdog.waitingForKeyframe && !isKey) {
                triggerNeedKeyframe = watchdog.shouldRetryKeyframe()
                return@synchronized
            }

            val mc = codec ?: return
            val startNs = System.nanoTime()
            if (lastEnqueueNs > 0L) {
                val dt = startNs - lastEnqueueNs
                if (dt in 6_666_667L..66_666_667L) {
                    expectedFrameIntervalNs = ((expectedFrameIntervalNs * 0.85) + (dt * 0.15)).toLong()
                }
            }
            lastEnqueueNs = startNs

            try {
                var inputIndex = mc.dequeueInputBuffer(12_000)
                var producedOutput = false
                if (inputIndex < 0) {
                    val (fmtSize, stats, outCount) = drainOutputLocked(mc, startNs)
                    if (fmtSize != null) pendingSize = fmtSize
                    if (stats != null) pendingStats = stats
                    if (outCount > 0) producedOutput = true
                    inputIndex = mc.dequeueInputBuffer(2_000)
                }

                if (inputIndex < 0) {
                    if (watchdog.onInputStarvation()) {
                        releaseCodecLocked()
                        watchdog.resetForCodecRecreate()
                        triggerNeedKeyframe = true
                    }
                } else {
                    val buf = mc.getInputBuffer(inputIndex)
                    if (buf != null && buf.capacity() >= data.size) {
                        buf.clear()
                        buf.put(data)
                        val codecFlags = if (isKey) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
                        mc.queueInputBuffer(inputIndex, 0, data.size, ptsUs, codecFlags)
                        watchdog.waitingForKeyframe = false
                    } else {
                        mc.queueInputBuffer(inputIndex, 0, 0, 0, 0)
                    }
                    val (fmtSize, stats, outCount) = drainOutputLocked(mc, startNs)
                    if (fmtSize != null) pendingSize = fmtSize
                    if (stats != null) pendingStats = stats
                    if (outCount > 0) producedOutput = true

                    if (producedOutput) {
                        watchdog.onDecodedOutput()
                        if (!firstFrameNotified) {
                            firstFrameNotified = true
                            triggerFirstFrame = true
                        }
                    } else if (watchdog.onInputQueuedWithoutOutput()) {
                        releaseCodecLocked()
                        watchdog.resetForCodecRecreate()
                        triggerNeedKeyframe = true
                    }
                }
            } catch (_: Throwable) {
                val activeYuv444 = (activeFlags and StrataProtocolConstants.VIDEO_FLAG_YUV444) != 0
                when (watchdog.onDecodeException(activeYuv444)) {
                    DecodeFailureAction.FALLBACK_YUV444 -> {
                        releaseCodecLocked()
                        watchdog.resetForCodecRecreate()
                        triggerYuv444Fallback = true
                    }
                    DecodeFailureAction.RESET_AND_KEYFRAME -> {
                        releaseCodecLocked()
                        watchdog.resetForCodecRecreate()
                        triggerNeedKeyframe = true
                    }
                    DecodeFailureAction.REQUEST_KEYFRAME -> {
                        triggerNeedKeyframe = true
                    }
                    DecodeFailureAction.NONE -> Unit
                }
            }
        }

        // Dispatch all external callbacks strictly OUTSIDE synchronized(lock) to avoid lock-inversion deadlocks.
        pendingSize?.let { sz ->
            onSizeChanged(sz.width, sz.height, sz.hdr10, sz.isHevc)
        }
        pendingStats?.let { (fps, ms) ->
            onStatsSample(fps, ms)
        }
        if (triggerFirstFrame) {
            onFirstFramePresented?.invoke()
        }
        if (triggerYuv444Fallback) {
            onYuv444Fallback?.invoke()
        } else if (triggerNeedKeyframe) {
            onNeedKeyframe()
        }
    }

    private data class DrainResult(
        val formatChangedSize: SizeNotice?,
        val statsSample: Pair<Double, Double>?,
        val outputFrames: Int,
    )

    private fun drainOutputLocked(mc: MediaCodec, submitNs: Long): DrainResult {
        val info = MediaCodec.BufferInfo()
        var formatSize: SizeNotice? = null
        var statsSample: Pair<Double, Double>? = null
        var outputFrames = 0

        while (true) {
            val outIndex = mc.dequeueOutputBuffer(info, 0)
            when {
                outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                    val fmt = mc.outputFormat
                    val w = fmt.getInteger(MediaFormat.KEY_WIDTH)
                    val h = fmt.getInteger(MediaFormat.KEY_HEIGHT)
                    if (w > 0 && h > 0 && (w != activeWidth || h != activeHeight)) {
                        activeWidth = w
                        activeHeight = h
                        formatSize = SizeNotice(
                            width = w,
                            height = h,
                            hdr10 = (activeFlags and StrataProtocolConstants.VIDEO_FLAG_HDR10) != 0,
                            isHevc = activeIsHevc,
                        )
                    }
                }
                outIndex >= 0 -> {
                    if (framePacingMode == FramePacingMode.SMOOTH) {
                        val nowNs = System.nanoTime()
                        val minNextNs = lastRenderTimestampNs + (expectedFrameIntervalNs * 0.72).toLong()
                        val targetNs = minOf(maxOf(nowNs, minNextNs), nowNs + expectedFrameIntervalNs)
                        lastRenderTimestampNs = targetNs
                        mc.releaseOutputBuffer(outIndex, targetNs)
                    } else {
                        lastRenderTimestampNs = System.nanoTime()
                        mc.releaseOutputBuffer(outIndex, true)
                    }
                    outputFrames++
                    val elapsedMs = (System.nanoTime() - submitNs) / 1_000_000.0
                    emaDecodeMs = if (emaDecodeMs == 0.0) elapsedMs else (emaDecodeMs * 0.8 + elapsedMs * 0.2)
                    frameCounter++
                    val nowNs = System.nanoTime()
                    val windowSec = (nowNs - statsWindowStartNs) / 1_000_000_000.0
                    if (windowSec >= 0.5) {
                        val fps = frameCounter / windowSec
                        frameCounter = 0
                        statsWindowStartNs = nowNs
                        statsSample = fps to emaDecodeMs
                    }
                }
                else -> break
            }
        }
        return DrainResult(formatSize, statsSample, outputFrames)
    }

    private fun configureCodecLocked(
        targetSurface: Surface,
        config: CodecConfigData,
        width: Int,
        height: Int,
        colorMask: Int,
        isHdr10: Boolean,
    ): Boolean {
        releaseCodecLocked()
        val mime = if (config.isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val preferredName = VideoDecoderCapabilities.findPreferredDecoder(mime, isHdr10)
            ?: if (isHdr10) VideoDecoderCapabilities.findPreferredDecoder(mime, false) else null

        val format = MediaFormat.createVideoFormat(mime, width, height).apply {
            setByteBuffer("csd-0", ByteBuffer.wrap(config.csd0))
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

        return try {
            val created = if (preferredName != null) {
                MediaCodec.createByCodecName(preferredName)
            } else {
                MediaCodec.createDecoderByType(mime)
            }
            created.configure(format, targetSurface, null, 0)
            created.start()
            codec = created
            true
        } catch (_: Throwable) {
            runCatching {
                val fallback = MediaCodec.createDecoderByType(mime)
                fallback.configure(format, targetSurface, null, 0)
                fallback.start()
                codec = fallback
                true
            }.getOrDefault(false)
        }
    }

    private fun recreateLocked(requestKeyframe: Boolean): Boolean {
        val targetSurface = surface?.takeIf { it.isValid } ?: return false
        val cfg = lastConfig
        releaseCodecLocked()
        if (cfg != null && activeWidth > 0 && activeHeight > 0) {
            configureCodecLocked(
                targetSurface,
                cfg,
                activeWidth,
                activeHeight,
                activeFlags,
                (activeFlags and StrataProtocolConstants.VIDEO_FLAG_HDR10) != 0,
            )
        }
        watchdog.resetForCodecRecreate()
        return if (requestKeyframe) watchdog.shouldRetryKeyframe() else false
    }

    private fun releaseCodecLocked() {
        val existing = codec ?: return
        codec = null
        runCatching { existing.stop() }
        runCatching { existing.release() }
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
