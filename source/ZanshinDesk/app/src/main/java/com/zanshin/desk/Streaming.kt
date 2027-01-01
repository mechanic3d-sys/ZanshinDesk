package com.zanshin.desk

import java.util.Locale
import kotlin.math.roundToInt
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.put

/**
 * Чистые (без Android/WebRTC) модели и помощники сигнального протокола
 * трансляции экрана. Вынесены отдельно, чтобы покрываться JVM-тестами
 * без загрузки нативной библиотеки WebRTC.
 */

data class IceServerConfig(
    val urls: List<String>,
    val username: String? = null,
    val credential: String? = null
)

data class IceCandidatePayload(
    val candidate: String,
    val sdpMid: String? = null,
    val sdpMLineIndex: Int? = null
)

sealed interface SignalMessage {
    data class SessionCreated(
        val sessionId: String,
        val iceServers: List<IceServerConfig>
    ) : SignalMessage

    data class Answer(val sdp: String) : SignalMessage

    data class Ice(val candidate: IceCandidatePayload) : SignalMessage

    data class StreamState(
        val state: String,
        val width: Int? = null,
        val height: Int? = null,
        val fps: Int? = null,
        val encoder: String? = null,
        val hardware: Boolean? = null,
        val bitrateKbps: Int? = null,
        val message: String? = null
    ) : SignalMessage

    /** Periodic Host capture/encode metrics (does not change stream state). */
    data class StreamStats(
        val hostMetrics: JsonObject? = null,
        val captureFps: Float? = null,
        val encodeFps: Float? = null,
        val bitrateKbps: Int? = null,
        val dropped: Long? = null
    ) : SignalMessage

    data class Error(val code: String, val message: String? = null) : SignalMessage

    data class PeerLeft(val reason: String? = null) : SignalMessage

    data class Unknown(val type: String? = null) : SignalMessage
}

private val SignalingJson = Json { ignoreUnknownKeys = true }

private fun JsonObject.string(key: String): String? =
    (this[key] as? JsonPrimitive)?.contentOrNull

private fun JsonObject.int(key: String): Int? =
    string(key)?.toIntOrNull()

private fun JsonObject.bool(key: String): Boolean? =
    (this[key] as? JsonPrimitive)?.booleanOrNull

private fun JsonObject.float(key: String): Float? =
    string(key)?.toFloatOrNull()?.takeIf { it.isFinite() }

private fun JsonObject.long(key: String): Long? =
    string(key)?.toLongOrNull()

/** Разбирает входящее сообщение сигнального WebSocket (от backend или Host). */
fun parseSignalMessage(raw: String): SignalMessage? {
    val obj = runCatching { SignalingJson.parseToJsonElement(raw) as? JsonObject }.getOrNull()
        ?: return null
    return when (val type = obj.string("type")) {
        "session_created" -> SignalMessage.SessionCreated(
            sessionId = obj.string("sessionId").orEmpty(),
            iceServers = parseIceServers(obj["iceServers"])
        )
        "answer" -> obj.string("sdp")?.let { SignalMessage.Answer(it) }
            ?: SignalMessage.Unknown(type)
        "ice" -> parseIceCandidatePayload(obj["candidate"])?.let { SignalMessage.Ice(it) }
            ?: SignalMessage.Unknown(type)
        "stream_state" -> {
            val state = obj.string("state")
            if (state == null) {
                SignalMessage.Unknown(type)
            } else {
                SignalMessage.StreamState(
                    state = state,
                    width = obj.int("width"),
                    height = obj.int("height"),
                    fps = obj.int("fps"),
                    encoder = obj.string("encoder"),
                    hardware = obj.bool("hardware"),
                    bitrateKbps = obj.int("bitrate_kbps"),
                    message = obj.string("message")
                )
            }
        }
        "stream_stats" -> SignalMessage.StreamStats(
            hostMetrics = obj["metrics"] as? JsonObject,
            captureFps = obj.float("capture_fps"),
            encodeFps = obj.float("encode_fps"),
            bitrateKbps = obj.int("bitrate_kbps"),
            dropped = obj.long("dropped")
        )
        "error" -> SignalMessage.Error(
            code = obj.string("code").orEmpty(),
            message = obj.string("message")
        )
        "peer_left" -> SignalMessage.PeerLeft(obj.string("reason"))
        else -> SignalMessage.Unknown(type)
    }
}

/** Поддерживает и `urls: ["stun:..."]`, и одиночный `urls: "stun:..."`. */
fun parseIceServers(element: JsonElement?): List<IceServerConfig> {
    val array = element as? JsonArray ?: return emptyList()
    return array.mapNotNull { item ->
        val obj = item as? JsonObject ?: return@mapNotNull null
        val urls = when (val raw = obj["urls"] ?: obj["url"]) {
            is JsonArray -> raw.mapNotNull { entry ->
                (entry as? JsonPrimitive)?.contentOrNull?.takeIf { it.isNotBlank() }
            }
            is JsonPrimitive -> listOfNotNull(raw.contentOrNull?.takeIf { it.isNotBlank() })
            else -> emptyList()
        }
        if (urls.isEmpty()) return@mapNotNull null
        IceServerConfig(
            urls = urls,
            username = obj.string("username")?.takeIf { it.isNotEmpty() },
            credential = obj.string("credential")?.takeIf { it.isNotEmpty() }
        )
    }
}

private fun parseIceCandidatePayload(element: JsonElement?): IceCandidatePayload? {
    val obj = element as? JsonObject ?: return null
    val candidate = obj.string("candidate") ?: return null
    return IceCandidatePayload(
        candidate = candidate,
        sdpMid = obj.string("sdpMid"),
        sdpMLineIndex = obj.int("sdpMLineIndex")
    )
}

/** Исходящий offer для backend: обёртка `{"type":"offer","sdp":...}` без лишних полей. */
fun offerSignal(sdp: String): String = buildJsonObject {
    put("type", "offer")
    put("sdp", sdp)
}.toString()

/** Исходящий trickle ICE; null-поля опускаются, чтобы не слать пустые значения. */
fun iceSignal(candidate: IceCandidatePayload): String = buildJsonObject {
    put("type", "ice")
    put("candidate", buildJsonObject {
        put("candidate", candidate.candidate)
        candidate.sdpMid?.let { put("sdpMid", it) }
        candidate.sdpMLineIndex?.let { put("sdpMLineIndex", it) }
    })
}.toString()

const val FRIENDLY_HOST_OFFLINE = "Компьютер не в сети или не запущен ZanshinDesk Host."
const val FRIENDLY_BUSY = "К этому компьютеру уже подключён другой клиент. Попробуйте позже."
const val FRIENDLY_SESSION_EXPIRED = "Сессия истекла. Войдите в аккаунт снова."
const val FRIENDLY_COMPUTER_NOT_FOUND = "Компьютер не найден или уже удалён."
const val FRIENDLY_GENERIC_CONNECT_ERROR = "Не удалось подключиться к компьютеру. Попробуйте ещё раз."

fun friendlySignalingError(code: String?, message: String? = null): String = when (code) {
    "host_offline", "host_unavailable" -> FRIENDLY_HOST_OFFLINE
    "busy" -> FRIENDLY_BUSY
    "token_expired", "access_token_expired", "unauthorized" -> FRIENDLY_SESSION_EXPIRED
    "device_not_found", "not_found" -> FRIENDLY_COMPUTER_NOT_FOUND
    "payload_too_large" -> "Сигнальное сообщение слишком большое."
    "session_mismatch", "session_not_found" -> "Сессия трансляции больше не активна."
    "unsupported_message", "invalid_message" -> "Некорректное сигнальное сообщение."
    else -> message?.takeIf { it.isNotBlank() } ?: FRIENDLY_GENERIC_CONNECT_ERROR
}

/** Коды закрытия сигнального WebSocket, при которых переподключение бессмысленно. */
const val WS_CLOSE_TOKEN_EXPIRED = 4001
const val WS_CLOSE_SESSION_ENDED = 4002
const val WS_CLOSE_HOST_OFFLINE = 4004
const val WS_CLOSE_BUSY = 4009

const val BASE_RECONNECT_DELAY_MS = 500L
const val MAX_RECONNECT_DELAY_MS = 8_000L

/** Экспоненциальная задержка переподключения: 0.5, 1, 2, 4, 8, 8… секунд. */
fun reconnectDelayMs(attempt: Int): Long {
    val exponent = (attempt - 1).coerceIn(0, 4)
    return minOf(MAX_RECONNECT_DELAY_MS, BASE_RECONNECT_DELAY_MS shl exponent)
}

/** Битрeйт по разнице счётчика байт: байты * 8 / мс = кбит/с. */
fun computeBitrateKbps(
    previousBytes: Long?,
    previousTimeMs: Long?,
    bytes: Long?,
    timeMs: Long
): Int? {
    if (previousBytes == null || previousTimeMs == null || bytes == null) return null
    val deltaBytes = bytes - previousBytes
    val deltaMs = timeMs - previousTimeMs
    if (deltaBytes < 0 || deltaMs <= 0) return null
    return (deltaBytes * 8.0 / deltaMs).roundToInt()
}

data class StreamStats(
    val diagnostics: Map<String, String> = emptyMap(),
    /** Receive FPS (decoded by WebRTC). */
    val fps: Int? = null,
    val bitrateKbps: Int? = null,
    val pingMs: Int? = null,
    val videoWidth: Int? = null,
    val videoHeight: Int? = null,
    val framesDecoded: Long? = null,
    val framesDropped: Long? = null,
    val jitterMs: Int? = null,
    val packetsLost: Long? = null,
    val codec: String? = null,
    val packetLossPercent: Int? = null,
    val captureFps: Int? = null,
    val encodeFps: Int? = null,
    val renderFps: Int? = null
)

/** Counts renderer `onFrame` callbacks over time; safe to call from any thread. */
class RenderFpsTracker {
    private val lock = Any()
    private var windowStartMs: Long? = null
    private var frames = 0

    fun reset() {
        synchronized(lock) {
            windowStartMs = null
            frames = 0
        }
    }

    fun onFrame(nowMs: Long) {
        synchronized(lock) {
            if (windowStartMs == null) windowStartMs = nowMs
            frames++
        }
    }

    /** Returns measured FPS once the current window is at least 500 ms long. */
    fun fps(nowMs: Long): Int? {
        synchronized(lock) {
            val start = windowStartMs ?: return null
            val elapsed = nowMs - start
            if (elapsed < 500L) return null
            val value = (frames * 1000.0 / elapsed).roundToInt()
            frames = 0
            windowStartMs = nowMs
            return value
        }
    }
}

/** Накапливает дельту `bytesReceived` между тиками статистики WebRTC. */
class StreamStatsTracker {
    private var lastBytes: Long? = null
    private var lastTimeMs: Long? = null
    private var lastFramesDecoded: Long? = null
    private var lastFramesTimeMs: Long? = null

    fun reset() {
        lastBytes = null
        lastTimeMs = null
        lastFramesDecoded = null
        lastFramesTimeMs = null
    }

    fun onSample(
        bytesReceived: Long?,
        framesPerSecond: Double?,
        roundTripTimeMs: Double?,
        jitterMs: Double?,
        timeMs: Long,
        frameWidth: Int? = null,
        frameHeight: Int? = null,
        framesDecoded: Long? = null,
        framesDropped: Long? = null,
        packetsLost: Long? = null,
        codec: String? = null,
        packetsReceived: Long? = null
    ): StreamStats {
        val bitrate = computeBitrateKbps(lastBytes, lastTimeMs, bytesReceived, timeMs)
        if (bytesReceived != null) {
            lastBytes = bytesReceived
            lastTimeMs = timeMs
        }
        val reportedFps = framesPerSecond?.takeIf { it.isFinite() && it >= 0.0 }?.roundToInt()
        val derivedFps = if (reportedFps == null && framesDecoded != null &&
            lastFramesDecoded != null && lastFramesTimeMs != null && timeMs > lastFramesTimeMs!!
        ) {
            val deltaFrames = framesDecoded - lastFramesDecoded!!
            val deltaMs = timeMs - lastFramesTimeMs!!
            if (deltaFrames >= 0) (deltaFrames * 1000.0 / deltaMs).roundToInt() else null
        } else {
            null
        }
        if (framesDecoded != null) {
            lastFramesDecoded = framesDecoded
            lastFramesTimeMs = timeMs
        }
        val fps = reportedFps ?: derivedFps
        val ping = roundTripTimeMs
            ?.takeIf { it.isFinite() && it >= 0.0 }
            ?.roundToInt()
        val jitter = jitterMs?.takeIf { it.isFinite() && it >= 0.0 }?.roundToInt()
        val lost = packetsLost?.takeIf { it >= 0 }
        val received = packetsReceived?.takeIf { it >= 0 }
        val lossPercent = if (lost != null && received != null && received + lost > 0) {
            (lost * 100.0 / (received + lost)).roundToInt()
        } else {
            null
        }
        return StreamStats(
            fps = fps,
            bitrateKbps = bitrate,
            pingMs = ping,
            videoWidth = frameWidth?.takeIf { it > 0 },
            videoHeight = frameHeight?.takeIf { it > 0 },
            framesDecoded = framesDecoded?.takeIf { it >= 0 },
            framesDropped = framesDropped?.takeIf { it >= 0 },
            jitterMs = jitter,
            packetsLost = lost,
            codec = codec?.takeIf { it.isNotBlank() },
            packetLossPercent = lossPercent
        )
    }
}

// ---------------------------------------------------------------------------
// Viewer settings (FPS / quality / resolution / bitrate) and player viewport
// ---------------------------------------------------------------------------

enum class StreamQuality(val preferQuality: Boolean, val title: String) {
    Speed(false, "Скорость"),
    Quality(true, "Качество")
}

enum class StreamResolution(val maxWidth: Int, val maxHeight: Int, val title: String) {
    Native(0, 0, "Как на ПК"),
    Hd(1280, 720, "720p"),
    HdPlus(1600, 900, "900p"),
    FullHd(1920, 1080, "1080p"),
    Qhd(2560, 1440, "1440p"),
    Uhd(3840, 2160, "4K"),
    Custom(0, 0, "Своё")
}

enum class DisplayMode(val title: String) {
    Fit("Fit"),
    Fill("Fill"),
    Stretch("Stretch")
}

enum class ScreenOrientation(val title: String) {
    /** Landscape while connected, normal orientation after disconnect. */
    Auto("Авто"),
    Portrait("Портрет"),
    Landscape("Ландшафт")
}

enum class TouchMode(val title: String) {
    Direct("Касание"),
    Cursor("Курсор")
}

data class StreamSettings(
    /** 0 = Auto (Host resolves to 60 FPS), otherwise target FPS. */
    val fps: Int = 60,
    val quality: StreamQuality = StreamQuality.Speed,
    val resolution: StreamResolution = StreamResolution.Native,
    val customWidth: Int = 1920,
    val customHeight: Int = 1080,
    val autoBitrate: Boolean = true,
    val manualBitrateMbps: Int = 8
) {
    fun normalized(): StreamSettings = copy(
        fps = if (fps == 0) 0 else fps.coerceIn(15, 120),
        customWidth = (customWidth.coerceIn(160, 7680) and 1.inv()),
        customHeight = (customHeight.coerceIn(160, 4320) and 1.inv()),
        manualBitrateMbps = manualBitrateMbps.coerceIn(1, 50)
    )
}

data class ViewerSettings(
    val stream: StreamSettings = StreamSettings(),
    val orientation: ScreenOrientation = ScreenOrientation.Auto,
    val touchMode: TouchMode = TouchMode.Cursor,
    val displayMode: DisplayMode = DisplayMode.Fit,
    val fullscreen: Boolean = true,
    val statsVisible: Boolean = false
) {
    fun normalized(): ViewerSettings = copy(stream = stream.normalized())
}

/**
 * DataChannel `settings` message understood by Host 0.8.1+.
 * `bitrate_kbps = 0` means automatic/adaptive bitrate; max_width/height = 0
 * means native desktop resolution. Host clamps and echoes real values via
 * `stream_state`.
 */
fun streamSettingsJson(settings: StreamSettings): String {
    val normalized = settings.normalized()
    val custom = normalized.resolution == StreamResolution.Custom
    val maxWidth = if (custom) normalized.customWidth else normalized.resolution.maxWidth
    val maxHeight = if (custom) normalized.customHeight else normalized.resolution.maxHeight
    return buildJsonObject {
        put("type", "settings")
        put("fps", normalized.fps)
        put("bitrate_kbps", if (normalized.autoBitrate) 0 else normalized.manualBitrateMbps * 1000)
        put("max_width", maxWidth)
        put("max_height", maxHeight)
        put("prefer_quality", normalized.quality.preferQuality)
    }.toString()
}

/** Viewport transform of the video inside the available view, in view pixels. */
data class ViewportTransform(
    val scale: Float = 1f,
    val offsetX: Float = 0f,
    val offsetY: Float = 0f
) {
    val isZoomed: Boolean get() = scale > 1.02f
}

/**
 * Base rectangle occupied by the video inside the view before user zoom/pan.
 * Fit keeps the whole desktop with black bars, Fill covers the view (cropped),
 * Stretch maps the whole video onto the view (non-uniform scaling).
 */
fun displayContentRect(
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    displayMode: DisplayMode
): FitRect {
    if (viewWidth <= 0f || viewHeight <= 0f) return FitRect(0f, 0f, 0f, 0f)
    val fit = aspectFitRect(viewWidth, viewHeight, videoWidth, videoHeight)
    if (displayMode == DisplayMode.Stretch) {
        return FitRect(0f, 0f, viewWidth, viewHeight)
    }
    if (displayMode == DisplayMode.Fit || fit.width <= 0f || fit.height <= 0f) return fit
    if (videoWidth == null || videoHeight == null || videoWidth <= 0 || videoHeight <= 0) {
        return FitRect(0f, 0f, viewWidth, viewHeight)
    }
    val cover = maxOf(viewWidth / fit.width, viewHeight / fit.height)
    val width = fit.width * cover
    val height = fit.height * cover
    return FitRect((viewWidth - width) / 2f, (viewHeight - height) / 2f, width, height)
}

/**
 * Rect in view pixels where the video is actually laid out after the display
 * mode and viewport zoom/pan. The SurfaceView must be sized/positioned to this
 * rect; scaling a full-screen SurfaceView only rescales its already-cropped
 * EGL surface and cannot restore Fit letterboxing.
 */
fun displayViewportRect(
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    viewport: ViewportTransform,
    displayMode: DisplayMode = DisplayMode.Fit
): FitRect {
    if (viewWidth <= 0f || viewHeight <= 0f) return FitRect(0f, 0f, 0f, 0f)
    val content = displayContentRect(viewWidth, viewHeight, videoWidth, videoHeight, displayMode)
    if (content.width <= 0f || content.height <= 0f) return FitRect(0f, 0f, 0f, 0f)
    val scale = viewport.scale.coerceIn(1f, 3f)
    val width = content.width * scale
    val height = content.height * scale
    val centerX = viewWidth / 2f + viewport.offsetX
    val centerY = viewHeight / 2f + viewport.offsetY
    return FitRect(centerX - width / 2f, centerY - height / 2f, width, height)
}

/**
 * Extra scale applied to the FIT-rendered SurfaceView to obtain Fill/Stretch.
 * Kept for geometry tests; the renderer itself now sizes the SurfaceView to
 * [displayViewportRect].
 */
fun displayBaseScale(
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    displayMode: DisplayMode
): ViewPoint {
    if (viewWidth <= 0f || viewHeight <= 0f) return ViewPoint(1f, 1f)
    val fit = aspectFitRect(viewWidth, viewHeight, videoWidth, videoHeight)
    val content = displayContentRect(viewWidth, viewHeight, videoWidth, videoHeight, displayMode)
    if (fit.width <= 0f || fit.height <= 0f || content.width <= 0f || content.height <= 0f) {
        return ViewPoint(1f, 1f)
    }
    return ViewPoint(content.width / fit.width, content.height / fit.height)
}

fun clampViewport(
    viewport: ViewportTransform,
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    displayMode: DisplayMode = DisplayMode.Fit
): ViewportTransform {
    val scale = viewport.scale.coerceIn(1f, 3f)
    val rect = displayContentRect(viewWidth, viewHeight, videoWidth, videoHeight, displayMode)
    if (rect.width <= 0f || rect.height <= 0f) return ViewportTransform(scale, 0f, 0f)
    val maxX = ((rect.width * scale - viewWidth) / 2f).coerceAtLeast(0f)
    val maxY = ((rect.height * scale - viewHeight) / 2f).coerceAtLeast(0f)
    return ViewportTransform(
        scale = scale,
        offsetX = viewport.offsetX.coerceIn(-maxX, maxX),
        offsetY = viewport.offsetY.coerceIn(-maxY, maxY)
    )
}

/** Axes along which the content overflows the view and can be panned. */
data class PanAxes(val x: Boolean, val y: Boolean)

fun viewportPanAxes(
    viewport: ViewportTransform,
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    displayMode: DisplayMode = DisplayMode.Fit
): PanAxes {
    if (viewWidth <= 0f || viewHeight <= 0f) return PanAxes(false, false)
    val rect = displayContentRect(viewWidth, viewHeight, videoWidth, videoHeight, displayMode)
    if (rect.width <= 0f || rect.height <= 0f) return PanAxes(false, false)
    val scale = viewport.scale.coerceIn(1f, 3f)
    return PanAxes(
        x = rect.width * scale - viewWidth > 1f,
        y = rect.height * scale - viewHeight > 1f
    )
}

/** Zooms around a focal point in view coordinates, keeping it under the fingers. */
fun zoomViewport(
    viewport: ViewportTransform,
    factor: Float,
    focusX: Float,
    focusY: Float,
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    displayMode: DisplayMode = DisplayMode.Fit
): ViewportTransform {
    if (!factor.isFinite() || factor <= 0f) return viewport
    val newScale = (viewport.scale * factor).coerceIn(1f, 3f)
    val ratio = newScale / viewport.scale.coerceAtLeast(0.001f)
    val cx = viewWidth / 2f
    val cy = viewHeight / 2f
    val newOffsetX = (focusX - cx) - (focusX - cx - viewport.offsetX) * ratio
    val newOffsetY = (focusY - cy) - (focusY - cy - viewport.offsetY) * ratio
    return clampViewport(
        ViewportTransform(newScale, newOffsetX, newOffsetY),
        viewWidth, viewHeight, videoWidth, videoHeight, displayMode
    )
}

fun panViewport(
    viewport: ViewportTransform,
    dx: Float,
    dy: Float,
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    displayMode: DisplayMode = DisplayMode.Fit
): ViewportTransform {
    return clampViewport(
        viewport.copy(offsetX = viewport.offsetX + dx, offsetY = viewport.offsetY + dy),
        viewWidth, viewHeight, videoWidth, videoHeight, displayMode
    )
}

/** Maps a touch in view coordinates to 0..1 desktop coordinates through the viewport. */
fun mapTouchToNormalizedWithViewport(
    touchX: Float,
    touchY: Float,
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    viewport: ViewportTransform,
    displayMode: DisplayMode = DisplayMode.Fit
): NormalizedPoint? {
    if (viewWidth <= 0f || viewHeight <= 0f) return null
    val rect = displayContentRect(viewWidth, viewHeight, videoWidth, videoHeight, displayMode)
    if (rect.width <= 0f || rect.height <= 0f) return null
    val scale = viewport.scale.coerceIn(1f, 3f)
    val renderedWidth = rect.width * scale
    val renderedHeight = rect.height * scale
    val nx = (touchX - viewWidth / 2f - viewport.offsetX) / renderedWidth + 0.5f
    val ny = (touchY - viewHeight / 2f - viewport.offsetY) / renderedHeight + 0.5f
    if (!nx.isFinite() || !ny.isFinite()) return null
    if (nx < 0f || nx > 1f || ny < 0f || ny > 1f) return null
    return NormalizedPoint(nx.coerceIn(0f, 1f), ny.coerceIn(0f, 1f))
}

fun mapNormalizedToViewWithViewport(
    point: NormalizedPoint,
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    viewport: ViewportTransform,
    displayMode: DisplayMode = DisplayMode.Fit
): ViewPoint? {
    if (viewWidth <= 0f || viewHeight <= 0f) return null
    val rect = displayContentRect(viewWidth, viewHeight, videoWidth, videoHeight, displayMode)
    if (rect.width <= 0f || rect.height <= 0f) return null
    val scale = viewport.scale.coerceIn(1f, 3f)
    val x = (point.x.coerceIn(0f, 1f) - 0.5f) * rect.width * scale +
        viewWidth / 2f + viewport.offsetX
    val y = (point.y.coerceIn(0f, 1f) - 0.5f) * rect.height * scale +
        viewHeight / 2f + viewport.offsetY
    return ViewPoint(x, y)
}

/**
 * Converts a one-finger drag in view pixels into normalized desktop motion for
 * relative Cursor mode, accounting for display mode, zoom and pan.
 */
fun cursorDeltaToNormalized(
    dx: Float,
    dy: Float,
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?,
    viewport: ViewportTransform,
    displayMode: DisplayMode = DisplayMode.Fit
): NormalizedPoint? {
    if (viewWidth <= 0f || viewHeight <= 0f) return null
    val rect = displayContentRect(viewWidth, viewHeight, videoWidth, videoHeight, displayMode)
    if (rect.width <= 0f || rect.height <= 0f) return null
    val scale = viewport.scale.coerceIn(1f, 3f)
    if (!dx.isFinite() || !dy.isFinite()) return null
    return NormalizedPoint(dx / (rect.width * scale), dy / (rect.height * scale))
}

// ---------------------------------------------------------------------------
// Удалённое управление: нормализация координат, letterbox и JSON-команды
// ---------------------------------------------------------------------------

data class NormalizedPoint(val x: Float, val y: Float)

data class ViewPoint(val x: Float, val y: Float)

data class FitRect(val left: Float, val top: Float, val width: Float, val height: Float)

/**
 * Прямоугольник, который занимает видео при масштабировании «вписать»
 * (RendererCommon.ScalingType.SCALE_ASPECT_FIT) внутри View. Пока реальный
 * размер кадра неизвестен (статистика ещё не пришла), видео считается
 * растянутым на весь View — тогда координаты просто нормируются по View.
 */
fun aspectFitRect(viewWidth: Float, viewHeight: Float, videoWidth: Int?, videoHeight: Int?): FitRect {
    if (viewWidth <= 0f || viewHeight <= 0f) return FitRect(0f, 0f, 0f, 0f)
    if (videoWidth == null || videoHeight == null || videoWidth <= 0 || videoHeight <= 0) {
        return FitRect(0f, 0f, viewWidth, viewHeight)
    }
    val contentAspect = videoWidth.toFloat() / videoHeight.toFloat()
    val viewAspect = viewWidth / viewHeight
    return if (viewAspect > contentAspect) {
        val width = viewHeight * contentAspect
        FitRect((viewWidth - width) / 2f, 0f, width, viewHeight)
    } else {
        val height = viewWidth / contentAspect
        FitRect(0f, (viewHeight - height) / 2f, viewWidth, height)
    }
}

/**
 * Касание внутри View → нормализованные координаты кадра (0..1).
 * Возвращает null для полей letterbox и вырожденного View, чтобы случайное
 * касание чёрной полосы не превращалось в клик по краю рабочего стола.
 */
fun mapTouchToNormalized(
    touchX: Float,
    touchY: Float,
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?
): NormalizedPoint? {
    if (viewWidth <= 0f || viewHeight <= 0f) return null
    val rect = aspectFitRect(viewWidth, viewHeight, videoWidth, videoHeight)
    if (rect.width <= 0f || rect.height <= 0f) return null
    val nx = (touchX - rect.left) / rect.width
    val ny = (touchY - rect.top) / rect.height
    if (!nx.isFinite() || !ny.isFinite()) return null
    if (nx < 0f || nx > 1f || ny < 0f || ny > 1f) return null
    return NormalizedPoint(nx.coerceIn(0f, 1f), ny.coerceIn(0f, 1f))
}

/** Обратное преобразование для отрисовки локального курсора поверх видео. */
fun mapNormalizedToView(
    point: NormalizedPoint,
    viewWidth: Float,
    viewHeight: Float,
    videoWidth: Int?,
    videoHeight: Int?
): ViewPoint? {
    if (viewWidth <= 0f || viewHeight <= 0f) return null
    val rect = aspectFitRect(viewWidth, viewHeight, videoWidth, videoHeight)
    if (rect.width <= 0f || rect.height <= 0f) return null
    val x = point.x.coerceIn(0f, 1f)
    val y = point.y.coerceIn(0f, 1f)
    return ViewPoint(rect.left + x * rect.width, rect.top + y * rect.height)
}

/** Округляет нормализованную координату до 4 знаков (точность ~0.2 px на 1920). */
fun normalizedCoordinate(value: Float): Double {
    val clamped = if (value.isFinite()) value.coerceIn(0f, 1f) else 0f
    return (clamped * 10000f).roundToInt() / 10000.0
}

/** Округляет нормализованную дельту курсора до 4 знаков; ограничение защищает от рывков. */
fun normalizedDelta(value: Float): Double {
    if (!value.isFinite()) return 0.0
    return (value.coerceIn(-8f, 8f) * 10000f).roundToInt() / 10000.0
}

/** `{"type":"mouse_move_relative","dx":...,"dy":...}` — дельта в долях экрана. */
fun controlMouseMoveBy(dx: Float, dy: Float): String = buildJsonObject {
    put("type", "mouse_move_relative")
    put("dx", normalizedDelta(dx))
    put("dy", normalizedDelta(dy))
}.toString()

/** `{"type":"mouse_move","x":...,"y":...}` */
fun controlMouseMove(x: Float, y: Float): String = buildJsonObject {
    put("type", "mouse_move")
    put("x", normalizedCoordinate(x))
    put("y", normalizedCoordinate(y))
}.toString()

/**
 * `{"type":"mouse_button","button":"left|right|middle","action":"down|up|tap","x"?:...,"y"?:...}`
 * Координаты необязательны: для `down`/`up` они обычно не нужны, для `tap`
 * передаются, чтобы клик попал в точку касания.
 */
fun controlMouseButton(
    button: String,
    action: String,
    x: Float? = null,
    y: Float? = null
): String = buildJsonObject {
    put("type", "mouse_button")
    put("button", button)
    put("action", action)
    if (x != null && y != null) {
        put("x", normalizedCoordinate(x))
        put("y", normalizedCoordinate(y))
    }
}.toString()

/** `{"type":"mouse_wheel","delta":notches}` — положительное значение прокручивает вверх. */
fun controlMouseWheel(delta: Float): String = buildJsonObject {
    put("type", "mouse_wheel")
    put("delta", ((delta.coerceIn(-60f, 60f) * 100f).roundToInt() / 100.0))
}.toString()

/** `{"type":"key","vk":<Windows virtual-key>,"action":"down|up|tap"}`. */
fun controlKey(vk: Int, action: String = "tap"): String = buildJsonObject {
    put("type", "key")
    put("vk", vk)
    put("action", action)
}.toString()

/** `{"type":"text","text":"..."}` — Unicode-ввод без привязки к раскладке. */
fun controlText(text: String): String = buildJsonObject {
    put("type", "text")
    put("text", text)
}.toString()

// Windows virtual-key codes, используемые экранной клавиатурой.
const val VK_BACK = 8
const val VK_TAB = 9
const val VK_RETURN = 13
const val VK_SHIFT = 16
const val VK_CONTROL = 17
const val VK_ESCAPE = 27
const val VK_LEFT = 37
const val VK_UP = 38
const val VK_RIGHT = 39
const val VK_DOWN = 40
const val VK_DELETE = 46

/** Ограничение длины одного текстового сообщения (как на Host). */
const val MAX_CONTROL_TEXT_UNITS = 512

/**
 * Разбивает ввод текстового поля на команды Host: новые символы — через
 * `text` (Unicode, работает для любой раскладки), удаление — через Backspace,
 * перевод строки — через VK_RETURN (чтобы Enter сработал как клавиша, а не
 * как символ в поле). Возвращает список JSON-команд в порядке применения.
 */
fun textInputCommands(previous: String, next: String): List<String> {
    if (previous == next) return emptyList()
    var common = 0
    val maxCommon = minOf(previous.length, next.length)
    while (common < maxCommon && previous[common] == next[common]) common++
    val removed = previous.length - common
    val inserted = next.substring(common)
    val commands = ArrayList<String>()
    repeat(removed) { commands.add(controlKey(VK_BACK)) }
    if (inserted.isNotEmpty()) {
        val segments = inserted.split('\n')
        segments.forEachIndexed { index, segment ->
            if (index > 0) commands.add(controlKey(VK_RETURN))
            if (segment.isNotEmpty()) {
                var text = segment
                // Суррогатные пары не разрываем при обрезке.
                if (text.length > MAX_CONTROL_TEXT_UNITS) {
                    var end = MAX_CONTROL_TEXT_UNITS
                    if (end > 0 && Character.isHighSurrogate(text[end - 1])) end -= 1
                    text = text.substring(0, end)
                }
                commands.add(controlText(text))
            }
        }
    }
    return commands
}

/** Накопление жеста прокрутки двумя пальцами в целые «щелчки» колеса. */
class WheelAccumulator(private val stepPx: Float) {
    private var accumulated = 0f

    fun reset() {
        accumulated = 0f
    }

    /** Возвращает целое число щелчков (положительное — вверх) и уменьшает остаток. */
    fun add(deltaY: Float): Int {
        if (!deltaY.isFinite() || stepPx <= 0f) return 0
        // Палец вниз (deltaY > 0) — содержимое вниз — колесо вверх (delta > 0).
        accumulated += deltaY
        val notches = (accumulated / stepPx).toInt()
        accumulated -= notches * stepPx
        return notches
    }
}

fun formatBitrate(kbps: Int): String = if (kbps >= 1000) {
    String.format(Locale.US, "%.1f Мбит/с", kbps / 1000.0)
} else {
    "$kbps Кбит/с"
}

/** «60 FPS · 4.2 Мбит/с · 24 мс»; отсутствующие метрики опускаются. */
fun formatStreamStats(stats: StreamStats): String? {
    val parts = buildList {
        stats.fps?.let { add("$it FPS") }
        stats.bitrateKbps?.let { add(formatBitrate(it)) }
        stats.pingMs?.let { add("$it мс") }
    }
    return parts.takeIf { it.isNotEmpty() }?.joinToString(" · ")
}
