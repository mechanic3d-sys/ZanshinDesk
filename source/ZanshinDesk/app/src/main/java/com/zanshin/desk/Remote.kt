package com.zanshin.desk

import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow

sealed interface ConnectionState {
    data object Connecting : ConnectionState
    data class Connected(val pingMs: Int, val fps: Int) : ConnectionState
    data class Failed(val reason: String) : ConnectionState
}

/** Сюда подключается WebRTC. Отмена сбора Flow должна закрывать соединение. */
interface RemoteConnection { fun connect(computer: Computer): Flow<ConnectionState> }

/**
 * Удалённое управление в 0.5.0 не реализовано. Host умеет только привязку,
 * heartbeat и статус Online/Offline, поэтому экран подключения честно сообщает об этом.
 */
class NoHostConnection : RemoteConnection {
    override fun connect(computer: Computer) = flow {
        emit(ConnectionState.Connecting)
        delay(1200)
        emit(
            ConnectionState.Failed(
                "Удалённое управление появится в следующих версиях: сейчас Windows Host передаёт только статус присутствия."
            )
        )
    }
}
