package com.strata.remote

import com.strata.remote.ControllerInputQueue.Position
import com.strata.remote.ControllerInputQueue.Reliable
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class ControllerInputQueueTest {
    private val down = Reliable.Events(7, byteArrayOf(1))
    private val up = Reliable.Events(7, byteArrayOf(2))

    @Test fun dragPositionsFollowPressAndPrecedeRelease() {
        val queue = ControllerInputQueue().apply { setAllowed(true) }
        val press = Position(7, 100, 100)
        val moved = Position(7, 200, 200)
        val latest = Position(7, 300, 300)
        queue.move(press, dragging = false)
        assertTrue(queue.enqueue(down, pointerBarrier = true))
        queue.move(moved, dragging = true)
        queue.move(latest, dragging = true)
        assertTrue(queue.enqueue(up, pointerBarrier = true))

        assertNull(queue.takeHover())
        assertSame(down, queue.pollReliable())
        assertEquals(Reliable.Drag(latest), queue.pollReliable())
        assertSame(up, queue.pollReliable())
        assertNull(queue.pollReliable())
    }

    @Test fun virtualMouseMovementKeepsOneHoverAndClicksDiscardIt() {
        val queue = ControllerInputQueue().apply { setAllowed(true) }
        val latest = Position(7, 300, 300)
        queue.move(Position(7, 100, 100), dragging = false)
        queue.move(latest, dragging = false)
        assertEquals(latest, queue.takeHover())
        assertNull(queue.pollReliable())

        queue.move(latest, dragging = false)
        assertTrue(queue.enqueue(down, pointerBarrier = true))
        assertNull(queue.takeHover())
        assertSame(down, queue.pollReliable())
    }

    @Test fun saturatedDragLeavesRoomForRelease() {
        val queue = ControllerInputQueue(capacity = 2).apply { setAllowed(true) }
        assertTrue(queue.enqueue(down, pointerBarrier = true))
        queue.move(Position(7, 100, 100), dragging = true)
        assertTrue(queue.enqueue(up, pointerBarrier = true))

        assertSame(down, queue.pollReliable())
        assertSame(up, queue.pollReliable())
        assertNull(queue.pollReliable())
    }

    @Test fun revokeDropsPendingActionsAndFreshPermitStartsEmpty() {
        val queue = ControllerInputQueue().apply { setAllowed(true) }
        val old = Position(7, 200, 200)
        queue.enqueue(down, pointerBarrier = true)
        queue.move(old, dragging = true)
        queue.move(old, dragging = false)
        queue.setAllowed(false)
        queue.enqueue(up, pointerBarrier = true)
        queue.move(old, dragging = false)
        queue.move(old, dragging = true)
        queue.setAllowed(true)

        assertNull(queue.pollReliable())
        assertNull(queue.takeHover())
        val fresh = Position(8, 200, 200)
        queue.move(fresh, dragging = false)
        assertEquals(fresh, queue.takeHover())
    }
}
