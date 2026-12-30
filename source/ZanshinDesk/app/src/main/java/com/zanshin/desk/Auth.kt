package com.zanshin.desk

import android.content.Context
import androidx.credentials.CredentialManager
import androidx.credentials.GetCredentialRequest
import androidx.credentials.exceptions.GetCredentialCancellationException
import androidx.credentials.exceptions.GetCredentialException
import androidx.security.crypto.EncryptedSharedPreferences
import androidx.security.crypto.MasterKey
import com.google.android.libraries.identity.googleid.GetGoogleIdOption
import com.google.android.libraries.identity.googleid.GoogleIdTokenCredential
import java.io.IOException
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable

@Serializable
data class User(
    val id: String,
    val name: String,
    val email: String,
    val picture: String? = null,
    /** Публичный GitHub login (например, `octocat`); не токен и не секрет. */
    val githubUsername: String? = null,
    /** Провайдер, которым authenticate-нута текущая сессия: github, yandex, email, google. */
    val authProvider: String? = null
)

@Serializable
data class AuthProviders(
    val yandex: Boolean = false,
    val github: Boolean = false,
    val email: Boolean = false,
    val google: Boolean = false
)

@Serializable
data class OAuthStartResponse(val authorizationUrl: String, val expiresAt: Long)

@Serializable
data class EmailRequestResponse(
    val status: String,
    val expiresAt: Long,
    val resendAfterSecs: Long
)

@Serializable
data class AuthIdentity(
    val provider: String,
    val email: String? = null,
    val emailVerified: Boolean = false,
    val createdAt: Long = 0L,
    val updatedAt: Long = 0L
)

sealed interface AuthState {
    data object SignedOut : AuthState
    data object Loading : AuthState
    data class SignedIn(val user: User) : AuthState
    data class Error(val message: String) : AuthState
}

val AuthState.user: User? get() = (this as? AuthState.SignedIn)?.user

@Serializable
data class AuthTokens(
    val accessToken: String,
    val accessExpiresAt: Long,
    val refreshToken: String,
    val refreshExpiresAt: Long
)

@Serializable
data class StoredSession(val user: User, val tokens: AuthTokens)

@Serializable
data class AuthResponse(
    val accessToken: String,
    val accessExpiresAt: Long,
    val refreshToken: String,
    val refreshExpiresAt: Long,
    val user: User
) {
    fun toStoredSession() = StoredSession(
        user = user,
        tokens = AuthTokens(accessToken, accessExpiresAt, refreshToken, refreshExpiresAt)
    )
}

/** Ошибка сценария входа, текст которой можно показать пользователю как есть. */
class AuthFlowException(message: String) : Exception(message)

interface AuthRepository {
    val state: StateFlow<AuthState>
    suspend fun signIn()
    suspend fun signOut()

    /** Сохраняет сессию, полученную после OAuth- или email-входа. */
    suspend fun adoptSession(response: AuthResponse)

    /**
     * Обновляет профиль (имя, аватар, GitHub username, способ входа) в уже
     * сохранённой сессии, не меняя токены. Используется после `/auth/me`
     * и после привязки GitHub, чтобы не запускать повторный OAuth.
     */
    suspend fun updateProfile(user: User) {}

    /** Сбрасывает прежнюю ошибку входа, когда пользователь выбирает другой способ. */
    fun clearError()

    /** Возвращает действующий access token, при необходимости обновляя сессию. */
    suspend fun accessToken(): String?

    /**
     * Вызывается после 401 или закрытия WebSocket с кодом 4001. Обновление
     * выполняется single-flight: параллельные запросы не тратят refresh token дважды.
     */
    suspend fun refreshAfterRejection(rejectedAccessToken: String?): String?

    fun currentRefreshToken(): String?
}

interface SessionStore {
    fun load(): StoredSession?
    fun save(session: StoredSession)
    fun clear()
}

/** Шифрует access/refresh token через ключ Android Keystore (AES-256-GCM). */
class EncryptedSessionStore(context: Context) : SessionStore {
    private val appContext = context.applicationContext
    private val prefs by lazy {
        val masterKey = MasterKey.Builder(appContext)
            .setKeyScheme(MasterKey.KeyScheme.AES256_GCM)
            .build()
        EncryptedSharedPreferences.create(
            appContext,
            "zanshin_session",
            masterKey,
            EncryptedSharedPreferences.PrefKeyEncryptionScheme.AES256_SIV,
            EncryptedSharedPreferences.PrefValueEncryptionScheme.AES256_GCM
        )
    }

    override fun load(): StoredSession? = runCatching {
        prefs.getString(KEY_SESSION, null)?.let { HttpJson.decodeFromString<StoredSession>(it) }
    }.getOrElse {
        runCatching { prefs.edit().remove(KEY_SESSION).apply() }
        null
    }

    override fun save(session: StoredSession) {
        runCatching { prefs.edit().putString(KEY_SESSION, HttpJson.encodeToString(StoredSession.serializer(), session)).apply() }
    }

    override fun clear() {
        runCatching { prefs.edit().remove(KEY_SESSION).apply() }
    }

    private companion object {
        const val KEY_SESSION = "session_v1"
    }
}

interface GoogleIdTokenProvider {
    suspend fun idToken(): String
}

/**
 * Официальный Google Sign-In через Credential Manager: приложение получает
 * Google ID Token, а проверяет его только backend.
 */
class CredentialManagerGoogleIdTokenProvider(
    context: Context,
    private val serverClientId: String
) : GoogleIdTokenProvider {
    private val appContext = context.applicationContext

    override suspend fun idToken(): String {
        if (serverClientId.isBlank()) {
            throw AuthFlowException(
                "Вход через Google не настроен: укажите ZANSHIN_GOOGLE_WEB_CLIENT_ID при сборке приложения."
            )
        }
        val option = GetGoogleIdOption.Builder()
            .setFilterByAuthorizedAccounts(false)
            .setServerClientId(serverClientId)
            .setAutoSelectEnabled(false)
            .build()
        val request = GetCredentialRequest.Builder()
            .addCredentialOption(option)
            .build()

        val response = try {
            CredentialManager.create(appContext).getCredential(appContext, request)
        } catch (e: GetCredentialCancellationException) {
            throw AuthFlowException("Вход отменён")
        } catch (e: GetCredentialException) {
            throw AuthFlowException(
                "Не удалось войти через Google. Проверьте настройки Google Sign-In и подключение к интернету."
            )
        }

        val credential = response.credential
        if (credential.type != GoogleIdTokenCredential.TYPE_GOOGLE_ID_TOKEN_CREDENTIAL) {
            throw AuthFlowException("Google не вернул ID Token.")
        }
        return try {
            if (credential is GoogleIdTokenCredential) {
                credential.idToken
            } else {
                GoogleIdTokenCredential.createFrom(credential.data).idToken
            }
        } catch (e: Exception) {
            throw AuthFlowException("Не удалось прочитать Google ID Token.")
        }
    }
}

/**
 * Реальная реализация AuthRepository: собственная сессия ZanshinDesk
 * (короткий JWT + ротируемый refresh token). Сессию можно получить через
 * Google ID Token (совместимость с 0.5.0), OAuth-обмен Яндекс ID / GitHub
 * (`adoptSession`) или подтверждение кода из письма.
 */
class BackendAuthRepository(
    private val remote: AuthRemote,
    private val store: SessionStore,
    private val google: GoogleIdTokenProvider
) : AuthRepository {
    private val _state = MutableStateFlow<AuthState>(AuthState.SignedOut)
    override val state: StateFlow<AuthState> = _state.asStateFlow()

    private val session = AtomicReference<StoredSession?>(null)
    private val refreshMutex = Mutex()

    init {
        val restored = store.load()
        if (restored != null) {
            session.set(restored)
            _state.value = AuthState.SignedIn(restored.user)
        }
    }

    override suspend fun signIn() {
        if (_state.value == AuthState.Loading) return
        _state.value = AuthState.Loading
        try {
            val idToken = google.idToken()
            val response = remote.google(idToken)
            val stored = response.toStoredSession()
            session.set(stored)
            store.save(stored)
            _state.value = AuthState.SignedIn(stored.user)
        } catch (e: CancellationException) {
            val restored = session.get()
            _state.value = restored?.let { AuthState.SignedIn(it.user) } ?: AuthState.SignedOut
            throw e
        } catch (e: Exception) {
            _state.value = AuthState.Error(friendlyLoginError(e))
        }
    }

    override suspend fun signOut() {
        val previous = session.getAndSet(null)
        store.clear()
        _state.value = AuthState.SignedOut
        if (previous == null) return
        // Локальные данные уже очищены; отзыв на сервере — best effort.
        withContext(NonCancellable) {
            runCatching { remote.logout(previous.tokens.refreshToken) }
        }
    }

    override suspend fun adoptSession(response: AuthResponse) {
        refreshMutex.withLock {
            val stored = response.toStoredSession()
            session.set(stored)
            store.save(stored)
            _state.value = AuthState.SignedIn(stored.user)
        }
    }

    override suspend fun updateProfile(user: User) {
        refreshMutex.withLock {
            val current = session.get() ?: return@withLock
            // Профиль применяется только к тому же пользователю и не трогает токены.
            if (current.user.id != user.id) return@withLock
            if (current.user == user) return@withLock
            val updated = current.copy(user = user)
            session.set(updated)
            store.save(updated)
            _state.value = AuthState.SignedIn(user)
        }
    }

    override fun clearError() {
        if (_state.value is AuthState.Error) _state.value = AuthState.SignedOut
    }

    override suspend fun accessToken(): String? {
        val current = session.get() ?: return null
        if (current.tokens.accessExpiresAt > System.currentTimeMillis() + ACCESS_REFRESH_SKEW_MS) {
            return current.tokens.accessToken
        }
        return refreshLocked(rejectedAccessToken = null)
    }

    override suspend fun refreshAfterRejection(rejectedAccessToken: String?): String? =
        refreshLocked(rejectedAccessToken)

    override fun currentRefreshToken(): String? = session.get()?.tokens?.refreshToken

    private suspend fun refreshLocked(rejectedAccessToken: String?): String? = refreshMutex.withLock {
        val current = session.get() ?: return@withLock null
        val now = System.currentTimeMillis()

        // Пока ждали блокировку, другой запрос уже мог обновить сессию.
        if (rejectedAccessToken != null &&
            current.tokens.accessToken != rejectedAccessToken &&
            current.tokens.accessExpiresAt > now + ACCESS_REFRESH_SKEW_MS
        ) {
            return@withLock current.tokens.accessToken
        }
        if (rejectedAccessToken == null &&
            current.tokens.accessExpiresAt > now + ACCESS_REFRESH_SKEW_MS
        ) {
            return@withLock current.tokens.accessToken
        }

        val response = try {
            remote.refresh(current.tokens.refreshToken)
        } catch (e: ApiException) {
            if (e.status == 400 || e.status == 401 || e.status == 403) {
                expireSessionLocked()
                return@withLock null
            }
            throw e
        }
        // IOException (нет сети, таймаут, 5xx) пробрасывается: сессию не сбрасываем,
        // чтобы пользователь мог повторить попытку после восстановления связи.

        val updated = response.toStoredSession()
        session.set(updated)
        store.save(updated)
        _state.value = AuthState.SignedIn(updated.user)
        updated.tokens.accessToken
    }

    private fun expireSessionLocked() {
        session.set(null)
        store.clear()
        _state.value = AuthState.Error("Сессия истекла. Войдите снова.")
    }

    private fun friendlyLoginError(error: Throwable): String = when (error) {
        is AuthFlowException -> error.message ?: "Не удалось выполнить вход."
        is ApiException -> error.message
        is IOException -> friendlyNetworkMessage(error)
        else -> "Не удалось войти. Попробуйте ещё раз."
    }

    private companion object {
        const val ACCESS_REFRESH_SKEW_MS = 60_000L
    }
}
