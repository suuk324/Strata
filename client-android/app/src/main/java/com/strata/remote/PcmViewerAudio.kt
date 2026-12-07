package com.strata.remote

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack

/** Called only by the serial viewer worker. Writes never block video or session polling. */
internal class PcmViewerAudio {
    private var output: AudioTrack? = null

    fun write(samples: ByteArray) {
        val track = output ?: open().also { output = it }
        check(track.write(samples, 0, samples.size, AudioTrack.WRITE_NON_BLOCKING) >= 0) {
            "无法播放电脑声音"
        }
    }

    fun close() {
        val track = output ?: return
        output = null
        try {
            track.pause()
            track.flush()
        } finally {
            track.release()
        }
    }

    private fun open(): AudioTrack {
        val rate = 48_000
        val channels = AudioFormat.CHANNEL_OUT_STEREO
        val encoding = AudioFormat.ENCODING_PCM_16BIT
        val minimum = AudioTrack.getMinBufferSize(rate, channels, encoding)
        check(minimum > 0) { "本机不支持 48 kHz 立体声播放" }
        val track = AudioTrack.Builder()
            .setAudioAttributes(AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                .build())
            .setAudioFormat(AudioFormat.Builder()
                .setSampleRate(rate)
                .setChannelMask(channels)
                .setEncoding(encoding)
                .build())
            .setBufferSizeInBytes(maxOf(minimum, 7680))
            .setTransferMode(AudioTrack.MODE_STREAM)
            .build()
        try {
            check(track.state == AudioTrack.STATE_INITIALIZED) { "音频设备初始化失败" }
            track.play()
        } catch (error: Exception) {
            track.release()
            throw error
        }
        return track
    }
}
