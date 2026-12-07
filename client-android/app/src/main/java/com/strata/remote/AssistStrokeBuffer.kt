package com.strata.remote

import kotlin.math.abs

internal class AssistStrokeBuffer {
    data class Scope(val grant: AssistControlPermission.Request, val geometry: Long)
    data class Point(val x: Float, val y: Float)
    data class Stroke(val points: List<Point>, val durationMs: Long)

    private var scope: Scope? = null
    private var path: MutableList<Point>? = null
    var point = Point(0f, 0f)
        private set
    var touchId: Long? = null
        private set
    val holding: Boolean get() = path != null

    fun select(next: Scope) {
        if (scope != next) {
            cancel()
            scope = next
        }
    }

    fun move(next: Point) {
        path?.let { points ->
            if (points.size <= 120 && abs(point.x - next.x) + abs(point.y - next.y) >= 1) points += next
        }
        point = next
    }

    fun start(id: Long? = null) {
        if (holding) return
        touchId = id
        path = mutableListOf(point)
    }

    fun finish(): Stroke? {
        val points = path ?: return null
        val moves = points.size - 1L
        discardContact()
        return Stroke(points, if (moves < 2) 45 else (moves * 5).coerceIn(100, 450))
    }

    fun discardContact() {
        path = null
        touchId = null
    }

    fun cancel(only: Scope? = null) {
        if (only != null && only != scope) return
        discardContact()
        point = Point(0f, 0f)
        scope = null
    }
}
