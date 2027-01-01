package com.zanshin.desk

import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import org.webrtc.VideoSink

sealed interface ConnectionState {
    data object Connecting : ConnectionState

    /**
     * Идёт видеотрансляция. Метрики приходят из RTCStats и могут быть null,
     * пока WebRTC не начал отдавать статистику. [videoWidth]/[videoHeight] —
     * размер декодируемого кадра (нужен для точного пересчёта касаний в
     * координаты рабочего стола с учётом letterbox). [paused] — Host
     * приостановил передачу видео.
     */
    data class Connected(
        val pingMs: Int?,
        val fps: Int?,
        val bitrateKbps: Int? = null,
        val videoWidth: Int? = null,
        val videoHeight: Int? = null,
        val paused: Boolean = false,
        val framesDecoded: Long? = null,
        val framesDropped: Long? = null,
        val jitterMs: Int? = null,
        val packetsLost: Long? = null,
        val packetLossPercent: Int? = null,
        val codec: String? = null,
        val targetFps: Int? = null,
        val targetBitrateKbps: Int? = null,
        val encoder: String? = null,
        val hardware: Boolean? = null,
        /** Host-side DXGI capture rate (updates only when the desktop changes). */
        val captureFps: Int? = null,
        /** Host-side encoder submissions per second. */
        val encodeFps: Int? = null,
        /** Renderer frames presented on Android. */
        val renderFps: Int? = null,
        val diagnostics: Map<String, String> = emptyMap()
    ) : ConnectionState

    /** Сессия была создана, но связь прервалась — идёт автоматическое переподключение. */
    data class Reconnecting(
        val attempt: Int,
        val reason: String? = null
    ) : ConnectionState

    data class Failed(val reason: String) : ConnectionState
}

/** Сюда подключается WebRTC. Отмена сбора Flow должна закрывать соединение. */
interface RemoteConnection {
    fun connect(computer: Computer): Flow<ConnectionState>

    /** Прикрепляет/открепляет видеорендерер (SurfaceViewRenderer) к активному треку. */
    fun attachRenderer(renderer: VideoSink) {}

    fun detachRenderer(renderer: VideoSink) {}

    /**
     * Отправляет JSON-команду по DataChannel `control` (мышь, клавиатура,
     * колесо). Возвращает false, если канал ещё не открыт.
     */
    fun sendControl(json: String): Boolean = false

    /**
     * Stores the viewer's stream settings and sends them as a `settings`
     * DataChannel message now (if open) and again when the channel/connection
     * becomes ready.
     */
    fun setStreamSettings(json: String) {}
}

/**
 * Заглушка для окружений без WebRTC (оставлена для совместимости и тестов).
 * В приложении по умолчанию используется [WebRtcRemoteConnection].
 */
class NoHostConnection : RemoteConnection {
    override fun connect(computer: Computer) = flow {
        emit(ConnectionState.Connecting)
        delay(1200)
        emit(ConnectionState.Failed("Удалённый рабочий стол недоступен в этой сборке."))
    }
}
