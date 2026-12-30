package com.zanshin.desk

import java.security.SecureRandom
import java.util.UUID

/** Режим запроса способа входа: обычный вход или привязка к уже открытому аккаунту. */
enum class AuthMode(val wire: String) {
    Login("login"),
    Link("link")
}

/**
 * OAuth-поток, ожидающий подтверждения в системном браузере (Custom Tabs).
 * clientNonce никогда не покидает приложение в URL редиректа: он передаётся
 * только на backend при старте и при обмене одноразового ticket.
 */
data class PendingOAuth(
    val flowId: String,
    val provider: String,
    val mode: AuthMode,
    val clientNonce: String,
    val authorizationUrl: String,
    val expiresAt: Long,
    val ticket: String? = null
)

sealed interface ProvidersState {
    data object Loading : ProvidersState
    data class Loaded(val providers: AuthProviders) : ProvidersState
    data class Error(val message: String) : ProvidersState
}

sealed interface IdentitiesState {
    data object Loading : IdentitiesState
    data class Loaded(val identities: List<AuthIdentity>) : IdentitiesState
    data class Error(val message: String) : IdentitiesState
}

data class AuthNotice(val message: String, val isError: Boolean)

sealed interface EmailFlowState {
    data object Hidden : EmailFlowState

    data class EnterEmail(
        val mode: AuthMode,
        val email: String = "",
        val sending: Boolean = false,
        val error: String? = null
    ) : EmailFlowState

    data class EnterCode(
        val mode: AuthMode,
        val email: String,
        val code: String = "",
        val verifying: Boolean = false,
        val resending: Boolean = false,
        val resendAvailableAt: Long = 0L,
        val expiresAt: Long = 0L,
        val error: String? = null,
        val notice: String? = null
    ) : EmailFlowState
}

data class UnlinkDialogState(
    val provider: String,
    val unlinking: Boolean = false,
    val error: String? = null
)

fun providerTitle(provider: String): String = when (provider) {
    "yandex" -> "Яндекс"
    "github" -> "GitHub"
    "email" -> "Электронная почта"
    "google" -> "Google"
    else -> provider
}

/** 256 бит энтропии: 64 hex-символа удовлетворяют требованию backend к clientNonce. */
fun generateClientNonce(random: SecureRandom = SecureRandom()): String {
    val bytes = ByteArray(32)
    random.nextBytes(bytes)
    return bytes.joinToString("") { byte -> (byte.toInt() and 0xFF).toString(16).padStart(2, '0') }
}

fun newFlowId(): String = UUID.randomUUID().toString()
