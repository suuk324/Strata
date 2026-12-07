package com.strata.remote

import com.strata.remote.AssistStrokeBuffer.Point
import com.strata.remote.AssistStrokeBuffer.Scope
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test

class AssistStrokeBufferTest {
    private val permission = AssistControlPermission()

    private fun grant(): AssistControlPermission.Request =
        permission.request(true).also { permission.apply(it, available = true) }

    @Test fun stoppingDoesNotLetTheNextSessionReleaseAnOldTouch() {
        val pointer = AssistStrokeBuffer()
        val first = Scope(grant(), 0)
        pointer.select(first)
        pointer.move(Point(100f, 100f))
        pointer.start(2)
        pointer.move(Point(300f, 300f))

        permission.request(false)
        pointer.cancel(first)
        pointer.select(Scope(grant(), 0))
        assertNull(pointer.finish())
        assertNull(pointer.touchId)
        assertEquals(Point(0f, 0f), pointer.point)
    }

    @Test fun regrantDiscardsTheOldStrokeEvenBeforeItsCleanupRuns() {
        val pointer = AssistStrokeBuffer()
        val old = Scope(grant(), 1)
        pointer.select(old)
        pointer.move(Point(50f, 50f))
        pointer.start()

        permission.request(false)
        val fresh = Scope(grant(), 1)
        pointer.select(fresh)
        assertNull(pointer.finish())
        pointer.move(Point(400f, 220f))
        pointer.start()
        pointer.cancel(old)
        assertEquals(listOf(Point(400f, 220f)), pointer.finish()?.points)
    }

    @Test fun lateRotationCleanupDoesNotCancelTheNewOrientationStroke() {
        val pointer = AssistStrokeBuffer()
        val grant = grant()
        val old = Scope(grant, 5)
        pointer.select(old)
        pointer.start(11)
        pointer.move(Point(900f, 320f))

        pointer.select(Scope(grant, 6))
        assertNull(pointer.finish())
        pointer.move(Point(10f, 20f))
        pointer.start(11)
        pointer.move(Point(80f, 90f))
        pointer.cancel(old)
        assertEquals(11L, pointer.touchId)
        assertEquals(listOf(Point(10f, 20f), Point(80f, 90f)), pointer.finish()?.points)
    }

    @Test fun tapSwipeAndCanceledContactKeepTheirExpectedSemantics() {
        val pointer = AssistStrokeBuffer()
        pointer.select(Scope(grant(), 0))
        pointer.start(12)
        assertEquals(45L, pointer.finish()?.durationMs)
        pointer.start(13)
        pointer.move(Point(10f, 20f))
        pointer.move(Point(50f, 80f))
        assertEquals(100L, pointer.finish()?.durationMs)
        pointer.start(14)
        pointer.discardContact()
        assertFalse(pointer.holding)
        assertNull(pointer.finish())
    }
}
