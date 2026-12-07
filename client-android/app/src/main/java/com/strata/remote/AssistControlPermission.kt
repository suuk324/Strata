package com.strata.remote

import java.util.concurrent.atomic.AtomicReference

/** Input queued during one approval belongs only to that approval. */
internal class AssistControlPermission {
    class Request(val enabled: Boolean)

    private data class State(val request: Request, val active: Boolean)
    private val current = AtomicReference(State(Request(false), false))

    fun request(enabled: Boolean): Request {
        val request = Request(enabled)
        current.set(State(request, false))
        return request
    }

    fun apply(request: Request, available: Boolean): Boolean? {
        val snapshot = current.get()
        if (snapshot.request !== request) return null
        val active = request.enabled && available
        return if (current.compareAndSet(snapshot, State(request, active))) active else null
    }

    fun granted(): Request? = current.get().let { if (it.active) it.request else null }

    fun allows(grant: Request): Boolean = granted() === grant
}
