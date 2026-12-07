package com.strata.remote

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.graphics.Path
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import com.strata.remote.AssistStrokeBuffer.Point
import com.strata.remote.AssistStrokeBuffer.Scope
import com.strata.remote.AssistStrokeBuffer.Stroke
import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.min

class AssistGestureService : AccessibilityService() {
    private val pointer = AssistStrokeBuffer()

    override fun onServiceConnected() { active = this }
    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}
    override fun onInterrupt() { cancelLocalPointer() }
    override fun onDestroy() {
        if (active === this) active = null
        cancelLocalPointer()
        super.onDestroy()
    }

    internal fun consume(events: JSONArray, scope: Scope, allowed: () -> Boolean) {
        if (!allowed()) { cancelLocalPointer(scope); return }
        pointer.select(scope)
        val bounds = getSystemService(WindowManager::class.java)?.maximumWindowMetrics?.bounds ?: return
        if (bounds.width() <= 0 || bounds.height() <= 0) return
        val canDispatch = { allowed() && canAssistDisplay() }
        for (index in 0 until min(32, events.length())) {
            if (!allowed()) { cancelLocalPointer(scope); return }
            val action = events.optJSONObject(index) ?: continue
            action.optJSONObject("MouseMoveAbs")?.let {
                pointer.move(Point(normalized(it, "x_norm", bounds.width()), normalized(it, "y_norm", bounds.height())))
            }
            action.optJSONObject("MouseMoveRel")?.let {
                pointer.move(Point((pointer.point.x + it.optInt("dx")).coerceIn(0f, bounds.width() - 1f),
                    (pointer.point.y + it.optInt("dy")).coerceIn(0f, bounds.height() - 1f)))
            }
            action.optJSONObject("MouseButton")?.let {
                if (it.optInt("button") == 1 && pointer.touchId == null) {
                    if (it.optBoolean("down")) pointer.start()
                    else pointer.finish()?.let { stroke -> dispatch(stroke, canDispatch) }
                }
            }
            action.optJSONObject("TouchContact")?.let {
                val id = it.optLong("id")
                val phase = it.optInt("phase", -1)
                if ((!pointer.holding && phase == 0) || pointer.touchId == id) {
                    pointer.move(Point(normalized(it, "x_norm", bounds.width()), normalized(it, "y_norm", bounds.height())))
                    when (phase) {
                        0 -> pointer.start(id)
                        2 -> pointer.finish()?.let { stroke -> dispatch(stroke, canDispatch) }
                        3 -> pointer.discardContact()
                    }
                }
            }
            action.optJSONObject("MouseWheel")?.let {
                val delta = it.optInt("dy")
                if (delta != 0 && !pointer.holding) {
                    val start = pointer.point
                    val endY = (start.y + if (delta > 0) 160 else -160).coerceIn(0f, bounds.height() - 1f)
                    dispatch(Stroke(listOf(start, Point(start.x, endY)), 170), canDispatch)
                }
            }
        }
    }

    internal fun cancelLocalPointer(scope: Scope? = null) = pointer.cancel(scope)

    private fun normalized(action: JSONObject, key: String, span: Int): Float =
        action.optInt(key).coerceIn(0,65535) * (span - 1).coerceAtLeast(0) / 65535f

    private fun dispatch(stroke: Stroke, allowed: () -> Boolean) {
        val path = Path().apply {
            val first = stroke.points.first()
            moveTo(first.x, first.y)
            for (point in stroke.points.drop(1)) lineTo(point.x, point.y)
        }
        val gesture = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0, stroke.durationMs))
            .build()
        if (allowed()) dispatchGesture(gesture, null, null)
    }

    companion object {
        @Volatile
        internal var active: AssistGestureService? = null
            private set
    }
}
