package com.zanshin.desk

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class GithubProfileTest {
    private fun user(extra: String): User =
        HttpJson.decodeFromString(User.serializer(), """{"id":"1","name":"A","email":""$extra}""")

    @Test
    fun githubSessionExposesProfile() {
        val profile = user(""","authProvider":"github","github":{"login":"alice-gh"}""").githubSession
        assertEquals("alice-gh", profile?.login)
    }

    @Test
    fun otherProviderHasNoBadge() {
        assertNull(user(""","authProvider":"google","github":{"login":"alice-gh"}""").githubSession)
    }

    @Test
    fun sessionStoredBefore070StillDecodes() {
        assertNull(user("").githubSession)
    }
}
