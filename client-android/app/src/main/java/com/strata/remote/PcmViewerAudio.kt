package com.strata.remote

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Process
import android.util.Log
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock

/**
 * Pure-Kotlin bounded jitter-smoothing PCM ring buffer supporting:
 * - 30ms pre-roll before starting/resuming playback (with 3ms raised-cosine fade-in from 0)
 * - Adaptive LAN (~70ms max, 40ms trim target) / WAN (~110ms max, 60ms trim target) bounds
 * - Smooth 3ms crossfade when trimming excess buffered audio (zero slice pops)
 * - Smooth 3ms fade-out on underrun back to zero (zero hardware click)
 */
internal class PcmJitterRingBuffer(
    val sampleRate: Int = 48_000,
    val channels: Int = 2,
) {
    companion object {
        const val PREROLL_MS = 30
        const val FADE_MS = 3
        const val LAN_MAX_MS = 70
        const val LAN_TARGET_MS = 40
        const val WAN_MAX_MS = 110
        const val WAN_TARGET_MS = 60
    }

    val prerollFrames: Int = (sampleRate * PREROLL_MS) / 1000
    val fadeFrames: Int = max(1, (sampleRate * FADE_MS) / 1000)
    private val capacityFrames: Int = (sampleRate * 160) / 1000 // physical ring >= WAN_MAX_MS
    private val ring = ShortArray(capacityFrames * channels)

    private var readFrame = 0
    private var writeFrame = 0
    private var bufferedFrames = 0

    var primed: Boolean = false
        private set

    var adaptiveMaxFrames: Int = (sampleRate * LAN_MAX_MS) / 1000
        private set
    var adaptiveTrimTargetFrames: Int = (sampleRate * LAN_TARGET_MS) / 1000
        private set

    private var fadeInRemainingFrames = 0
    private var lastSample = ShortArray(channels)

    val availableFrames: Int
        get() = bufferedFrames

    val isWanMode: Boolean
        get() = adaptiveMaxFrames > (sampleRate * LAN_MAX_MS) / 1000

    fun setAdaptiveTargets(isWanOrRelay: Boolean) {
        if (isWanOrRelay) {
            adaptiveMaxFrames = (sampleRate * WAN_MAX_MS) / 1000
            adaptiveTrimTargetFrames = (sampleRate * WAN_TARGET_MS) / 1000
        } else {
            adaptiveMaxFrames = (sampleRate * LAN_MAX_MS) / 1000
            adaptiveTrimTargetFrames = (sampleRate * LAN_TARGET_MS) / 1000
        }
    }

    fun clear() {
        readFrame = 0
        writeFrame = 0
        bufferedFrames = 0
        primed = false
        fadeInRemainingFrames = 0
        lastSample.fill(0)
    }

    fun pushShorts(samples: ShortArray, sampleCount: Int = samples.size) {
        val frames = sampleCount / channels
        if (frames <= 0) return

        // If a single push exceeds physical ring capacity, keep only its latest portion.
        var srcFrameStart = 0
        var copyFrames = frames
        if (copyFrames > capacityFrames) {
            srcFrameStart = copyFrames - capacityFrames
            copyFrames = capacityFrames
            clear()
        }

        // Make room if appending would exceed physical ring capacity.
        if (bufferedFrames + copyFrames > capacityFrames) {
            val needDrop = (bufferedFrames + copyFrames) - capacityFrames
            dropOldestFramesSmooth(needDrop)
        }

        for (f in 0 until copyFrames) {
            val srcBase = (srcFrameStart + f) * channels
            val dstBase = writeFrame * channels
            for (c in 0 until channels) {
                ring[dstBase + c] = samples[srcBase + c]
            }
            writeFrame = (writeFrame + 1) % capacityFrames
        }
        bufferedFrames += copyFrames

        // Adaptive overflow trim down to target latency with 3ms raised-cosine crossfade.
        if (bufferedFrames > adaptiveMaxFrames) {
            val dropFrames = bufferedFrames - adaptiveTrimTargetFrames
            dropOldestFramesSmooth(dropFrames)
        }
    }

    private fun dropOldestFramesSmooth(dropFramesReq: Int) {
        val dropFrames = dropFramesReq.coerceIn(0, bufferedFrames)
        if (dropFrames <= 0) return

        if (bufferedFrames - dropFrames <= fadeFrames || dropFrames < fadeFrames) {
            readFrame = (readFrame + dropFrames) % capacityFrames
            bufferedFrames -= dropFrames
            if (bufferedFrames == 0) {
                writeFrame = readFrame
            }
            return
        }

        // Crossfade the dropped edge (at readFrame) into the kept resume region (at readFrame + dropFrames).
        val newRead = (readFrame + dropFrames) % capacityFrames
        val xfade = min(fadeFrames, bufferedFrames - dropFrames)
        for (f in 0 until xfade) {
            val oldPos = ((readFrame + f) % capacityFrames) * channels
            val newPos = ((newRead + f) % capacityFrames) * channels
            // Raised cosine gain from 0 -> 1 for new signal
            val t = (f + 1).toDouble() / (xfade + 1).toDouble()
            val wNew = 0.5 * (1.0 - cos(PI * t))
            val wOld = 1.0 - wNew
            for (c in 0 until channels) {
                val mixed = ring[oldPos + c] * wOld + ring[newPos + c] * wNew
                ring[newPos + c] = mixed.roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
            }
        }
        readFrame = newRead
        bufferedFrames -= dropFrames
    }

    /**
     * Reads up to [requestedFrames] stereo frames into [out].
     * Returns the number of stereo frames written to [out]:
     * - While waiting for initial 30ms pre-roll: returns 0.
     * - When primed and samples exist: reads available frames (up to requestedFrames), applying
     *   a 3ms fade-in from zero if starting/resuming from pre-roll.
     * - When primed and buffer becomes empty (underrun): resets `primed = false`, emits a 3ms
     *   fade-out ramp from [lastSample] to 0 into [out], and returns `fadeFrames` so AudioTrack
     *   decays cleanly without popping.
     */
    fun drainFrames(out: ShortArray, requestedFrames: Int): Int {
        if (!primed) {
            if (bufferedFrames < prerollFrames) {
                return 0
            }
            primed = true
            fadeInRemainingFrames = fadeFrames
        }

        if (bufferedFrames == 0) {
            primed = false
            fadeInRemainingFrames = 0
            val hadNonZero = lastSample.any { abs(it.toInt()) > 4 }
            if (!hadNonZero) {
                lastSample.fill(0)
                return 0
            }
            val rampFrames = min(fadeFrames, requestedFrames)
            for (f in 0 until rampFrames) {
                val t = (f + 1).toDouble() / (rampFrames + 1).toDouble()
                val gain = 0.5 * (1.0 + cos(PI * t)) // 1 -> 0 smooth decay
                val outBase = f * channels
                for (c in 0 until channels) {
                    out[outBase + c] = (lastSample[c] * gain).roundToInt()
                        .coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
                }
            }
            lastSample.fill(0)
            return rampFrames
        }

        val toCopy = min(requestedFrames, bufferedFrames)
        for (f in 0 until toCopy) {
            val srcBase = readFrame * channels
            val outBase = f * channels
            val gain = if (fadeInRemainingFrames > 0) {
                val done = fadeFrames - fadeInRemainingFrames
                fadeInRemainingFrames--
                val t = (done + 1).toDouble() / (fadeFrames + 1).toDouble()
                0.5 * (1.0 - cos(PI * t)) // 0 -> 1 smooth attack
            } else {
                1.0
            }
            for (c in 0 until channels) {
                val raw = ring[srcBase + c]
                val scaled = if (gain < 0.9999) {
                    (raw * gain).roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
                } else {
                    raw
                }
                out[outBase + c] = scaled
                lastSample[c] = scaled
            }
            readFrame = (readFrame + 1) % capacityFrames
        }
        bufferedFrames -= toCopy
        if (bufferedFrames == 0) {
            writeFrame = readFrame
        }
        return toCopy
    }
}

/**
 * Low-latency viewer audio renderer with bounded jitter smoothing, smooth crossfade/fade-in/fade-out
 * ramps, mute pause/flush, and automatic AudioTrack recreation on route changes (ERROR_DEAD_OBJECT).
 */
class PcmViewerAudio(
    private val sampleRate: Int = 48_000,
    private val channels: Int = 2,
) {
    private companion object {
        const val TAG = "PcmViewerAudio"
    }

    private val lock = ReentrantLock()
    private val wakeCond = lock.newCondition()
    private val ringBuffer = PcmJitterRingBuffer(sampleRate, channels)

    @Volatile
    private var running = true

    @Volatile
    private var _muted = false

    @Volatile
    private var muteDirty = false

    var muted: Boolean
        get() = _muted
        set(value) {
            if (_muted == value) return
            _muted = value
            lock.withLock {
                ringBuffer.clear()
                muteDirty = true
                wakeCond.signalAll()
            }
        }

    fun setAdaptiveTargets(isWanOrRelay: Boolean) {
        lock.withLock {
            ringBuffer.setAdaptiveTargets(isWanOrRelay)
        }
    }

    private val channelMask: Int =
        if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO

    private val frame10MsSamples = (sampleRate / 100) * channels // 960 shorts = 480 stereo frames

    private val playThread = Thread({
        Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO)
        val tempOut = ShortArray(frame10MsSamples * 2) // room for 10ms..20ms slice
        var track: AudioTrack? = null
        var lastMutedState = _muted

        fun releaseTrack() {
            val t = track ?: return
            track = null
            runCatching { t.pause() }
            runCatching { t.flush() }
            runCatching { t.release() }
        }

        fun ensureTrack(): AudioTrack? {
            track?.let { existing ->
                if (existing.state == AudioTrack.STATE_INITIALIZED) {
                    return existing
                }
                releaseTrack()
            }
            val minBufBytes = AudioTrack.getMinBufferSize(
                sampleRate,
                channelMask,
                AudioFormat.ENCODING_PCM_16BIT,
            ).coerceAtLeast(frame10MsSamples * 2 * 4)
            val targetBufBytes = max(minBufBytes, frame10MsSamples * 2 * 6) // >= 60ms internal DMA headroom

            val built = runCatching {
                AudioTrack.Builder()
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                            .build(),
                    )
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(sampleRate)
                            .setChannelMask(channelMask)
                            .build(),
                    )
                    .setBufferSizeInBytes(targetBufBytes)
                    .setTransferMode(AudioTrack.MODE_STREAM)
                    .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                    .build()
            }.getOrElse { err ->
                Log.w(TAG, "Low-latency AudioTrack build failed, trying fallback: ${err.message}")
                runCatching {
                    AudioTrack.Builder()
                        .setAudioAttributes(
                            AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                                .build(),
                        )
                        .setAudioFormat(
                            AudioFormat.Builder()
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .setSampleRate(sampleRate)
                                .setChannelMask(channelMask)
                                .build(),
                        )
                        .setBufferSizeInBytes(targetBufBytes)
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .build()
                }.getOrNull()
            } ?: return null

            if (built.state != AudioTrack.STATE_INITIALIZED) {
                runCatching { built.release() }
                return null
            }
            if (!_muted) {
                runCatching { built.play() }
            }
            track = built
            return built
        }

        try {
            while (running) {
                var framesToWrite = 0
                val isMutedNow = _muted

                lock.withLock {
                    if (!running) break

                    if (muteDirty || lastMutedState != isMutedNow) {
                        muteDirty = false
                        lastMutedState = isMutedNow
                        ringBuffer.clear()
                        track?.let { t ->
                            runCatching {
                                if (isMutedNow) {
                                    t.pause()
                                    t.flush()
                                } else {
                                    t.flush()
                                    t.play()
                                }
                            }
                        }
                    }

                    if (isMutedNow) {
                        wakeCond.await(50, TimeUnit.MILLISECONDS)
                    } else {
                        // Pull 10ms when primed, or wait briefly if buffer hit 0 mid-stream before fading out
                        if (ringBuffer.primed && ringBuffer.availableFrames == 0) {
                            wakeCond.await(6, TimeUnit.MILLISECONDS)
                        }

                        framesToWrite = ringBuffer.drainFrames(tempOut, sampleRate / 100)
                        if (framesToWrite == 0) {
                            wakeCond.await(12, TimeUnit.MILLISECONDS)
                        }
                    }
                }

                if (framesToWrite > 0 && !_muted && running) {
                    val activeTrack = ensureTrack()
                    if (activeTrack != null) {
                        val samplesCount = framesToWrite * channels
                        val written = runCatching {
                            if (activeTrack.playState != AudioTrack.PLAYSTATE_PLAYING) {
                                activeTrack.play()
                            }
                            activeTrack.write(tempOut, 0, samplesCount, AudioTrack.WRITE_BLOCKING)
                        }.getOrElse { err ->
                            Log.w(TAG, "AudioTrack write threw: ${err.message}")
                            AudioTrack.ERROR_DEAD_OBJECT
                        }
                        if (written <= 0) {
                            Log.w(TAG, "AudioTrack write returned $written; recreating AudioTrack (route switch / dead object)")
                            releaseTrack()
                            lock.withLock {
                                ringBuffer.clear()
                            }
                            Thread.sleep(10)
                        }
                    }
                }
            }
        } catch (_: InterruptedException) {
            // shutting down
        } finally {
            releaseTrack()
        }
    }, "StrataAudioPlay").apply {
        isDaemon = true
        start()
    }

    fun writeShorts(samples: ShortArray) {
        if (!running || _muted || samples.isEmpty()) return
        lock.withLock {
            if (!running || _muted) return
            ringBuffer.pushShorts(samples, samples.size)
            wakeCond.signalAll()
        }
    }

    fun write(pcmBytes: ByteArray) {
        if (!running || _muted || pcmBytes.size < 2) return
        val totalShorts = pcmBytes.size / 2
        val shorts = ShortArray(totalShorts)
        var i = 0
        while (i < totalShorts) {
            val lo = pcmBytes[i * 2].toInt() and 0xFF
            val hi = pcmBytes[i * 2 + 1].toInt()
            shorts[i] = ((hi shl 8) or lo).toShort()
            i++
        }
        writeShorts(shorts)
    }

    fun close() {
        running = false
        lock.withLock {
            ringBuffer.clear()
            wakeCond.signalAll()
        }
        runCatching { playThread.interrupt() }
        runCatching { playThread.join(250) }
    }
}
