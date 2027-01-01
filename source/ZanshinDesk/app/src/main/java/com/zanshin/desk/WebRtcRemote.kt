package com.zanshin.desk

import android.content.Context
import android.os.SystemClock
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.roundToInt
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.ProducerScope
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.webrtc.DataChannel
import org.webrtc.DefaultVideoDecoderFactory
import org.webrtc.DefaultVideoEncoderFactory
import org.webrtc.EglBase
import org.webrtc.IceCandidate
import org.webrtc.MediaConstraints
import org.webrtc.MediaStream
import org.webrtc.MediaStreamTrack
import org.webrtc.PeerConnection
import org.webrtc.PeerConnectionFactory
import org.webrtc.RTCStatsReport
import org.webrtc.RtpReceiver
import org.webrtc.RtpTransceiver
import org.webrtc.SdpObserver
import org.webrtc.SessionDescription
import org.webrtc.VideoSink
import org.webrtc.VideoTrack

/**
 * Общий на всё приложение WebRTC-движок: PeerConnectionFactory и EglBase
 * создаются один раз (нативное ядро WebRTC не любит повторную инициализацию).
 * EglBase разделяется между фабрикой и SurfaceViewRenderer'ами через
 * eglBaseContext; рендерер создаёт собственный EglBase поверх общего контекста
 * и освобождает только его в release(), поэтому общий EglBase не освобождается.
 */
internal object WebRtcEngine {
    private val lock = Any()

    @Volatile
    private var eglBase: EglBase? = null

    @Volatile
    private var factory: PeerConnectionFactory? = null

    fun ensureInitialized(context: Context) {
        if (factory != null) return
        synchronized(lock) {
            if (factory != null) return
            val appContext = context.applicationContext
            PeerConnectionFactory.initialize(
                PeerConnectionFactory.InitializationOptions.builder(appContext)
                    .setEnableInternalTracer(false)
                    .createInitializationOptions()
            )
            val egl = EglBase.create()
            eglBase = egl
            factory = PeerConnectionFactory.builder()
                .setVideoEncoderFactory(
                    DefaultVideoEncoderFactory(egl.eglBaseContext, true, true)
                )
                .setVideoDecoderFactory(DefaultVideoDecoderFactory(egl.eglBaseContext))
                .createPeerConnectionFactory()
        }
    }

    fun factory(context: Context): PeerConnectionFactory {
        ensureInitialized(context)
        return factory!!
    }

    fun eglContext(context: Context): EglBase.Context {
        ensureInitialized(context)
        return eglBase!!.eglBaseContext
    }
}

/**
 * Реальное подключение к Windows Host: сигнальный WebSocket к backend
 * (`/api/v1/computers/{id}/stream/ws`), PeerConnection в режиме recvonly,
 * аппаратное декодирование H.264/VP8 через MediaCodec, приём видео в
 * SurfaceViewRenderer и автоматическое переподключение с backoff.
 */
class WebRtcRemoteConnection(
    context: Context,
    private val transport: HttpTransport,
    private val auth: AuthRepository,
    private val onControlChannelState: (Boolean) -> Unit = {}
) : RemoteConnection {
    private val appContext = context.applicationContext

    private val rendererLock = Any()
    private val renderers = LinkedHashSet<VideoSink>()
    private var activeTrack: VideoTrack? = null

    private val channelLock = Any()
    private var motion: DataChannel? = null
    private var inputEpoch = 0L
    private var inputSeq = 0L
    private var travelX = 0.0
    private var travelY = 0.0
    @Volatile private var motionSupported = false

    @Volatile
    private var controlChannel: DataChannel? = null

    /** Viewer stream settings JSON, re-sent on every new channel/connection. */
    @Volatile
    private var streamSettingsJson: String? = null

    // --- видеовыход для UI (SurfaceViewRenderer) ---

    override fun attachRenderer(renderer: VideoSink) {
        synchronized(rendererLock) {
            renderers.add(renderer)
            activeTrack?.let { track -> runCatching { track.addSink(renderer) } }
        }
    }

    override fun detachRenderer(renderer: VideoSink) {
        synchronized(rendererLock) {
            renderers.remove(renderer)
            activeTrack?.let { track -> runCatching { track.removeSink(renderer) } }
        }
    }

    private fun setActiveTrack(track: VideoTrack?) {
        synchronized(rendererLock) {
            val previous = activeTrack
            if (previous === track) return
            if (previous != null) {
                renderers.forEach { sink -> runCatching { previous.removeSink(sink) } }
            }
            activeTrack = track
            if (track != null) {
                runCatching { track.setEnabled(true) }
                renderers.forEach { sink -> runCatching { track.addSink(sink) } }
            }
        }
    }

    // --- хук управления для Stage 2 ---

    override fun setStreamSettings(json: String) {
        streamSettingsJson = json
        sendStreamSettings()
    }

    private fun sendStreamSettings() {
        val json = streamSettingsJson ?: return
        sendControl(json)
    }

    override fun sendControl(json: String): Boolean {
        val channel = controlChannel ?: return false
        return synchronized(channelLock) {
            if (controlChannel !== channel || channel.state() != DataChannel.State.OPEN) {
                return@synchronized false
            }
            runCatching {
                fun transmit(target: DataChannel, payload: String) = target.send(
                    DataChannel.Buffer(ByteBuffer.wrap(payload.toByteArray(Charsets.UTF_8)), false)
                )
                if (!motionSupported) return@runCatching transmit(channel, json)
                val obj = org.json.JSONObject(json)
                val type = obj.optString("type")
                val moving = type == "mouse_move_relative"
                val barrier = type == "mouse_button" || type == "mouse_move"
                if (!moving && !barrier) return@runCatching transmit(channel, json)
                if (moving) {
                    travelX += obj.getDouble("dx")
                    travelY += obj.getDouble("dy")
                }
                val nextEpoch = if (barrier) inputEpoch + 1 else inputEpoch
                val payload = obj.put("seq", ++inputSeq).put("epoch", nextEpoch)
                    .put("travelX", travelX).put("travelY", travelY).toString()
                val fast = motion
                if (moving && fast != null && fast.state() == DataChannel.State.OPEN &&
                    transmit(fast, payload)) return@runCatching true
                val sent = transmit(channel, payload)
                if (sent) inputEpoch = nextEpoch
                sent
            }.getOrDefault(false)
        }
    }

    // --- жизненный цикл подключения ---

    override fun connect(computer: Computer): Flow<ConnectionState> = channelFlow {
        val worker = launch(Dispatchers.IO) { runConnectionLoop(computer) }
        try {
            worker.join()
        } finally {
            withContext(NonCancellable) {
                worker.cancelAndJoin()
                setActiveTrack(null)
            }
        }
    }

    private suspend fun ProducerScope<ConnectionState>.runConnectionLoop(computer: Computer) {
        WebRtcEngine.ensureInitialized(appContext)
        var attempt = 0
        var lastReason: String? = null
        var consecutiveRejects = 0
        var pendingToken: String? = null

        send(ConnectionState.Connecting)
        while (currentCoroutineContext().isActive) {
            val token: String? = pendingToken ?: try {
                auth.accessToken()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                lastReason = friendlyNetworkMessage(e)
                attempt += 1
                send(ConnectionState.Reconnecting(attempt, lastReason))
                delay(reconnectDelayMs(attempt))
                continue
            }
            pendingToken = null
            if (token == null) {
                send(ConnectionState.Failed(FRIENDLY_SESSION_EXPIRED))
                return
            }

            val outcome = runAttempt(computer.id, token) { state -> trySend(state) }
            when (outcome) {
                is AttemptOutcome.Terminal -> {
                    send(ConnectionState.Failed(outcome.reason))
                    return
                }

                is AttemptOutcome.TokenRejected -> {
                    if (outcome.stable) {
                        attempt = 0
                        consecutiveRejects = 0
                    }
                    consecutiveRejects += 1
                    if (consecutiveRejects > MAX_TOKEN_REFRESH_ATTEMPTS) {
                        send(ConnectionState.Failed(FRIENDLY_SESSION_EXPIRED))
                        return
                    }
                    val refreshed = try {
                        auth.refreshAfterRejection(token)
                    } catch (e: CancellationException) {
                        throw e
                    } catch (e: Exception) {
                        lastReason = friendlyNetworkMessage(e)
                        attempt += 1
                        send(ConnectionState.Reconnecting(attempt, lastReason))
                        delay(reconnectDelayMs(attempt))
                        continue
                    }
                    if (refreshed == null || refreshed == token) {
                        send(ConnectionState.Failed(FRIENDLY_SESSION_EXPIRED))
                        return
                    }
                    pendingToken = refreshed
                    if (outcome.stable || attempt > 0) {
                        send(ConnectionState.Reconnecting(maxOf(attempt, 1), "Обновляем сессию…"))
                    }
                }

                is AttemptOutcome.Transient -> {
                    if (outcome.stable) {
                        attempt = 0
                        consecutiveRejects = 0
                    }
                    if (!outcome.reason.isNullOrBlank()) lastReason = outcome.reason
                    attempt += 1
                    send(ConnectionState.Reconnecting(attempt, lastReason))
                    delay(reconnectDelayMs(attempt))
                }
            }
        }
    }

    private suspend fun runAttempt(
        computerId: String,
        token: String,
        onState: (ConnectionState) -> Unit
    ): AttemptOutcome = coroutineScope {
        val events = Channel<AttemptEvent>(Channel.UNLIMITED)
        val socketRef = AtomicReference<WebSocket?>(null)
        val peerRef = AtomicReference<PeerConnection?>(null)
        val finished = AtomicBoolean(false)
        val offerLock = Any()
        var offerSent = false
        val pendingCandidates = mutableListOf<IceCandidatePayload>()
        var sessionCreated = false
        var reachedConnected = false
        var dataChannel: DataChannel? = null
        var motionChannel: DataChannel? = null
        var ticker: Job? = null
        var disconnectJob: Job? = null
        var pausedByHost = false
        var latestStats = StreamStats()
        var targetFps: Int? = null
        var targetBitrateKbps: Int? = null
        var encoderName: String? = null
        var encoderHardware: Boolean? = null
        var hostCaptureFps: Int? = null
        var hostEncodeFps: Int? = null
        var remoteDescriptionSet = false
        val remoteCandidateLock = Any()
        val pendingRemoteCandidates = mutableListOf<IceCandidatePayload>()
        val statsTracker = StreamStatsTracker()
        var previous: RawStatsSample? = null
        var hostMetrics = emptyMap<String,String>()

        fun emitState(state: ConnectionState) {
            if (!finished.get()) onState(state)
        }

        fun emitConnected() {
            emitState(
                ConnectionState.Connected(
                    pingMs = latestStats.pingMs,
                    fps = latestStats.fps,
                    bitrateKbps = latestStats.bitrateKbps,
                    videoWidth = latestStats.videoWidth,
                    videoHeight = latestStats.videoHeight,
                    paused = pausedByHost,
                    framesDecoded = latestStats.framesDecoded,
                    framesDropped = latestStats.framesDropped,
                    jitterMs = latestStats.jitterMs,
                    packetsLost = latestStats.packetsLost,
                    packetLossPercent = latestStats.packetLossPercent,
                    codec = latestStats.codec,
                    targetFps = targetFps,
                    targetBitrateKbps = targetBitrateKbps,
                    encoder = encoderName,
                    hardware = encoderHardware,
                    captureFps = hostCaptureFps,
                    encodeFps = hostEncodeFps,
                    diagnostics = hostMetrics + latestStats.diagnostics
                )
            )
        }

        fun applyStreamDetails(message: SignalMessage.StreamState) {
            message.fps?.let { targetFps = it }
            message.bitrateKbps?.let { targetBitrateKbps = it }
            message.encoder?.takeIf { it.isNotBlank() }?.let { encoderName = it }
            message.hardware?.let { encoderHardware = it }
        }

        fun addRemoteCandidate(pc: PeerConnection, candidate: IceCandidatePayload) {
            if (candidate.candidate.isBlank()) return
            runCatching {
                pc.addIceCandidate(
                    IceCandidate(
                        candidate.sdpMid ?: "0",
                        candidate.sdpMLineIndex ?: 0,
                        candidate.candidate
                    )
                )
            }
        }

        fun transient(reason: String?): AttemptOutcome =
            AttemptOutcome.Transient(
                reason = reason,
                sessionCreated = sessionCreated,
                stable = reachedConnected
            )

        val peerObserver = object : PeerConnection.Observer {
            override fun onSignalingChange(newState: PeerConnection.SignalingState) {}

            override fun onIceConnectionChange(newState: PeerConnection.IceConnectionState) {
                if (newState == PeerConnection.IceConnectionState.FAILED) {
                    events.trySend(AttemptEvent.Transient("Не удалось установить соединение с компьютером"))
                }
            }

            override fun onConnectionChange(newState: PeerConnection.PeerConnectionState) {
                events.trySend(AttemptEvent.ConnectionChanged(newState))
            }

            override fun onIceConnectionReceivingChange(receiving: Boolean) {}

            override fun onIceGatheringChange(newState: PeerConnection.IceGatheringState) {}

            override fun onIceCandidate(candidate: IceCandidate) {
                events.trySend(
                    AttemptEvent.LocalCandidate(
                        IceCandidatePayload(
                            candidate = candidate.sdp,
                            sdpMid = candidate.sdpMid,
                            sdpMLineIndex = candidate.sdpMLineIndex
                        )
                    )
                )
            }

            override fun onIceCandidatesRemoved(candidates: Array<IceCandidate>) {}

            override fun onAddStream(stream: MediaStream) {}

            override fun onRemoveStream(stream: MediaStream) {}

            override fun onDataChannel(channel: DataChannel) {
                // Канал управления создаёт Android до offer; входящие данные в Stage 1 игнорируются.
            }

            override fun onRenegotiationNeeded() {}

            override fun onTrack(transceiver: RtpTransceiver) {
                val track = transceiver.receiver?.track()
                if (track is VideoTrack) {
                    events.trySend(AttemptEvent.RemoteVideoTrack(track))
                }
            }
        }

        fun onLocalDescriptionReady(desc: SessionDescription) {
            synchronized(offerLock) {
                offerSent = true
                val socket = socketRef.get() ?: return
                socket.send(offerSignal(desc.description))
                pendingCandidates.forEach { candidate -> socket.send(iceSignal(candidate)) }
                pendingCandidates.clear()
            }
        }

        fun createPeerConnection(configs: List<IceServerConfig>): Boolean {
            val iceServers = configs.map { config ->
                val builder = PeerConnection.IceServer.builder(config.urls)
                config.username?.takeIf { it.isNotEmpty() }?.let { builder.setUsername(it) }
                config.credential?.takeIf { it.isNotEmpty() }?.let { builder.setPassword(it) }
                builder.createIceServer()
            }
            val configuration = PeerConnection.RTCConfiguration(iceServers).apply {
                sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN
                bundlePolicy = PeerConnection.BundlePolicy.MAXBUNDLE
                rtcpMuxPolicy = PeerConnection.RtcpMuxPolicy.REQUIRE
                continualGatheringPolicy = PeerConnection.ContinualGatheringPolicy.GATHER_CONTINUALLY
                enableCpuOveruseDetection = true
            }
            val pc = WebRtcEngine.factory(appContext)
                .createPeerConnection(configuration, peerObserver) ?: return false
            peerRef.set(pc)

            // Надёжный упорядоченный DataChannel `control` должен попасть в offer,
            // чтобы Host мог использовать его для удалённого управления в Stage 2.
            val dc = runCatching {
                val init = DataChannel.Init().apply {
                    ordered = true
                    maxRetransmits = -1
                }
                pc.createDataChannel(CONTROL_CHANNEL_LABEL, init)
            }.getOrNull()
            if (dc != null) {
                dataChannel = dc
                motionChannel = runCatching {
                    pc.createDataChannel("motion", DataChannel.Init().apply {
                        ordered = false
                        maxRetransmits = 0
                    })
                }.getOrNull()
                synchronized(channelLock) {
                    motion = motionChannel
                    motionSupported = false
                    inputEpoch = 0L
                    inputSeq = 0L
                    travelX = 0.0
                    travelY = 0.0
                    controlChannel = dc
                }
                dc.registerObserver(object : DataChannel.Observer {
                    override fun onBufferedAmountChange(previousAmount: Long) {}

                    override fun onStateChange() {
                        val open = runCatching { dc.state() == DataChannel.State.OPEN }.getOrDefault(false)
                        if (open) sendStreamSettings()
                        if (!finished.get()) runCatching { onControlChannelState(open) }
                    }

                    override fun onMessage(buffer: DataChannel.Buffer) {}
                })
                runCatching { onControlChannelState(dc.state() == DataChannel.State.OPEN) }
            }

            val transceiverInit = RtpTransceiver.RtpTransceiverInit(
                RtpTransceiver.RtpTransceiverDirection.RECV_ONLY
            )
            val transceiver = runCatching {
                pc.addTransceiver(MediaStreamTrack.MediaType.MEDIA_TYPE_VIDEO, transceiverInit)
            }.getOrNull()
            if (transceiver == null) {
                events.trySend(AttemptEvent.Transient("Не удалось создать видеоприёмник"))
            } else {
                // Unified Plan: приёмник и его VideoTrack создаются сразу, кадры
                // пойдут в рендерер после установления соединения.
                val receiverTrack = runCatching { transceiver.receiver?.track() }.getOrNull()
                if (receiverTrack is VideoTrack) {
                    events.trySend(AttemptEvent.RemoteVideoTrack(receiverTrack))
                }
            }

            pc.createOffer(object : SdpObserver {
                override fun onCreateSuccess(desc: SessionDescription) {
                    pc.setLocalDescription(object : SdpObserver {
                        override fun onCreateSuccess(description: SessionDescription) {}
                        override fun onSetSuccess() = onLocalDescriptionReady(desc)
                        override fun onCreateFailure(error: String) {
                            events.trySend(
                                AttemptEvent.Transient("Не удалось подготовить предложение соединения")
                            )
                        }

                        override fun onSetFailure(error: String) {
                            events.trySend(
                                AttemptEvent.Transient("Не удалось применить локальное описание соединения")
                            )
                        }
                    }, desc)
                }

                override fun onSetSuccess() {}

                override fun onCreateFailure(error: String) {
                    events.trySend(AttemptEvent.Transient("Не удалось создать предложение соединения"))
                }

                override fun onSetFailure(error: String) {}
            }, MediaConstraints())

            ticker = launch {
                while (isActive) {
                    delay(STATS_POLL_INTERVAL_MS)
                    events.trySend(AttemptEvent.StatsTick)
                }
            }
            return true
        }

        fun handleSignal(text: String): AttemptOutcome? {
            return when (val message = parseSignalMessage(text)) {
                is SignalMessage.SessionCreated -> {
                    if (sessionCreated) return null
                    sessionCreated = true
                    if (!createPeerConnection(message.iceServers)) {
                        return transient("Не удалось создать WebRTC-соединение")
                    }
                    null
                }

                is SignalMessage.Answer -> {
                    val pc = peerRef.get() ?: return null
                    pc.setRemoteDescription(object : SdpObserver {
                        override fun onCreateSuccess(description: SessionDescription) {}

                        override fun onSetSuccess() {
                            // Кандидаты Host могли прийти раньше применения answer —
                            // добавляем их только теперь, когда remote description задан.
                            val queued = synchronized(remoteCandidateLock) {
                                remoteDescriptionSet = true
                                pendingRemoteCandidates.toList().also { pendingRemoteCandidates.clear() }
                            }
                            queued.forEach { addRemoteCandidate(pc, it) }
                        }

                        override fun onCreateFailure(error: String) {}
                        override fun onSetFailure(error: String) {
                            events.trySend(
                                AttemptEvent.Transient("Не удалось согласовать видеопоток с компьютером")
                            )
                        }
                    }, SessionDescription(SessionDescription.Type.ANSWER, message.sdp))
                    null
                }

                is SignalMessage.Ice -> {
                    val payload = message.candidate
                    if (payload.candidate.isBlank()) return null
                    val pc = peerRef.get() ?: return null
                    val addNow = synchronized(remoteCandidateLock) {
                        if (remoteDescriptionSet) {
                            true
                        } else {
                            if (pendingRemoteCandidates.size < 64) pendingRemoteCandidates.add(payload)
                            false
                        }
                    }
                    if (addNow) addRemoteCandidate(pc, payload)
                    null
                }

                is SignalMessage.StreamState -> when (message.state) {
                    "starting" -> {
                        pausedByHost = false
                        applyStreamDetails(message)
                        if (reachedConnected) emitConnected()
                        sendStreamSettings()
                        null
                    }

                    "streaming" -> {
                        pausedByHost = false
                        applyStreamDetails(message)
                        reachedConnected = true
                        emitConnected()
                        // Host is definitely connected now: settings sent when the
                        // DataChannel opened may have raced ahead of peer CONNECTED.
                        sendStreamSettings()
                        null
                    }

                    "paused" -> {
                        pausedByHost = true
                        applyStreamDetails(message)
                        if (reachedConnected) emitConnected()
                        null
                    }

                    "stopped" -> transient(
                        message.message?.takeIf { it.isNotBlank() }
                            ?: "Трансляция экрана остановлена на компьютере"
                    )

                    else -> null
                }

                is SignalMessage.StreamStats -> {
                    motionSupported = message.hostMetrics?.get("motion")?.toString() == "1"
                    hostMetrics = mapOf("capture" to "Захват с ожиданием", "conversion" to "Конвертация",
                        "encode" to "Кодирование", "queue" to "Очередь ПК").map { (key, title) ->
                        val n = message.hostMetrics?.get(key)?.toString()?.toDoubleOrNull()
                        title to (if (n == null) "—" else if (key == "queue") n.toInt().toString() else "%.2f мс".format(n))
                    }.toMap()
                    message.captureFps?.let { hostCaptureFps = it.roundToInt() }
                    message.encodeFps?.let { hostEncodeFps = it.roundToInt() }
                    if (reachedConnected) emitConnected()
                    null
                }

                is SignalMessage.Error -> when (message.code) {
                    "host_offline", "host_unavailable" -> AttemptOutcome.Terminal(FRIENDLY_HOST_OFFLINE)
                    "busy" -> AttemptOutcome.Terminal(FRIENDLY_BUSY)
                    "device_not_found", "not_found" -> AttemptOutcome.Terminal(FRIENDLY_COMPUTER_NOT_FOUND)
                    "token_expired", "access_token_expired", "unauthorized" ->
                        AttemptOutcome.TokenRejected(token, stable = reachedConnected)

                    else -> {
                        val friendly = friendlySignalingError(message.code, message.message)
                        if (!sessionCreated) AttemptOutcome.Terminal(friendly) else transient(friendly)
                    }
                }

                is SignalMessage.PeerLeft -> transient(
                    if (message.reason == "host_reconnected") "Компьютер переподключается"
                    else "Компьютер отключился"
                )

                is SignalMessage.Unknown -> null
                null -> null
            }
        }

        val request = Request.Builder()
            .url(transport.wsUrl("/api/v1/computers/$computerId/stream/ws"))
            .header("Authorization", "Bearer $token")
            .build()

        val wsListener = object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {}

            override fun onMessage(webSocket: WebSocket, text: String) {
                events.trySend(AttemptEvent.SignalText(text))
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(1000, null)
                events.trySend(AttemptEvent.SocketClosed(code, reason))
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                events.trySend(AttemptEvent.SocketClosed(code, reason))
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                val httpCode = response?.code
                val message = if (httpCode == 401) null else friendlyNetworkMessage(t)
                events.trySend(AttemptEvent.SocketFailed(httpCode, message))
            }
        }

        var outcome: AttemptOutcome? = null
        try {
            socketRef.set(transport.client.newWebSocket(request, wsListener))
            while (outcome == null && currentCoroutineContext().isActive) {
                val event = events.receiveCatching().getOrNull() ?: break
                outcome = when (event) {
                    is AttemptEvent.SignalText -> handleSignal(event.text)

                    is AttemptEvent.SocketClosed -> when (event.code) {
                        WS_CLOSE_TOKEN_EXPIRED ->
                            AttemptOutcome.TokenRejected(token, stable = reachedConnected)

                        WS_CLOSE_HOST_OFFLINE -> AttemptOutcome.Terminal(FRIENDLY_HOST_OFFLINE)
                        WS_CLOSE_BUSY -> AttemptOutcome.Terminal(FRIENDLY_BUSY)
                        else -> transient(
                            if (event.code == WS_CLOSE_SESSION_ENDED || event.code == 1000 || event.code == 1001) {
                                "Сессия трансляции завершена"
                            } else {
                                "Соединение с сервером прервано"
                            }
                        )
                    }

                    is AttemptEvent.SocketFailed -> when (event.httpCode) {
                        401 -> AttemptOutcome.TokenRejected(token, stable = reachedConnected)
                        403 -> AttemptOutcome.Terminal("Нет доступа к этому компьютеру.")
                        404 -> AttemptOutcome.Terminal(FRIENDLY_COMPUTER_NOT_FOUND)
                        else -> transient(
                            event.message ?: "Не удалось подключиться к серверу ZanshinDesk"
                        )
                    }

                    is AttemptEvent.LocalCandidate -> {
                        sendLocalCandidate(
                            candidate = event.candidate,
                            socket = socketRef.get(),
                            lock = offerLock,
                            pending = pendingCandidates,
                            isOfferSent = { offerSent }
                        )
                        null
                    }

                    is AttemptEvent.ConnectionChanged -> when (event.state) {
                        PeerConnection.PeerConnectionState.CONNECTED -> {
                            disconnectJob?.cancel()
                            disconnectJob = null
                            reachedConnected = true
                            emitConnected()
                            sendStreamSettings()
                            null
                        }

                        PeerConnection.PeerConnectionState.DISCONNECTED -> {
                            // Короткий разрыв ICE может восстановиться сам: даём
                            // соединению шанс, прежде чем перезапускать сессию.
                            if (disconnectJob?.isActive != true) {
                                disconnectJob = launch {
                                    delay(DISCONNECT_GRACE_MS)
                                    events.trySend(
                                        AttemptEvent.Transient("Связь с компьютером прервана")
                                    )
                                }
                            }
                            null
                        }

                        PeerConnection.PeerConnectionState.FAILED ->
                            transient("Не удалось установить соединение с компьютером")

                        PeerConnection.PeerConnectionState.CLOSED ->
                            transient("Соединение с компьютером закрыто")

                        else -> null
                    }

                    is AttemptEvent.RemoteVideoTrack -> {
                        setActiveTrack(event.track)
                        null
                    }

                    is AttemptEvent.StatsTick -> {
                        val pc = peerRef.get()
                        if (pc != null) {
                            runCatching {
                                pc.getStats { report ->
                                    val sample = extractRawStats(report)
                                    val stats = statsTracker.onSample(
                                        bytesReceived = sample.bytesReceived,
                                        framesPerSecond = sample.framesPerSecond,
                                        roundTripTimeMs = sample.roundTripTimeMs,
                                        jitterMs = sample.jitterMs,
                                        timeMs = SystemClock.elapsedRealtime(),
                                        frameWidth = sample.frameWidth,
                                        frameHeight = sample.frameHeight,
                                        framesDecoded = sample.framesDecoded,
                                        framesDropped = sample.framesDropped,
                                        packetsLost = sample.packetsLost,
                                        codec = sample.codec,
                                        packetsReceived = sample.packetsReceived
                                    )
                                    val old = previous?.video
                                    val current = sample.video
                                    fun delta(key: String): Double? {
                                        val before = (old?.get(key) as? Number)?.toDouble() ?: return null
                                        val after = (current?.get(key) as? Number)?.toDouble() ?: return null
                                        return (after - before).takeIf { it.isFinite() && it >= 0 }
                                    }
                                    fun average(sum: String, count: String): String {
                                        val n = delta(count)?.takeIf { it > 0 } ?: return "—"
                                        return "%.2f мс".format((delta(sum) ?: return "—") * 1000 / n)
                                    }
                                    previous = sample
                                    events.trySend(AttemptEvent.Stats(stats.copy(diagnostics = mapOf(
                                        "Маршрут" to sample.route,
                                        "Декодер" to (current?.get("decoderImplementation")?.toString() ?: "—"),
                                        "Декодирование" to average("totalDecodeTime", "framesDecoded"),
                                        "Буфер" to average("jitterBufferDelay", "jitterBufferEmittedCount")
                                    ))))
                                }
                            }
                        }
                        null
                    }

                    is AttemptEvent.Stats -> {
                        latestStats = event.stats
                        if (reachedConnected) emitConnected()
                        null
                    }

                    is AttemptEvent.Transient -> transient(event.reason)
                }
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            outcome = transient(friendlyNetworkMessage(e))
        } finally {
            finished.set(true)
            ticker?.cancel()
            disconnectJob?.cancel()
            runCatching { onControlChannelState(false) }
            withContext(NonCancellable) {
                setActiveTrack(null)
                val socket = socketRef.getAndSet(null)
                if (socket != null) runCatching { socket.close(1000, "client_closed") }
                val dc = dataChannel
                dataChannel = null
                if (dc != null) {
                    synchronized(channelLock) {
                        if (controlChannel === dc) {
                            controlChannel = null
                            motion = null
                        }
                    }
                    runCatching { motionChannel?.dispose() }
                    runCatching { dc.unregisterObserver() }
                    runCatching { dc.dispose() }
                }
                val pc = peerRef.getAndSet(null)
                if (pc != null) {
                    runCatching { pc.close() }
                    runCatching { pc.dispose() }
                }
                events.cancel()
            }
        }
        outcome ?: transient(null)
    }

    private sealed interface AttemptOutcome {
        val stable: Boolean

        data class Transient(
            val reason: String?,
            val sessionCreated: Boolean,
            override val stable: Boolean
        ) : AttemptOutcome

        data class TokenRejected(
            val token: String,
            override val stable: Boolean
        ) : AttemptOutcome

        data class Terminal(val reason: String) : AttemptOutcome {
            override val stable: Boolean = false
        }
    }

    private sealed interface AttemptEvent {
        data class SignalText(val text: String) : AttemptEvent
        data class SocketClosed(val code: Int, val reason: String) : AttemptEvent
        data class SocketFailed(val httpCode: Int?, val message: String?) : AttemptEvent
        data class LocalCandidate(val candidate: IceCandidatePayload) : AttemptEvent
        data class ConnectionChanged(val state: PeerConnection.PeerConnectionState) : AttemptEvent
        data class RemoteVideoTrack(val track: VideoTrack) : AttemptEvent
        data object StatsTick : AttemptEvent
        data class Stats(val stats: StreamStats) : AttemptEvent
        data class Transient(val reason: String?) : AttemptEvent
    }

    private companion object {
        const val CONTROL_CHANNEL_LABEL = "control"
        const val STATS_POLL_INTERVAL_MS = 1_000L
        const val MAX_TOKEN_REFRESH_ATTEMPTS = 2
        const val DISCONNECT_GRACE_MS = 3_000L
    }
}

private data class RawStatsSample(
    val video: Map<String, Any?>?, val route: String,
    val bytesReceived: Long?,
    val framesPerSecond: Double?,
    val jitterMs: Double?,
    val roundTripTimeMs: Double?,
    val frameWidth: Int? = null,
    val frameHeight: Int? = null,
    val framesDecoded: Long? = null,
    val framesDropped: Long? = null,
    val packetsLost: Long? = null,
    val packetsReceived: Long? = null,
    val codec: String? = null
)

/** Достаёт из RTCStatsReport агрегаты входящего видео и RTT выбранной пары. */
private fun extractRawStats(report: RTCStatsReport): RawStatsSample {
    var bytes: Long? = null
    var fps: Double? = null
    var jitterMs: Double? = null
    var video: Map<String, Any?>? = null
    val rttMs: Double?
    var frameWidth: Int? = null
    var frameHeight: Int? = null
    var framesDecoded: Long? = null
    var framesDropped: Long? = null
    var packetsLost: Long? = null
    var packetsReceived: Long? = null
    var codec: String? = null
    val codecsById = HashMap<String, String>()
    for (stat in report.statsMap.values) {
        if (stat.type == "codec") {
            val mime = (stat.members["mimeType"] as? String)?.takeIf { it.isNotBlank() }
            if (mime != null) codecsById[stat.id] = mime
        }
    }
    for (stat in report.statsMap.values) {
        when (stat.type) {
            "inbound-rtp" -> {
                val kind = (stat.members["kind"] ?: stat.members["mediaType"]) as? String
                if (kind != null && kind != "video") continue
                if (bytes == null) {
                    video = stat.members
                    bytes = (stat.members["bytesReceived"] as? Number)?.toLong()
                    fps = (stat.members["framesPerSecond"] as? Number)?.toDouble()
                    if (fps == null) {
                        // Some WebRTC builds omit `framesPerSecond`; derive it
                        // from framesDecoded delta between two stats samples is
                        // left to the UI, which shows both values.
                    }
                    jitterMs = (stat.members["jitter"] as? Number)?.toDouble()?.times(1000.0)
                    frameWidth = (stat.members["frameWidth"] as? Number)?.toInt()
                    frameHeight = (stat.members["frameHeight"] as? Number)?.toInt()
                    framesDecoded = (stat.members["framesDecoded"] as? Number)?.toLong()
                    framesDropped = (stat.members["framesDropped"] as? Number)?.toLong()
                    packetsLost = (stat.members["packetsLost"] as? Number)?.toLong()
                    packetsReceived = (stat.members["packetsReceived"] as? Number)?.toLong()
                    val codecId = stat.members["codecId"] as? String
                    codec = codecId?.let { codecsById[it] }?.substringAfter('/', "")
                        ?.takeIf { it.isNotBlank() }
                    if (codec == null) {
                        // Fallback: report the first known video codec MIME.
                        codec = codecsById.values.firstOrNull {
                            it.startsWith("video/", ignoreCase = true)
                        }?.substringAfter('/', "")
                    }
                }
            }

        }
    }
    val transports = report.statsMap.values.filter { it.type == "transport" }
    val transport = video?.get("transportId")?.toString()?.let { report.statsMap[it] }
        ?: transports.singleOrNull()
    val pair = transport?.members?.get("selectedCandidatePairId")?.toString()
        ?.let { report.statsMap[it] }?.members
    rttMs = (pair?.get("currentRoundTripTime") as? Number)?.toDouble()?.times(1000)
    val candidates = listOf("localCandidateId", "remoteCandidateId").mapNotNull { key ->
        pair?.get(key)?.toString()?.let { report.statsMap[it]?.members }
    }
    val kinds = candidates.mapNotNull { it["candidateType"] as? String }
    val route = when {
        "relay" in kinds -> "TURN"
        "srflx" in kinds -> "STUN-assisted"
        kinds.size == 2 && kinds.all { it == "host" || it == "prflx" } -> "Direct"
        else -> "—"
    }
    val protocol = candidates.firstOrNull()?.get("protocol")?.toString()?.uppercase() ?: "—"
    return RawStatsSample(
        video = video, route = "$route / $protocol",
        bytesReceived = bytes,
        framesPerSecond = fps,
        jitterMs = jitterMs,
        roundTripTimeMs = rttMs,
        frameWidth = frameWidth,
        frameHeight = frameHeight,
        framesDecoded = framesDecoded,
        framesDropped = framesDropped,
        packetsLost = packetsLost,
        packetsReceived = packetsReceived,
        codec = codec
    )
}

private fun sendLocalCandidate(
    candidate: IceCandidatePayload,
    socket: WebSocket?,
    lock: Any,
    pending: MutableList<IceCandidatePayload>,
    isOfferSent: () -> Boolean
) {
    if (candidate.candidate.isBlank() || socket == null) return
    synchronized(lock) {
        if (isOfferSent()) {
            socket.send(iceSignal(candidate))
        } else {
            pending.add(candidate)
        }
    }
}
