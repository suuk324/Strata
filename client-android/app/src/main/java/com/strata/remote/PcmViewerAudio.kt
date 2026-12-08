package com.strata.remote

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.os.Build
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.min

class PcmViewerAudio(
    private val sampleRate: Int = 48_000,
    private val channels: Int = 2,
) {
    private val running = AtomicBoolean(true)
    private val queue = ArrayBlockingQueue<ShortArray>(24)
    private var track: AudioTrack? = null
    private var worker: Thread? = null

    @Volatile
    var muted: Boolean = false
        set(value) {
            field = value
            runCatching { track?.setVolume(if (value) 0f else 1f) }
        }

    init {
        startTrackAndThread()
    }

    private fun startTrackAndThread() {
        val channelConfig = if (channels == 1) {
            AudioFormat.CHANNEL_OUT_MONO
        } else {
            AudioFormat.CHANNEL_OUT_STEREO
        }
        val minBuf = AudioTrack.getMinBufferSize(
            sampleRate,
            channelConfig,
            AudioFormat.ENCODING_PCM_16BIT,
        ).coerceAtLeast(sampleRate / 25 * channels * 2)
        val bufferBytes = (minBuf * 2).coerceAtLeast(3840 * 2)

        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
            .build()
        val format = AudioFormat.Builder()
            .setSampleRate(sampleRate)
            .setChannelMask(channelConfig)
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .build()

        val builder = AudioTrack.Builder()
            .setAudioAttributes(attrs)
            .setAudioFormat(format)
            .setBufferSizeInBytes(bufferBytes)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setSessionId(AudioManager.AUDIO_SESSION_ID_GENERATE)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            builder.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
        }
        val audioTrack = runCatching { builder.build() }.getOrNull() ?: return
        runCatching {
            audioTrack.setVolume(if (muted) 0f else 1f)
            audioTrack.play()
        }
        track = audioTrack

        worker = Thread({
            while (running.get()) {
                val frame = runCatching { queue.take() }.getOrNull() ?: continue
                if (!running.get()) break
                if (muted) continue
                val t = track ?: continue
                val writeFlags = AudioTrack.WRITE_BLOCKING
                var offset = 0
                while (offset < frame.size && running.get()) {
                    val written = runCatching {
                        t.write(frame, offset, min(frame.size - offset, frame.size), writeFlags)
                    }.getOrDefault(-1)
                    if (written <= 0) break
                    offset += written
                }
            }
        }, "StrataAudioOut").apply {
            priority = Thread.MAX_PRIORITY
            start()
        }
    }

    fun writeShorts(samples: ShortArray) {
        if (!running.get() || samples.isEmpty() || muted) return
        // Bound max queued jitter to ~80ms (4x 20ms frames) to prevent audio lag accumulation.
        while (queue.size >= 4) {
            queue.poll()
        }
        queue.offer(samples)
    }

    fun write(pcmBytes: ByteArray) {
        if (!running.get() || pcmBytes.size < 2 || muted) return
        val shorts = ShortArray(pcmBytes.size / 2)
        ByteBuffer.wrap(pcmBytes).order(ByteOrder.LITTLE_ENDIAN).asShortBuffer().get(shorts)
        writeShorts(shorts)
    }

    fun close() {
        if (!running.compareAndSet(true, false)) return
        queue.clear()
        queue.offer(ShortArray(0))
        runCatching { worker?.join(300) }
        worker = null
        val t = track
        track = null
        runCatching { t?.pause() }
        runCatching { t?.flush() }
        runCatching { t?.stop() }
        runCatching { t?.release() }
    }
}
