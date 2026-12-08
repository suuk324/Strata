package com.strata.remote

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.sqrt

enum class MicUplinkState(val label: String) {
    OFF("关闭"),
    PERMISSION_REQUIRED("需要麦克风权限"),
    STARTING("正在启动…"),
    ACTIVE("通话中"),
    ERROR("麦克风不可用");
}

class MicUplinkEngine(
    private val sendPcmFrame: (ShortArray, Int) -> Boolean,
    private val onStateChanged: (MicUplinkState, String?) -> Unit,
    private val onLevelChanged: (Float) -> Unit,
) {
    companion object {
        const val SAMPLE_RATE = 48_000
        const val FRAME_SAMPLES_10MS = 480
    }

    private val running = AtomicBoolean(false)
    private var worker: Thread? = null

    @Volatile
    var state: MicUplinkState = MicUplinkState.OFF
        private set

    @SuppressLint("MissingPermission")
    fun start(): Boolean {
        if (running.get()) return true
        onStateChanged(MicUplinkState.STARTING, null)

        val stereoMin = AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_STEREO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        var useStereo = stereoMin > 0
        var minBytes = if (useStereo) stereoMin else AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        if (minBytes <= 0) {
            state = MicUplinkState.ERROR
            onStateChanged(MicUplinkState.ERROR, "硬件不支持 48kHz 录音采样")
            return false
        }

        val channelConfig = if (useStereo) AudioFormat.CHANNEL_IN_STEREO else AudioFormat.CHANNEL_IN_MONO
        val record = try {
            val r = AudioRecord.Builder()
                .setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(SAMPLE_RATE)
                        .setChannelMask(channelConfig)
                        .build(),
                )
                .setBufferSizeInBytes((minBytes * 2).coerceAtLeast(FRAME_SAMPLES_10MS * 8))
                .build()
            if (r.state != AudioRecord.STATE_INITIALIZED && useStereo) {
                r.release()
                useStereo = false
                minBytes = AudioRecord.getMinBufferSize(
                    SAMPLE_RATE,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT,
                ).coerceAtLeast(FRAME_SAMPLES_10MS * 4)
                AudioRecord.Builder()
                    .setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
                    .setAudioFormat(
                        AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(SAMPLE_RATE)
                            .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                            .build(),
                    )
                    .setBufferSizeInBytes(minBytes * 2)
                    .build()
            } else {
                r
            }
        } catch (t: Throwable) {
            state = MicUplinkState.ERROR
            onStateChanged(MicUplinkState.ERROR, t.message ?: "无法开启麦克风")
            return false
        }

        if (record.state != AudioRecord.STATE_INITIALIZED) {
            runCatching { record.release() }
            state = MicUplinkState.ERROR
            onStateChanged(MicUplinkState.ERROR, "麦克风初始化失败")
            return false
        }

        running.set(true)
        state = MicUplinkState.ACTIVE
        onStateChanged(MicUplinkState.ACTIVE, null)

        val channelsIn = if (useStereo) 2 else 1
        worker = Thread({
            val inBuf = ShortArray(FRAME_SAMPLES_10MS * channelsIn)
            val stereoBuf = if (useStereo) inBuf else ShortArray(FRAME_SAMPLES_10MS * 2)
            try {
                record.startRecording()
                var levelTick = 0
                while (running.get()) {
                    var offset = 0
                    while (offset < inBuf.size && running.get()) {
                        val read = record.read(inBuf, offset, inBuf.size - offset)
                        if (read <= 0) break
                        offset += read
                    }
                    if (!running.get() || offset < inBuf.size) continue
                    if (!useStereo) {
                        for (i in 0 until FRAME_SAMPLES_10MS) {
                            val s = inBuf[i]
                            stereoBuf[i * 2] = s
                            stereoBuf[i * 2 + 1] = s
                        }
                    }
                    sendPcmFrame(stereoBuf, FRAME_SAMPLES_10MS)
                    if (++levelTick % 4 == 0) {
                        var sumSq = 0.0
                        for (s in stereoBuf) {
                            val n = s / 32768.0
                            sumSq += n * n
                        }
                        val rms = sqrt(sumSq / stereoBuf.size).toFloat().coerceIn(0f, 1f)
                        onLevelChanged((rms * 4.5f).coerceIn(0f, 1f))
                    }
                }
            } catch (t: Throwable) {
                if (running.get()) {
                    state = MicUplinkState.ERROR
                    onStateChanged(MicUplinkState.ERROR, t.message ?: "麦克风采集异常")
                }
            } finally {
                runCatching { record.stop() }
                runCatching { record.release() }
                onLevelChanged(0f)
            }
        }, "StrataMicUplink").apply {
            priority = Thread.MAX_PRIORITY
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
