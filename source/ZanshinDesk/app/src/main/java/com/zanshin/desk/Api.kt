package com.zanshin.desk

import java.io.IOException
import java.net.ConnectException
import java.net.SocketTimeoutException
import java.net.UnknownHostException
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.decodeFromString
import kotlinx.serialization.encodeToString
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull

val HttpJson = kotlinx.serialization.json.Json {
    ignoreUnknownKeys = true
    encodeDefaults = true
    explicitNulls = false
}

private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()

@Serializable
private data class ErrorEnvelope(val error: ErrorBody)

@Serializable
private data class ErrorBody(val code: String, val message: String)

@Serializable
private data class GoogleAuthRequest(val idToken: String)

@Serializable
private data class RefreshRequest(val refreshToken: String)

@Serializable
private data class LogoutRequest(val refreshToken: String)

@Serializable
private data class OAuthStartRequest(val mode: String? = null, val clientNonce: String)

@Serializable
private data class OAuthExchangeRequest(val ticket: String, val clientNonce: String)

@Serializable
private data class EmailRequest(val email: String, val mode: String? = null)

@Serializable
private data class EmailVerifyRequest(val email: String, val code: String, val mode: String? = null)

@Serializable
private data class UnlinkIdentityRequest(val confirm: Boolean)

/** 0.7.1: тело запроса кода привязки с безопасными данными телефона. */
@Serializable
private data class CreatePairingCodeRequest(val clientDevice: ClientDeviceInfo)

@Serializable
private data class IdentitiesEnvelope(val identities: List<AuthIdentity>)

/** Ошибка, которую вернул backend в едином формате {"error":{"code","message"}}. */
open class ApiException(
    val status: Int,
    val code: String,
    override val message: String
) : IOException(message)

/** Локальной сессии нет либо refresh token больше не принимается сервером. */
class SessionExpiredException(message: String = "Требуется вход в аккаунт") : IOException(message)

/** Сервер отклонил конкретный access token (401 по HTTP или код 4001 у WebSocket). */
class AccessTokenRejectedException(
    val rejectedToken: String,
    message: String = "Сессия истекла"
) : IOException(message)

fun friendlyNetworkMessage(error: Throwable): String = when (error) {
    is SessionExpiredException -> error.message ?: "Требуется вход в аккаунт"
    is ApiException -> error.message
    is UnknownHostException, is ConnectException ->
        "Нет соединения с сервером ZanshinDesk. Проверьте интернет и адрес сервера."
    is SocketTimeoutException ->
        "Сервер ZanshinDesk не отвечает. Попробуйте ещё раз."
    is SSLException ->
        "Не удалось установить защищённое соединение с сервером."
    else -> error.message?.takeIf { it.isNotBlank() }
        ?: "Ошибка сети. Проверьте подключение и попробуйте ещё раз."
}

class HttpTransport(baseUrl: String) {
    private val base = (baseUrl.trim().ifEmpty { "http://10.0.2.2:8080" }.trimEnd('/'))
        .toHttpUrlOrNull()
        ?: throw IllegalArgumentException("Некорректный адрес backend: $baseUrl")

    val client: OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(10, TimeUnit.SECONDS)
        .readTimeout(30, TimeUnit.SECONDS)
        .writeTimeout(30, TimeUnit.SECONDS)
        .callTimeout(45, TimeUnit.SECONDS)
        .retryOnConnectionFailure(true)
        .backendRoutes(base)
        .build()

    fun url(path: String): okhttp3.HttpUrl {
        val trimmed = path.trim()
        val queryIndex = trimmed.indexOf('?')
        val rawPath = if (queryIndex >= 0) trimmed.substring(0, queryIndex) else trimmed
        val rawQuery = if (queryIndex >= 0) trimmed.substring(queryIndex + 1) else null
        return base.newBuilder()
            .addPathSegments(rawPath.trimStart('/'))
            .apply { if (!rawQuery.isNullOrEmpty()) encodedQuery(rawQuery) }
            .build()
    }

    /**
     * URL для OkHttp WebSocket API. HttpUrl поддерживает только http/https
     * (ws/wss он отклоняет с IllegalArgumentException); OkHttp сам выполняет
     * WebSocket-upgrade и использует TLS для https, то есть https -> wss,
     * http -> ws. Путь, query-параметры и порт base сохраняются.
     */
    fun wsUrl(path: String): okhttp3.HttpUrl = url(path)

    fun execute(request: Request): String {
        client.newCall(request).execute().use { response ->
            val raw = response.body?.string().orEmpty()
            if (!response.isSuccessful) throw parseError(response, raw)
            return raw
        }
    }

    private fun parseError(response: Response, raw: String): ApiException {
        val envelope = raw.takeIf { it.isNotBlank() }?.let {
            runCatching { HttpJson.decodeFromString<ErrorEnvelope>(it) }.getOrNull()
        }
        return ApiException(
            status = response.code,
            code = envelope?.error?.code ?: "http_${response.code}",
            message = envelope?.error?.message ?: "Сервер ZanshinDesk вернул ошибку ${response.code}."
        )
    }
}

/** Неаутентифицированные запросы входа/обновления/выхода. */
class AuthRemote(private val transport: HttpTransport) {
    suspend fun google(idToken: String): AuthResponse = withContext(Dispatchers.IO) {
        HttpJson.decodeFromString(
            post("/api/v1/auth/google", HttpJson.encodeToString(GoogleAuthRequest(idToken)))
        )
    }

    suspend fun providers(): AuthProviders = withContext(Dispatchers.IO) {
        HttpJson.decodeFromString(get("/api/v1/auth/providers"))
    }

    suspend fun oauthStart(provider: String, mode: String, clientNonce: String): OAuthStartResponse =
        withContext(Dispatchers.IO) {
            HttpJson.decodeFromString(
                post(
                    "/api/v1/auth/$provider/start",
                    HttpJson.encodeToString(OAuthStartRequest(mode = mode, clientNonce = clientNonce))
                )
            )
        }

    suspend fun oauthExchange(ticket: String, clientNonce: String): AuthResponse =
        withContext(Dispatchers.IO) {
            HttpJson.decodeFromString(
                post(
                    "/api/v1/auth/oauth/exchange",
                    HttpJson.encodeToString(OAuthExchangeRequest(ticket = ticket, clientNonce = clientNonce))
                )
            )
        }

    suspend fun emailRequest(email: String, mode: String): EmailRequestResponse =
        withContext(Dispatchers.IO) {
            HttpJson.decodeFromString(
                post(
                    "/api/v1/auth/email/request",
                    HttpJson.encodeToString(EmailRequest(email = email, mode = mode))
                )
            )
        }

    suspend fun emailVerifyLogin(email: String, code: String): AuthResponse =
        withContext(Dispatchers.IO) {
            HttpJson.decodeFromString(
                post(
                    "/api/v1/auth/email/verify",
                    HttpJson.encodeToString(EmailVerifyRequest(email = email, code = code, mode = AuthMode.Login.wire))
                )
            )
        }

    suspend fun refresh(refreshToken: String): AuthResponse = withContext(Dispatchers.IO) {
        HttpJson.decodeFromString(
            post("/api/v1/auth/refresh", HttpJson.encodeToString(RefreshRequest(refreshToken)))
        )
    }

    suspend fun logout(refreshToken: String) {
        withContext(Dispatchers.IO) {
            post("/api/v1/auth/logout", HttpJson.encodeToString(LogoutRequest(refreshToken)))
        }
    }

    private fun get(path: String): String = transport.execute(
        Request.Builder().url(transport.url(path)).get().build()
    )

    private fun post(path: String, body: String): String = transport.execute(
        Request.Builder()
            .url(transport.url(path))
            .post(body.toRequestBody(JSON_MEDIA_TYPE))
            .build()
    )
}

/**
 * Аутентифицированный API Android-клиента. Владелец устройств определяется
 * сервером по access token; accountId в запросах устройств не передаётся.
 */
class BackendApi(
    private val transport: HttpTransport,
    private val auth: AuthRepository
) {
    suspend fun fetchComputers(): List<Computer> =
        HttpJson.decodeFromString(authorizedExecute("GET", "/api/v1/computers"))

    suspend fun createPairingCode(device: ClientDeviceInfo? = null): PairingCode {
        val body = device?.let { HttpJson.encodeToString(CreatePairingCodeRequest(clientDevice = it)) }
        return HttpJson.decodeFromString(authorizedExecute("POST", "/api/v1/pairing-codes", body))
    }

    suspend fun deleteComputer(computerId: String) {
        authorizedExecute("DELETE", "/api/v1/computers/$computerId")
    }

    // --- 0.6.0: связанные способы входа и их привязка к текущему аккаунту ---

    suspend fun identities(): List<AuthIdentity> = decodeIdentities(
        authorizedExecute("GET", "/api/v1/auth/identities")
    )

    suspend fun unlinkIdentity(provider: String): List<AuthIdentity> = decodeIdentities(
        authorizedExecute(
            "POST",
            "/api/v1/auth/identities/$provider/unlink",
            HttpJson.encodeToString(UnlinkIdentityRequest(confirm = true))
        )
    )

    suspend fun oauthLinkStart(provider: String, clientNonce: String): OAuthStartResponse =
        HttpJson.decodeFromString(
            authorizedExecute(
                "POST",
                "/api/v1/auth/$provider/start",
                HttpJson.encodeToString(OAuthStartRequest(mode = AuthMode.Link.wire, clientNonce = clientNonce))
            )
        )

    suspend fun oauthLinkExchange(ticket: String, clientNonce: String): List<AuthIdentity> = decodeIdentities(
        authorizedExecute(
            "POST",
            "/api/v1/auth/link/oauth/exchange",
            HttpJson.encodeToString(OAuthExchangeRequest(ticket = ticket, clientNonce = clientNonce))
        )
    )

    suspend fun requestEmailLinkCode(email: String): EmailRequestResponse = HttpJson.decodeFromString(
        authorizedExecute(
            "POST",
            "/api/v1/auth/email/request",
            HttpJson.encodeToString(EmailRequest(email = email, mode = AuthMode.Link.wire))
        )
    )

    suspend fun verifyEmailLink(email: String, code: String): List<AuthIdentity> = decodeIdentities(
        authorizedExecute(
            "POST",
            "/api/v1/auth/email/verify",
            HttpJson.encodeToString(EmailVerifyRequest(email = email, code = code, mode = AuthMode.Link.wire))
        )
    )

    private fun decodeIdentities(raw: String): List<AuthIdentity> =
        HttpJson.decodeFromString<IdentitiesEnvelope>(raw).identities

    private suspend fun authorizedExecute(method: String, path: String, body: String? = null): String {
        val token = auth.accessToken() ?: throw SessionExpiredException()
        try {
            return executeWithToken(token, method, path, body)
        } catch (e: ApiException) {
            if (e.status != 401) throw e
            val refreshed = auth.refreshAfterRejection(token)
                ?: throw SessionExpiredException(e.message)
            return try {
                executeWithToken(refreshed, method, path, body)
            } catch (second: ApiException) {
                if (second.status == 401) {
                    auth.refreshAfterRejection(refreshed)
                    throw SessionExpiredException(second.message)
                }
                throw second
            }
        }
    }

    private suspend fun executeWithToken(
        token: String,
        method: String,
        path: String,
        body: String?
    ): String = withContext(Dispatchers.IO) {
        val builder = Request.Builder()
            .url(transport.url(path))
            .header("Authorization", "Bearer $token")
        when (method) {
            "GET" -> builder.get()
            "DELETE" -> builder.delete()
            else -> builder.post((body ?: "").toRequestBody(JSON_MEDIA_TYPE))
        }
        transport.execute(builder.build())
    }

    /**
     * Поток полных списков устройств с WebSocket-обновлениями. При обрыве связи
     * соединение переподключается с нарастающей паузой; при истечении access token
     * сессия обновляется и сокет открывается заново. Последний успешный список
     * остаётся в UI, пока идёт переподключение.
     */
    fun updates(): Flow<List<Computer>> = flow {
        var attempt = 0
        while (currentCoroutineContext().isActive) {
            try {
                openUpdatesSocket().collect { list ->
                    attempt = 0
                    emit(list)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: AccessTokenRejectedException) {
                try {
                    auth.refreshAfterRejection(e.rejectedToken)
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Exception) {
                    // Сеть недоступна или refresh временно не удался — повторим с паузой;
                    // успешная сессия при этом не сбрасывается.
                }
            } catch (_: IOException) {
                // Обрыв связи или штатное закрытие сокета — переподключаемся.
            } catch (_: Exception) {
                // Любая неожиданная ошибка WebSocket-клиента (например, Runtime
                // exception при создании сокета) не должна ронять приложение или
                // отменять OAuth-сессию: переподключаемся с нарастающей паузой.
            }

            val delayMs = minOf(15_000L, 1_000L shl attempt.coerceIn(0, 4))
            attempt = (attempt + 1).coerceAtMost(4)
            delay(delayMs)
        }
    }

    private fun openUpdatesSocket(): Flow<List<Computer>> = callbackFlow {
        val token = auth.accessToken() ?: throw SessionExpiredException()
        val request = Request.Builder()
            .url(transport.wsUrl("/api/v1/devices/ws"))
            .header("Authorization", "Bearer $token")
            .build()

        val listener = object : WebSocketListener() {
            override fun onMessage(webSocket: WebSocket, text: String) {
                try {
                    trySend(HttpJson.decodeFromString<List<Computer>>(text))
                } catch (e: Exception) {
                    close(IOException("Сервер прислал некорректные данные обновлений", e))
                }
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(1000, null)
                when (code) {
                    WS_TOKEN_EXPIRED -> close(
                        AccessTokenRejectedException(token, "Сессия обновлений истекла")
                    )
                    else -> close(IOException("Соединение обновлений закрыто сервером"))
                }
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                if (code == WS_TOKEN_EXPIRED) {
                    close(AccessTokenRejectedException(token, "Сессия обновлений истекла"))
                } else {
                    close(IOException("Соединение обновлений закрыто"))
                }
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                if (response?.code == 401) {
                    close(AccessTokenRejectedException(token, "Сессия истекла"))
                } else {
                    close(IOException(friendlyNetworkMessage(t), t))
                }
            }
        }

        val socket = transport.client.newWebSocket(request, listener)
        awaitClose { socket.cancel() }
    }

    private companion object {
        const val WS_TOKEN_EXPIRED = 4001
    }
}
