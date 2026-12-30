package com.zanshin.desk

import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class ProfileTest {
    private lateinit var server: MockWebServer

    @Before
    fun setUp() {
        server = MockWebServer()
        server.start()
    }

    @After
    fun tearDown() {
        server.shutdown()
    }

    @Test
    fun githubProfileJson_decodesUsernameAvatarAndAuthProvider() {
        val user = HttpJson.decodeFromString<User>(
            """
            {
              "id": "u1",
              "name": "Alice GH",
              "email": "alice@github.test",
              "picture": "https://avatars.githubusercontent.com/u/987654321?v=4",
              "githubUsername": "alice-gh",
              "authProvider": "github"
            }
            """.trimIndent()
        )

        assertEquals("Alice GH", profileDisplayName(user))
        assertEquals("alice-gh", user.githubUsername)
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
        assertNull(session.user.githubUsername)
        assertNull(session.user.authProvider)
        assertNull(githubHandle(session.user))
        assertNull(authSource(session.user))
        // Пока сервер не сообщил провайдера сессии, бейдж GitHub не показываем.
        assertFalse(showsGithubBadge(session.user))
    }

    @Test
    fun githubBadge_dependsOnlyOnSessionAuthProvider_notOnLinkedGithub() {
        val linkedButYandex = User(
            id = "u1",
            name = "Алиса",
            email = "alice@yandex.test",
            picture = "https://avatars.yandex.net/get-yapic/1/islands-200",
            githubUsername = "alice-gh",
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
            githubUsername = null,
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
        assertEquals("@alice-gh", githubHandle(base.copy(githubUsername = "  @alice-gh  ")))
        assertEquals("@octocat", githubHandle(base.copy(githubUsername = "octocat")))
        assertNull(githubHandle(base.copy(githubUsername = "   ")))
        assertNull(githubHandle(base.copy(githubUsername = "<script>")))
        assertNull(githubHandle(base.copy(githubUsername = null)))
        assertNull(githubHandle(null))
    }

    @Test
    fun profileDisplayName_prefersGitHubDisplayNameThenFallbacks() {
        assertEquals(
            "Alice GH",
            profileDisplayName(User("1", "Alice GH", "a@b.test", githubUsername = "alice"))
        )
        assertEquals(
            "alice",
            profileDisplayName(User("1", "   ", "", githubUsername = "alice"))
        )
        assertEquals(
            "a@b.test",
            profileDisplayName(User("1", "", "a@b.test"))
        )
        assertEquals("Аккаунт ZanshinDesk", profileDisplayName(User("1", "", "")))
        assertNull(profileDisplayName(null))
    }

    @Test
    fun backendApiMe_callsAuthMeWithBearer_andParsesGithubProfile() = runBlocking {
        server.enqueue(
            MockResponse().setResponseCode(200)
                .setHeader("Content-Type", "application/json")
                .setBody(
                    """
                    {
                      "id": "u1",
                      "name": "Alice GH",
                      "email": "alice@github.test",
                      "picture": "https://avatars.githubusercontent.com/u/987654321",
                      "githubUsername": "alice-gh",
                      "authProvider": "github"
                    }
                    """.trimIndent()
                )
        )
        val transport = HttpTransport(server.url("/").toString())
        val api = BackendApi(transport, FakeAuthRepository())

        val user = api.me()

        assertEquals("u1", user.id)
        assertEquals("Alice GH", user.name)
        assertEquals("https://avatars.githubusercontent.com/u/987654321", user.picture)
        assertEquals("alice-gh", user.githubUsername)
        assertEquals("github", user.authProvider)
        val request = server.takeRequest()
        assertNotNull(request)
        assertEquals("/api/v1/auth/me", request!!.path)
        assertEquals("GET", request.method)
        assertEquals("Bearer test-access-token", request.getHeader("Authorization"))
    }

    @Test
    fun updateProfile_replacesUserKeepsTokens_andIgnoresForeignUser() = runBlocking {
        val store = InMemorySessionStore()
        val auth = BackendAuthRepository(
            remote = AuthRemote(HttpTransport("http://127.0.0.1:1")),
            store = store,
            google = object : GoogleIdTokenProvider {
                override suspend fun idToken(): String = error("not used")
            }
        )
        val legacy = User("u1", "Old", "alice@github.test")
        val now = System.currentTimeMillis()
        auth.adoptSession(
            AuthResponse(
                accessToken = "access-1",
                accessExpiresAt = now + 600_000,
                refreshToken = "refresh-1",
                refreshExpiresAt = now + 3_600_000,
                user = legacy
            )
        )

        val fresh = legacy.copy(
            name = "Alice GH",
            picture = "https://avatars.githubusercontent.com/u/987654321",
            githubUsername = "alice-gh",
            authProvider = "github"
        )
        auth.updateProfile(fresh)

        assertEquals(AuthState.SignedIn(fresh), auth.state.value)
        assertNotNull(store.saved)
        assertEquals(fresh, store.saved!!.user)
        assertEquals("access-1", store.saved!!.tokens.accessToken)
        assertEquals("refresh-1", store.saved!!.tokens.refreshToken)
        assertEquals(now + 600_000, store.saved!!.tokens.accessExpiresAt)

        // Профиль другого пользователя не должен попасть в текущую сессию.
        auth.updateProfile(User("u2", "Other", "other@example.test", authProvider = "yandex"))
        assertEquals(AuthState.SignedIn(fresh), auth.state.value)
        assertEquals("u1", store.saved!!.user.id)
    }

    private class FakeAuthRepository : AuthRepository {
        override val state: kotlinx.coroutines.flow.StateFlow<AuthState> =
            kotlinx.coroutines.flow.MutableStateFlow(
                AuthState.SignedIn(User("u1", "Test User", "user@example.com"))
            )
        override suspend fun signIn() = Unit
        override suspend fun signOut() = Unit
        override suspend fun adoptSession(response: AuthResponse) = Unit
        override fun clearError() = Unit
        override suspend fun accessToken(): String = "test-access-token"
        override suspend fun refreshAfterRejection(rejectedAccessToken: String?): String? =
            "test-access-token"
        override fun currentRefreshToken(): String? = "refresh-token"
    }

    private class InMemorySessionStore : SessionStore {
        var saved: StoredSession? = null
        override fun load(): StoredSession? = saved
        override fun save(session: StoredSession) {
            saved = session
        }

        override fun clear() {
            saved = null
        }
    }
}
