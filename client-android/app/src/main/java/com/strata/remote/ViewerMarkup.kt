package com.strata.remote

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.view.MotionEvent
import android.view.View

/** A local overlay. Drawing does not use the remote input channel. */
internal class ViewerMarkup(context: Context) : View(context) {
    var marking = false
    private var overlay: Bitmap? = null
    private val pen = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.YELLOW
        strokeWidth = 4 * resources.displayMetrics.density
        strokeCap = Paint.Cap.ROUND
    }
    private var lastX = 0f
    private var lastY = 0f

    fun clear() {
        overlay = null
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        overlay?.let { canvas.drawBitmap(it, 0f, 0f, null) }
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (!marking || width == 0 || height == 0) return false
        val image = overlay ?: Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888).also { overlay = it }
        val canvas = Canvas(image)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> canvas.drawPoint(event.x, event.y, pen)
            MotionEvent.ACTION_MOVE -> canvas.drawLine(lastX, lastY, event.x, event.y, pen)
        }
        lastX = event.x
        lastY = event.y
        invalidate()
        return true
    }
}
