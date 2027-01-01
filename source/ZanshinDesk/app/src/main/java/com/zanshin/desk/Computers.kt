package com.zanshin.desk

import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.serialization.Serializable

@Serializable
data class Computer(
    val id: String,
    val name: String,
    val hostname: String,
    val isOnline: Boolean,
    val lastSeen: Long? = null,
    val createdAt: Long,
    val platform: String,
    val accountId: String,
    val lastConnectedAt: Long? = null,
    // 0.7.1: безопасные данные телефона, с которого привязан компьютер
    // (отдаёт только backend; старые серверы этих полей не присылают).
    val clientDeviceName: String? = null,
    val clientDeviceModel: String? = null,
    val clientDevicePlatform: String? = null,
    val clientDeviceOsVersion: String? = null,
    val clientLastActiveAt: Long? = null
)

@Serializable
data class PairingCode(val code: String, val expiresAt: Long)

/**
 * Безопасные данные телефона, которые Android передаёт при создании кода
 * привязки: только имя, модель, платформа и версия ОС. Ни IP, ни серийный
 * номер, ни рекламный идентификатор, ни токены сюда не попадают.
 */
@Serializable
data class ClientDeviceInfo(
    val name: String? = null,
    val model: String? = null,
    val platform: String? = null,
    val osVersion: String? = null
)

/**
 * Контракт API устройств Android-клиента. Владельца определяет сервер по
 * access token, поэтому accountId здесь не передаётся.
 */
interface DeviceApi {
    suspend fun fetch(): List<Computer>

    /** Полные списки устройств после каждого изменения, включая Online/Offline (WebSocket). */
    fun updates(): Flow<List<Computer>>

    /**
     * Одноразовый код, которым Windows Host привязывается к аккаунту.
     * [device] — безопасные данные этого телефона (необязательны для
     * совместимости со старыми серверами).
     */
    suspend fun createPairingCode(device: ClientDeviceInfo? = null): PairingCode

    /** Удаляет компьютер из аккаунта. Backend проверяет владельца по сессии. */
    suspend fun delete(computerId: String)
}

class HttpDeviceApi(private val api: BackendApi) : DeviceApi {
    override suspend fun fetch(): List<Computer> = api.fetchComputers()
    override fun updates(): Flow<List<Computer>> = api.updates()
    override suspend fun createPairingCode(device: ClientDeviceInfo?): PairingCode =
        api.createPairingCode(device)
    override suspend fun delete(computerId: String) = api.deleteComputer(computerId)
}

sealed interface ComputersState {
    data object Loading : ComputersState
    data object Empty : ComputersState
    data class Content(val computers: List<Computer>) : ComputersState
    data class Error(val message: String) : ComputersState
}

class ComputerRepository(private val api: DeviceApi) {
    private val _state = MutableStateFlow<ComputersState>(ComputersState.Loading)
    val state: StateFlow<ComputersState> = _state.asStateFlow()

    private var generation = 0L
    private var activeAccountId: String? = null

    /**
     * Начинает новую сессию списка устройств. Generation защищает от поздних
     * ответов прошлого аккаунта: они не могут попасть в состояние нового.
     */
    fun reset(accountId: String?) {
        generation++
        activeAccountId = accountId
        _state.value = ComputersState.Loading
    }

    suspend fun refresh() {
        val myGeneration = generation
        val accountId = activeAccountId
        if (accountId == null) {
            if (myGeneration == generation) _state.value = ComputersState.Empty
            return
        }
        // Keep the previous error visible while retrying.
        try {
            val list = kotlinx.coroutines.withTimeoutOrNull(20_000L) { api.fetch() }
                ?: throw java.net.SocketTimeoutException("Список ПК не получен за 20 секунд")
            if (myGeneration == generation && activeAccountId == accountId) publish(list)
        } catch (e: CancellationException) {
            throw e
        } catch (e: IOException) {
            if (myGeneration == generation && activeAccountId == accountId) {
                _state.value = ComputersState.Error(friendlyNetworkMessage(e))
            }
        }
    }

    suspend fun observeUpdates() {
        val myGeneration = generation
        if (activeAccountId == null) return
        try {
            api.updates().collect { list ->
                if (myGeneration == generation) publish(list)
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            // Ошибки сокета обычно переподключаются внутри api.updates(); сюда
            // попадают только неожиданные сбои. Не роняем приложение и не стираем
            // уже загруженный список (в том числе после успешного OAuth-входа).
            if (myGeneration == generation && _state.value !is ComputersState.Content) {
                _state.value = ComputersState.Error(friendlyNetworkMessage(e))
            }
        }
    }

    // Сервер присылает полный список только собственных устройств аккаунта.
    // Клиент больше не фильтрует по accountId: изоляция обеспечивается backend.
    private fun publish(list: List<Computer>) {
        _state.value = if (list.isEmpty()) {
            ComputersState.Empty
        } else {
            ComputersState.Content(list.sortedBy { it.createdAt })
        }
    }
}
