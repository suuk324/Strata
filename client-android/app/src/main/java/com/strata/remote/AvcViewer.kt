package com.strata.remote

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.view.Surface
import java.nio.ByteBuffer

internal class AvcViewer : AutoCloseable {
    var width = AvcQuality.STANDARD.width
    var height = AvcQuality.STANDARD.height
    var fps = AvcQuality.STANDARD.fps
    private val codecs by lazy { MediaCodecList(MediaCodecList.REGULAR_CODECS) }
    private var outputSurface: Surface? = null
    private var decoder: MediaCodec? = null
    private val outputInfo = MediaCodec.BufferInfo()
    private var firstTimestamp = 0L

    fun selectQuality(preferHigh: Boolean): AvcQuality = AvcQuality.select(preferHigh) { quality ->
        codecs.findDecoderForFormat(avcFormat(quality.width, quality.height, quality.fps)) != null
    }

    private fun avcFormat(width: Int, height: Int, fps: Int): MediaFormat =
        MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
            if (fps > 0) setInteger(MediaFormat.KEY_FRAME_RATE, fps)
        }

    fun setOutput(surface: Surface?): Boolean {
        if (outputSurface === surface) return false
        reset()
        outputSurface = surface
        return surface?.isValid == true
    }

    fun offer(frame: WireEvent.Video): Boolean {
        val surface = outputSurface ?: return false
        if (!surface.isValid) return false
        var codec = decoder
        if (codec == null) {
            if (!frame.key) return false
            val (sps, pps) = avcParameterSets(frame.encoded) ?: return false
            val format = avcFormat(width, height, fps)
            val codecName = codecs.findDecoderForFormat(format)
                ?: error("本机没有支持 ${width}×${height} 的 H.264 解码器")
            format.apply {
                setByteBuffer("csd-0", ByteBuffer.wrap(sps))
                setByteBuffer("csd-1", ByteBuffer.wrap(pps))
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            codec = MediaCodec.createByCodecName(codecName)
            try {
                codec.configure(format, surface, null, 0)
                codec.start()
            } catch (error: Exception) {
                codec.release()
                throw error
            }
            decoder = codec
            firstTimestamp = frame.timestamp
        }
        val slot = codec.dequeueInputBuffer(4_000)
        if (slot < 0) {
            reset()
            return true
        }
        val buffer = codec.getInputBuffer(slot) ?: error("安卓解码器没有输入缓冲区")
        require(buffer.capacity() >= frame.encoded.size) { "当前解码器不支持此帧大小" }
        buffer.clear()
        buffer.put(frame.encoded)
        codec.queueInputBuffer(slot, 0, frame.encoded.size, (frame.timestamp - firstTimestamp).coerceAtLeast(0), 0)
        return false
    }

    fun drain(): Boolean {
        val codec = decoder ?: return false
        var rendered = false
        repeat(8) {
            val output = codec.dequeueOutputBuffer(outputInfo, 0)
            when {
                output >= 0 -> {
                    val render = outputInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0
                    codec.releaseOutputBuffer(output, render)
                    rendered = rendered || render
                }
                output != MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> return rendered
            }
        }
        return rendered
    }

    private fun reset() {
        decoder?.release()
        decoder = null
    }

    override fun close() {
        reset()
        outputSurface = null
    }
}
