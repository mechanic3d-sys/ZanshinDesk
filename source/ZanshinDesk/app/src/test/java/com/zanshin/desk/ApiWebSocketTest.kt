package com.zanshin.desk

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class ApiWebSocketTest {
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
    fun wsUrl_httpBase_usesHttpSchemeAndPreservesPathQueryAndPort() {
        val transport = HttpTransport("http://10.0.2.2:8080/")

        val url = transport.wsUrl("/api/v1/devices/ws?since=123&filter=online%20only")

        // HttpUrl не принимает ws/wss; OkHttp WebSocket API сам делает upgrade по http.
        assertEquals("http", url.scheme)
        assertNotEquals("ws", url.scheme)
        assertEquals("10.0.2.2", url.host)
        assertEquals(8080, url.port)
        assertEquals("/api/v1/devices/ws", url.encodedPath)
        assertEquals("123", url.queryParameter("since"))
        assertEquals("online only", url.queryParameter("filter"))
        assertEquals(2, url.querySize)
    }

    @Test
    fun wsUrl_httpsBase_usesHttpsSchemeAndPreservesPathQueryAndPort() {
        val transport = HttpTransport("https://backend.example.com:8443")

        val url = transport.wsUrl("/api/v1/devices/ws?resume=abc")

        // https в OkHttp WebSocket означает wss (TLS + WebSocket upgrade).
        assertEquals("https", url.scheme)
        assertNotEquals("wss", url.scheme)
        assertEquals("backend.example.com", url.host)
        assertEquals(8443, url.port)
        assertEquals("/api/v1/devices/ws", url.encodedPath)
        assertEquals("resume=abc", url.encodedQuery)
    }

    @Test
    fun wsUrl_acceptsAuthorizationHeaderAndKeepsQuery() {
        val transport = HttpTransport("https://api.example.com")

        val request = Request.Builder()
            .url(transport.wsUrl("/api/v1/devices/ws?slot=1"))
            .header("Authorization", "Bearer token-123")
            .build()

        assertEquals("https", request.url.scheme)
        assertEquals("/api/v1/devices/ws", request.url.encodedPath)
        assertEquals("1", request.url.queryParameter("slot"))
        assertEquals("Bearer token-123", request.header("Authorization"))
    }

    @Test
    fun updates_connectsOverWebSocket_emitsDevicesAndCancelsSocket() = runBlocking {
        val serverClosed = CountDownLatch(1)
        server.enqueue(
            MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                override fun onOpen(webSocket: WebSocket, response: Response) {
                    webSocket.send(DEVICE_JSON)
                }

                override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                    serverClosed.countDown()
                }

                override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                    serverClosed.countDown()
                }
            })
        )
        val api = BackendApi(HttpTransport(server.url("/").toString()), FakeAuthRepository())

        val devices = withTimeout(5_000) { api.updates().first() }

        assertEquals(1, devices.size)
        assertEquals("c1", devices.single().id)
        val handshake = server.takeRequest(5, TimeUnit.SECONDS)
        assertNotNull(handshake)
        assertEquals("/api/v1/devices/ws", handshake!!.path)
        assertEquals("Bearer test-access-token", handshake.getHeader("Authorization"))
        assertTrue("flow cancellation should close the WebSocket", serverClosed.await(5, TimeUnit.SECONDS))
    }

    @Test
    fun updates_reconnectsAfterHandshakeFailure_andRepeatsAuthHeader() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(503))
        server.enqueue(
            MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                override fun onOpen(webSocket: WebSocket, response: Response) {
                    webSocket.send(DEVICE_JSON)
                }
            })
        )
        val api = BackendApi(HttpTransport(server.url("/").toString()), FakeAuthRepository())

        // Первая попытка получает 503, после паузы в 1 с открывается второй сокет.
        val devices = withTimeout(7_000) { api.updates().first() }

        assertEquals("c1", devices.single().id)
        assertEquals(2, server.requestCount)
        val first = server.takeRequest(5, TimeUnit.SECONDS)!!
        val second = server.takeRequest(5, TimeUnit.SECONDS)!!
        assertEquals("/api/v1/devices/ws", first.path)
        assertEquals("/api/v1/devices/ws", second.path)
        assertEquals("Bearer test-access-token", first.getHeader("Authorization"))
        assertEquals("Bearer test-access-token", second.getHeader("Authorization"))
    }

    @Test
    fun websocketFailure_doesNotCancelOAuthSession_and_cancelStopsReconnect() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(503))
        val transport = HttpTransport(server.url("/").toString())
        val store = InMemorySessionStore()
        val auth = BackendAuthRepository(
            remote = AuthRemote(transport),
            store = store,
            google = object : GoogleIdTokenProvider {
                override suspend fun idToken(): String = error("Google token is not used")
            }
        )
        val now = System.currentTimeMillis()
        val user = User("u1", "Test User", "user@example.com")
        val response = AuthResponse(
            accessToken = "access-token",
            accessExpiresAt = now + 600_000,
            refreshToken = "refresh-token",
            refreshExpiresAt = now + 3_600_000,
            user = user
        )
        auth.adoptSession(response)
        assertEquals(AuthState.SignedIn(user), auth.state.value)

        val api = BackendApi(transport, auth)
        val collector = launch(Dispatchers.Default) { api.updates().collect { } }
        try {
            val handshake = server.takeRequest(5, TimeUnit.SECONDS)
            assertNotNull(handshake)
            assertEquals("Bearer access-token", handshake!!.getHeader("Authorization"))
            delay(200)

            // Ошибка WebSocket-подключения (503) не должна сбрасывать сессию OAuth.
            assertEquals(AuthState.SignedIn(user), auth.state.value)
            assertNotNull(store.saved)
            assertEquals("refresh-token", auth.currentRefreshToken())
            assertEquals("access-token", store.saved?.tokens?.accessToken)
        } finally {
            withTimeout(5_000) { collector.cancelAndJoin() }
        }

        val requestsAfterCancel = server.requestCount
        delay(1_300)
        assertEquals("cancelled collector must not reconnect", requestsAfterCancel, server.requestCount)
        assertEquals(AuthState.SignedIn(user), auth.state.value)
        assertNotNull(store.saved)
    }

    @Test
    fun cancellingUpdates_closesOpenWebSocketAndDoesNotReconnect() = runBlocking {
        val opened = CountDownLatch(1)
        val serverClosed = CountDownLatch(1)
        server.enqueue(
            MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                override fun onOpen(webSocket: WebSocket, response: Response) {
                    opened.countDown()
                }

                override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                    serverClosed.countDown()
                }

                override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                    serverClosed.countDown()
                }
            })
        )
        val api = BackendApi(HttpTransport(server.url("/").toString()), FakeAuthRepository())
        val collector = launch(Dispatchers.Default) { api.updates().collect { } }
        assertTrue("WebSocket should connect", opened.await(5, TimeUnit.SECONDS))

        withTimeout(5_000) { collector.cancelAndJoin() }
        assertTrue("server should see the socket cancelled", serverClosed.await(5, TimeUnit.SECONDS))

        val requestsAfterCancel = server.requestCount
        delay(1_300)
        assertEquals(requestsAfterCancel, server.requestCount)
    }

    @Test
    fun computerRepository_observeUpdates_doesNotPropagateUnexpectedFailure() = runBlocking {
        val repository = ComputerRepository(ThrowingDeviceApi())
        repository.reset("u1")
        repository.refresh()
        assertTrue(repository.state.value is ComputersState.Content)

        repository.observeUpdates()

        assertTrue(
            "already loaded device list must survive a WebSocket setup failure",
            repository.state.value is ComputersState.Content
        )
    }

    private class FakeAuthRepository : AuthRepository {
        private val _state = MutableStateFlow<AuthState>(
            AuthState.SignedIn(User("u1", "Test User", "user@example.com"))
        )
        override val state: StateFlow<AuthState> = _state

        override suspend fun signIn() = Unit
        override suspend fun signOut() = Unit
        override suspend fun adoptSession(response: AuthResponse) = Unit
        override fun clearError() = Unit
        override suspend fun accessToken(): String = "test-access-token"
        override suspend fun refreshAfterRejection(rejectedAccessToken: String?): String? = "test-access-token"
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

    private class ThrowingDeviceApi : DeviceApi {
        private val computers = listOf(
            Computer(
                id = "c1",
                name = "Test PC",
                hostname = "test-pc",
                isOnline = true,
                lastSeen = 123,
                createdAt = 100,
                platform = "windows",
                accountId = "u1",
                lastConnectedAt = null
            )
        )

        override suspend fun fetch(): List<Computer> = computers

        override fun updates(): Flow<List<Computer>> = flow {
            throw IllegalStateException("Unexpected WebSocket setup failure")
        }

        override suspend fun createPairingCode(device: ClientDeviceInfo?): PairingCode =
            PairingCode("AAAA-BBBB", 1)

        override suspend fun delete(computerId: String) = Unit
    }

    private companion object {
        const val DEVICE_JSON = """[
            {
              "id": "c1",
              "name": "Test PC",
              "hostname": "test-pc",
              "isOnline": true,
              "lastSeen": 123,
              "createdAt": 100,
              "platform": "windows",
              "accountId": "u1",
              "lastConnectedAt": null
            }
        ]"""
    }
}
