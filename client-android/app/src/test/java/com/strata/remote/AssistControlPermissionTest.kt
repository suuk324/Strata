package com.strata.remote

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AssistControlPermissionTest {
    @Test fun aQueuedInputCannotCrossRevokeAndGrant() {
        val permission = AssistControlPermission()
        val first = permission.request(true)
        assertEquals(true, permission.apply(first, available = true))
        assertTrue(permission.allows(first))

        val revoke = permission.request(false)
        assertFalse(permission.allows(first))
        val next = permission.request(true)
        assertNull(permission.apply(revoke, available = true))
        assertEquals(true, permission.apply(next, available = true))
        assertTrue(permission.allows(next))
        assertFalse(permission.allows(first))
    }

    @Test fun unavailableSystemPermissionRemainsDisabled() {
        val permission = AssistControlPermission()
        val request = permission.request(true)
        assertEquals(false, permission.apply(request, available = false))
        assertNull(permission.granted())
    }
}
