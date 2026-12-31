package com.zanshin.desk

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ProfileTest {
    @Test
    fun githubProfileJson_decodesUsernameAvatarAndAuthProvider() {
        val user = HttpJson.decodeFromString<User>(
            """
            {
              "id": "u1",
              "name": "Alice GH",
              "email": "alice@github.test",
              "picture": "https://avatars.githubusercontent.com/u/987654321?v=4",
              "github": {"login": "alice-gh", "name": "Alice GH", "avatarUrl": "https://avatars.githubusercontent.com/u/987654321?v=4"},
              "authProvider": "github"
            }
            """.trimIndent()
        )

        assertEquals("Alice GH", profileDisplayName(user))
        assertEquals("alice-gh", user.github?.login)
        assertEquals("github", user.authProvider)
        assertEquals("@alice-gh", githubHandle(user))
        assertTrue(showsGithubBadge(user))
        assertEquals("GitHub", providerTitle(authSource(user)!!))
    }

    @Test
    fun legacyStoredSessionWithoutNewFields_stillLoads_andShowsNoGithubBadge() {
        val session = HttpJson.decodeFromString<StoredSession>(
            """
            {
              "user": {
                "id": "u1",
                "name": "Old User",
                "email": "old@example.test",
                "picture": "https://avatars.yandex.net/get-yapic/1/islands-200"
              },
              "tokens": {
                "accessToken": "access",
                "accessExpiresAt": 1000,
                "refreshToken": "refresh",
                "refreshExpiresAt": 2000
              }
            }
            """.trimIndent()
        )

        assertEquals("u1", session.user.id)
        assertEquals("Old User", session.user.name)
        assertNull(session.user.github)
        assertNull(session.user.authProvider)
        assertNull(githubHandle(session.user))
        assertNull(authSource(session.user))
        // Пока сервер не сообщил провайдера сессии, бейдж GitHub не показываем.
        assertFalse(showsGithubBadge(session.user))
    }

    @Test
    fun githubBadge_dependsOnlyOnSessionAuthProvider_notOnLinkedGithub() {
        val linked = GithubProfile(login = "alice-gh", name = "Alice GH")
        val linkedButYandex = User(
            id = "u1",
            name = "Алиса",
            email = "alice@yandex.test",
            picture = "https://avatars.yandex.net/get-yapic/1/islands-200",
            github = linked,
            authProvider = "yandex"
        )
        val linkedButEmail = linkedButYandex.copy(authProvider = "email")
        val linkedButGoogle = linkedButYandex.copy(authProvider = "google")
        val githubSession = linkedButYandex.copy(authProvider = "github")
        val unknownProvider = linkedButYandex.copy(authProvider = null)
        val githubWithoutUsername = User(
            id = "u2",
            name = "Bob",
            email = "",
            picture = null,
            github = null,
            authProvider = "github"
        )

        assertFalse(showsGithubBadge(linkedButYandex))
        assertFalse(showsGithubBadge(linkedButEmail))
        assertFalse(showsGithubBadge(linkedButGoogle))
        assertFalse(showsGithubBadge(unknownProvider))
        assertFalse(showsGithubBadge(null))
        assertTrue(showsGithubBadge(githubSession))
        assertTrue(showsGithubBadge(githubWithoutUsername))

        // GitHub username — свойство аккаунта, а не сессии: он виден и в
        // аккаунте с другим способом входа.
        assertEquals("@alice-gh", githubHandle(linkedButYandex))
        assertEquals("yandex", authSource(linkedButYandex))
        assertEquals("github", authSource(githubSession))
        assertEquals("Яндекс", providerTitle(authSource(linkedButYandex)!!))
    }

    @Test
    fun githubHandle_isNormalizedAndRejectsUnsafeInput() {
        val base = User("u1", "Alice", "a@b.test", authProvider = "github")
        assertEquals("@alice-gh", githubHandle(base.copy(github = GithubProfile(login = "  @alice-gh  "))))
        assertEquals("@octocat", githubHandle(base.copy(github = GithubProfile(login = "octocat"))))
        assertNull(githubHandle(base.copy(github = GithubProfile(login = "   "))))
        assertNull(githubHandle(base.copy(github = GithubProfile(login = "<script>"))))
        assertNull(githubHandle(base.copy(github = null)))
        assertNull(githubHandle(null))
    }

    @Test
    fun profileDisplayName_prefersGitHubDisplayNameThenFallbacks() {
        assertEquals(
            "Alice GH",
            profileDisplayName(User("1", "Alice GH", "a@b.test", github = GithubProfile(login = "alice")))
        )
        assertEquals(
            "Alice",
            profileDisplayName(User("1", "   ", "", github = GithubProfile(login = "alice", name = "Alice")))
        )
        assertEquals(
            "alice",
            profileDisplayName(User("1", "   ", "", github = GithubProfile(login = "alice")))
        )
        assertEquals(
            "a@b.test",
            profileDisplayName(User("1", "", "a@b.test"))
        )
        assertEquals("Аккаунт ZanshinDesk", profileDisplayName(User("1", "", "")))
        assertNull(profileDisplayName(null))
    }
}
