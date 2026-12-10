package com.strata.remote

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.media.audiofx.AcousticEchoCanceler
import android.media.audiofx.NoiseSuppressor
import android.os.Process
import android.util.Log
import org.json.JSONObject
import java.util.Locale
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.roundToInt
import kotlin.math.sqrt

enum class MicUplinkState(val label: String) {
    OFF("关闭"),
    PERMISSION_REQUIRED("需要麦克风权限"),
    STARTING("正在启动…"),
    ACTIVE("通话中"),
    ERROR("麦克风不可用");
}

/**
 * Parses Host `{"type":"mic_status","state":"...","message":"..."}` control payloads.
 */
data class MicStatusEvent(
    val state: String,
    val message: String?,
) {
    val isReceiving: Boolean get() = state == "receiving"
    val isPaused: Boolean get() = state == "paused"
    val isFailure: Boolean get() = state == "disabled" || state == "no_device" || state == "unavailable"

    val uiState: MicUplinkState
        get() = when (state) {
            "receiving" -> MicUplinkState.ACTIVE
            "paused" -> MicUplinkState.STARTING
            "disabled", "no_device", "unavailable" -> MicUplinkState.ERROR
            else -> MicUplinkState.STARTING
        }

    val displayMessage: String
        get() = message ?: when (state) {
            "receiving" -> "主机正在接收麦克风音频"
            "paused" -> "麦克风已暂停"
            "disabled" -> "主机端已禁用远程麦克风"
            "no_device" -> "主机未检测到虚拟麦克风设备 (VB-Cable)"
            "unavailable" -> "主机远程麦克风不可用"
            else -> "麦克风状态更新: $state"
        }

    companion object {
        fun parse(obj: JSONObject): MicStatusEvent {
            val rawState = obj.optString("state", "").trim().lowercase(Locale.ROOT)
            val normalizedState = rawState.ifEmpty { "unavailable" }
            val rawMessage = obj.optString("message", "").trim()
            return MicStatusEvent(
                state = normalizedState,
                message = rawMessage.takeIf { it.isNotEmpty() },
            )
        }
    }
}

/**
 * Pure-Kotlin exact rational-phase linear resampler converting mono/stereo mic captures at
 * 48kHz / 44.1kHz / 16kHz into fixed 10ms 48kHz stereo frames (480 frames = 960 shorts).
 */
internal class LinearAudioResampler(
    val srcSampleRate: Int,
    val srcChannels: Int,
    val dstSampleRate: Int = 48_000,
    val packetFrames: Int = 480,
) {
    private val outPacket = ShortArray(packetFrames * 2)
    private var outFramePos = 0

    private var pendingL = ShortArray(2048)
    private var pendingR = ShortArray(2048)
    private var pendingCount = 0
    private var posNum = 0L // rational numerator in units of 1 / dstSampleRate
    private val stepNum = srcSampleRate.toLong()
    private val denom = dstSampleRate.toLong()

    fun reset() {
        outFramePos = 0
        pendingCount = 0
        posNum = 0L
    }

    fun pushAndEmit(input: ShortArray, sampleCount: Int = input.size, onPacket: (ShortArray, Int) -> Unit) {
        val inFrames = sampleCount / srcChannels
        if (inFrames <= 0) return

        // Zero-allocation fast path when already capturing at exact target 48kHz
        if (srcSampleRate == dstSampleRate) {
            var i = 0
            while (i < inFrames) {
                val needed = packetFrames - outFramePos
                val take = minOf(needed, inFrames - i)
                if (srcChannels == 2) {
                    System.arraycopy(input, i * 2, outPacket, outFramePos * 2, take * 2)
                } else {
                    for (k in 0 until take) {
                        val s = input[i + k]
                        val dstIdx = (outFramePos + k) * 2
                        outPacket[dstIdx] = s
                        outPacket[dstIdx + 1] = s
                    }
                }
                outFramePos += take
                i += take
                if (outFramePos == packetFrames) {
                    onPacket(outPacket, packetFrames)
                    outFramePos = 0
                }
            }
            return
        }

        ensurePendingCapacity(pendingCount + inFrames)
        for (f in 0 until inFrames) {
            if (srcChannels >= 2) {
                pendingL[pendingCount] = input[f * srcChannels]
                pendingR[pendingCount] = input[f * srcChannels + 1]
            } else {
                val s = input[f]
                pendingL[pendingCount] = s
                pendingR[pendingCount] = s
            }
            pendingCount++
        }

        while (true) {
            val idx0 = (posNum / denom).toInt()
            if (idx0 + 1 >= pendingCount) break
            val frac = (posNum % denom).toDouble() / denom.toDouble()
            val l0 = pendingL[idx0].toDouble()
            val l1 = pendingL[idx0 + 1].toDouble()
            val r0 = pendingR[idx0].toDouble()
            val r1 = pendingR[idx0 + 1].toDouble()
            val lOut = (l0 + (l1 - l0) * frac).roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
            val rOut = (r0 + (r1 - r0) * frac).roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
            val outIdx = outFramePos * 2
            outPacket[outIdx] = lOut
            outPacket[outIdx + 1] = rOut
            outFramePos++
            if (outFramePos == packetFrames) {
                onPacket(outPacket, packetFrames)
                outFramePos = 0
            }
            posNum += stepNum
        }

        val consume = (posNum / denom).toInt().coerceIn(0, pendingCount)
        if (consume > 0) {
            val remaining = pendingCount - consume
            if (remaining > 0) {
                System.arraycopy(pendingL, consume, pendingL, 0, remaining)
                System.arraycopy(pendingR, consume, pendingR, 0, remaining)
            }
            pendingCount = remaining
            posNum -= consume.toLong() * denom
        }
    }

    private fun ensurePendingCapacity(needed: Int) {
        if (needed <= pendingL.size) return
        val newCap = maxOf(needed, pendingL.size * 2)
        pendingL = pendingL.copyOf(newCap)
        pendingR = pendingR.copyOf(newCap)
    }
}

class MicUplinkEngine(
    private val sendPcmFrame: (ShortArray, Int) -> Boolean,
    private val onStateChanged: (MicUplinkState, String?) -> Unit,
    private val onLevelChanged: (Float) -> Unit,
) {
    companion object {
        private const val TAG = "MicUplinkEngine"
        const val SAMPLE_RATE = 48_000
        const val FRAME_SAMPLES_10MS = 480
        private val CAPTURE_RATE_CANDIDATES = intArrayOf(48_000, 44_100, 16_000)
    }

    private val running = AtomicBoolean(false)
    private var worker: Thread? = null

    @Volatile
    var state: MicUplinkState = MicUplinkState.OFF
        private set

    @Volatile
    var activeCaptureRate: Int = SAMPLE_RATE
        private set

    private data class CaptureSetup(
        val record: AudioRecord,
        val rate: Int,
        val channelsIn: Int,
        val aec: AcousticEchoCanceler?,
        val ns: NoiseSuppressor?,
    )

    @SuppressLint("MissingPermission")
    private fun openBestAudioRecord(): CaptureSetup? {
        for (rate in CAPTURE_RATE_CANDIDATES) {
            for (channelsIn in intArrayOf(1, 2)) { // prefer mono voice mic, fallback stereo
                val channelMask = if (channelsIn == 2) AudioFormat.CHANNEL_IN_STEREO else AudioFormat.CHANNEL_IN_MONO
                val minBytes = AudioRecord.getMinBufferSize(
                    rate,
                    channelMask,
                    AudioFormat.ENCODING_PCM_16BIT,
                )
                if (minBytes <= 0) continue

                val frameBytes = (rate / 100) * channelsIn * 2
                val bufBytes = (minBytes * 2).coerceAtLeast(frameBytes * 4)
                val record = runCatching {
                    // Use MIC instead of VOICE_COMMUNICATION so Bluetooth A2DP playback stays
                    // high-fidelity stereo instead of collapsing into SCO/HFP telephony mode.
                    AudioRecord.Builder()
                        .setAudioSource(MediaRecorder.AudioSource.MIC)
                        .setAudioFormat(
                            AudioFormat.Builder()
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .setSampleRate(rate)
                                .setChannelMask(channelMask)
                                .build(),
                        )
                        .setBufferSizeInBytes(bufBytes)
                        .build()
                }.getOrNull() ?: continue

                if (record.state != AudioRecord.STATE_INITIALIZED) {
                    runCatching { record.release() }
                    continue
                }

                // Verify startRecording succeeds synchronously before committing to mic_start
                val started = runCatching {
                    record.startRecording()
                    record.recordingState == AudioRecord.RECORDSTATE_RECORDING
                }.getOrElse { false }

                if (!started) {
                    runCatching { record.stop() }
                    runCatching { record.release() }
                    continue
                }

                val sessionId = record.audioSessionId
                val aec = runCatching {
                    if (AcousticEchoCanceler.isAvailable()) {
                        AcousticEchoCanceler.create(sessionId)?.apply { enabled = true }
                    } else null
                }.getOrNull()
                val ns = runCatching {
                    if (NoiseSuppressor.isAvailable()) {
                        NoiseSuppressor.create(sessionId)?.apply { enabled = true }
                    } else null
                }.getOrNull()

                return CaptureSetup(
                    record = record,
                    rate = rate,
                    channelsIn = channelsIn,
                    aec = aec,
                    ns = ns,
                )
            }
        }
        return null
    }

    @SuppressLint("MissingPermission")
    fun start(): Boolean {
        if (running.get()) return true
        state = MicUplinkState.STARTING
        onStateChanged(MicUplinkState.STARTING, null)

        val setup = openBestAudioRecord()
        if (setup == null) {
            state = MicUplinkState.ERROR
            onStateChanged(MicUplinkState.ERROR, "无法启动麦克风采集 (48k/44.1k/16k)")
            return false
        }

        activeCaptureRate = setup.rate
        running.set(true)
        state = MicUplinkState.ACTIVE
        onStateChanged(MicUplinkState.ACTIVE, null)

        val resampler = LinearAudioResampler(
            srcSampleRate = setup.rate,
            srcChannels = setup.channelsIn,
            dstSampleRate = SAMPLE_RATE,
            packetFrames = FRAME_SAMPLES_10MS,
        )
        val chunkFrames = maxOf(1, setup.rate / 100)
        val inBuf = ShortArray(chunkFrames * setup.channelsIn)

        worker = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
            try {
                var levelTick = 0
                while (running.get()) {
                    var offset = 0
                    while (offset < inBuf.size && running.get()) {
                        val read = setup.record.read(inBuf, offset, inBuf.size - offset)
                        if (read <= 0) {
                            if (read == AudioRecord.ERROR_DEAD_OBJECT || read == AudioRecord.ERROR_INVALID_OPERATION) {
                                throw IllegalStateException("AudioRecord read failed ($read)")
                            }
                            break
                        }
                        offset += read
                    }
                    if (!running.get() || offset <= 0) continue

                    resampler.pushAndEmit(inBuf, offset) { packet48kStereo, packetFrames ->
                        sendPcmFrame(packet48kStereo, packetFrames)
                        if (++levelTick % 4 == 0) {
                            var sumSq = 0.0
                            for (s in packet48kStereo) {
                                val n = s / 32768.0
                                sumSq += n * n
                            }
                            val rms = sqrt(sumSq / packet48kStereo.size).toFloat().coerceIn(0f, 1f)
                            onLevelChanged((rms * 4.5f).coerceIn(0f, 1f))
                        }
                    }
                }
            } catch (t: Throwable) {
                Log.w(TAG, "Mic capture worker stopped: ${t.message}")
                if (running.get()) {
                    running.set(false)
                    state = MicUplinkState.ERROR
                    onStateChanged(MicUplinkState.ERROR, t.message ?: "麦克风采集异常")
                }
            } finally {
                runCatching { setup.aec?.release() }
                runCatching { setup.ns?.release() }
                runCatching { setup.record.stop() }
                runCatching { setup.record.release() }
                onLevelChanged(0f)
            }
        }, "StrataMicUplink").apply {
            isDaemon = true
            start()
        }
        return true
    }

    fun stop() {
        val wasRunning = running.getAndSet(false)
        runCatching { worker?.join(300) }
        worker = null
        if (wasRunning || state != MicUplinkState.OFF) {
            state = MicUplinkState.OFF
            onStateChanged(MicUplinkState.OFF, null)
            onLevelChanged(0f)
        }
    }
}
