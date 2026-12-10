package com.strata.remote

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Matrix
import android.graphics.Paint
import android.view.View

object CursorImageDecoder {
    fun rgbaToBitmap(width: Int, height: Int, rgba: ByteArray): Bitmap? {
        if (width <= 0 || height <= 0 || rgba.size < width * height * 4) return null
        val pixelCount = width * height
        val pixels = IntArray(pixelCount)
        var src = 0
        for (i in 0 until pixelCount) {
            val r = rgba[src].toInt() and 0xFF
            val g = rgba[src + 1].toInt() and 0xFF
            val b = rgba[src + 2].toInt() and 0xFF
            val a = rgba[src + 3].toInt() and 0xFF
            pixels[i] = (a shl 24) or (r shl 16) or (g shl 8) or b
            src += 4
        }
        return Bitmap.createBitmap(pixels, width, height, Bitmap.Config.ARGB_8888)
    }
}

private data class CachedCursorShape(
    val bitmap: Bitmap,
    val hotspotX: Int,
    val hotspotY: Int,
)

class HardwareCursorView(context: Context) : View(context) {
    private val lock = Any()
    private val shapes = LinkedHashMap<Long, CachedCursorShape>(32, 0.75f, true)
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val drawMatrix = Matrix()

    private var visible = false
    private var shapeId = 0L
    private var lastValidCursorShape: CachedCursorShape? = null
    private var xNorm = 32768
    private var yNorm = 32768
    private var lastSeq = 0L

    private var showForInputMode = true
    private var videoW = 1920
    private var videoH = 1080
    private var aspectMode = AspectScaleMode.FIT
    private var zoomScale = 1f
    private var panX = 0f
    private var panY = 0f

    fun setRenderTransform(
        videoWidth: Int,
        videoHeight: Int,
        scaleMode: AspectScaleMode,
        zoom: Float,
        panOffsetX: Float,
        panOffsetY: Float,
        shouldDisplayCursor: Boolean,
    ) {
        synchronized(lock) {
            if (videoWidth > 0) videoW = videoWidth
            if (videoHeight > 0) videoH = videoHeight
            aspectMode = scaleMode
            zoomScale = zoom.coerceIn(1f, 5f)
            panX = panOffsetX
            panY = panOffsetY
            showForInputMode = shouldDisplayCursor
        }
        postInvalidateOnAnimation()
    }

    fun applyCursorPacket(packet: CursorPacket) {
        when (packet) {
            is CursorPacket.Position -> {
                synchronized(lock) {
                    if (packet.seq != 0L && packet.seq < lastSeq && (lastSeq - packet.seq) < 1000L) {
                        return
                    }
                    lastSeq = packet.seq
                    visible = packet.visible
                    shapeId = packet.shapeId
                    if (packet.shapeId != 0L) {
                        shapes[packet.shapeId]?.let { lastValidCursorShape = it }
                    }
                    xNorm = packet.xNorm
                    yNorm = packet.yNorm
                }
                postInvalidateOnAnimation()
            }
            is CursorPacket.Shape -> {
                val bmp = CursorImageDecoder.rgbaToBitmap(packet.width, packet.height, packet.rgba)
                    ?: return
                val cached = CachedCursorShape(bmp, packet.hotspotX, packet.hotspotY)
                synchronized(lock) {
                    shapes[packet.shapeId] = cached
                    if (packet.shapeId == shapeId || lastValidCursorShape == null) {
                        lastValidCursorShape = cached
                    }
                    if (shapes.size > 64) {
                        val oldestKey = shapes.entries.iterator().next().key
                        shapes.remove(oldestKey)
                    }
                }
                postInvalidateOnAnimation()
            }
        }
    }

    fun clear() {
        synchronized(lock) {
            visible = false
            shapeId = 0L
            lastSeq = 0L
            xNorm = 32768
            yNorm = 32768
            lastValidCursorShape = null
            shapes.clear()
        }
        postInvalidateOnAnimation()
    }

    override fun onDraw(canvas: Canvas) {
        val drawVis: Boolean
        val curShape: CachedCursorShape?
        val xn: Int
        val yn: Int
        val vw: Int
        val vh: Int
        val mode: AspectScaleMode
        val zoom: Float
        val px: Float
        val py: Float

        synchronized(lock) {
            drawVis = visible && showForInputMode
            curShape = shapes[shapeId] ?: lastValidCursorShape
            xn = xNorm
            yn = yNorm
            vw = videoW
            vh = videoH
            mode = aspectMode
            zoom = zoomScale
            px = panX
            py = panY
        }
        if (!drawVis) return

        val viewW = width.toFloat()
        val viewH = height.toFloat()
        if (viewW <= 0f || viewH <= 0f) return

        val rendered = RenderedVideoViewport.computeRenderedRect(viewW, viewH, vw, vh, mode, zoom, px, py)
        val screenX = rendered[0] + (xn / 65535f) * (rendered[2] - rendered[0])
        val screenY = rendered[1] + (yn / 65535f) * (rendered[3] - rendered[1])

        if (curShape != null) {
            val densityScale = (resources.displayMetrics.density / 1.5f).coerceIn(0.85f, 1.8f)
            drawMatrix.reset()
            drawMatrix.postScale(densityScale, densityScale)
            drawMatrix.postTranslate(
                screenX - curShape.hotspotX * densityScale,
                screenY - curShape.hotspotY * densityScale,
            )
            canvas.drawBitmap(curShape.bitmap, drawMatrix, paint)
        } else {
            // Minimal crisp fallback pointer before initial cursor shape arrives
            paint.color = 0xFFFFFFFF.toInt()
            paint.style = Paint.Style.FILL
            canvas.drawCircle(screenX, screenY, 5.5f, paint)
            paint.color = 0xCC111520.toInt()
            paint.style = Paint.Style.STROKE
            paint.strokeWidth = 2f
            canvas.drawCircle(screenX, screenY, 6f, paint)
        }
    }
}
