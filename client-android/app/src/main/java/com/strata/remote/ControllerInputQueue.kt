package com.strata.remote

internal class ControllerInputQueue(private val capacity: Int = 32) {
    data class Position(val generation: Long, val x: Int, val y: Int)

    sealed interface Reliable {
        val generation: Long

        data class Events(override val generation: Long, val bytes: ByteArray) : Reliable
        data class Drag(val position: Position) : Reliable {
            override val generation: Long get() = position.generation
        }
    }

    private val reliable = ArrayDeque<Reliable>()
    private var hover: Position? = null
    private var allowed = false

    @Synchronized fun setAllowed(value: Boolean) {
        allowed = value
        if (!value) clear()
    }

    @Synchronized fun enqueue(events: Reliable.Events, pointerBarrier: Boolean): Boolean {
        if (!allowed) return true
        if (pointerBarrier) hover = null
        if (reliable.size == capacity) {
            if (reliable.lastOrNull() !is Reliable.Drag) return false
            reliable.removeLast()
        }
        reliable.addLast(events)
        return true
    }

    @Synchronized fun move(position: Position, dragging: Boolean) {
        if (!allowed) return
        if (!dragging) {
            hover = position
            return
        }
        val last = reliable.lastOrNull()
        if (last is Reliable.Drag && last.generation == position.generation) reliable.removeLast()
        if (reliable.size < capacity) reliable.addLast(Reliable.Drag(position))
    }

    @Synchronized fun pollReliable(): Reliable? = reliable.removeFirstOrNull()

    @Synchronized fun takeHover(): Position? = hover.also { hover = null }

    @Synchronized fun clearHover() { hover = null }

    @Synchronized fun clear() {
        reliable.clear()
        hover = null
    }
}
