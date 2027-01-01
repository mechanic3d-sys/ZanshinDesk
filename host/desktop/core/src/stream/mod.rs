//! Real-time desktop streaming for the Windows Host.
//!
//! The module is split into small, testable pieces:
//! - [`capture`] grabs the primary display through DXGI Desktop Duplication,
//! - [`nv12`] converts BGRA frames to NV12,
//! - [`encoder`] encodes NV12 frames with a Media Foundation H.264 MFT
//!   (hardware MFTs first, software fallback),
//! - [`pipeline`] glues capture and encoding together on a dedicated thread,
//! - [`signaling`] parses/builds the JSON frames relayed by the backend,
//! - [`peer`] owns the WebRTC peer connection, the H.264 track and the
//!   `control` data channel,
//! - [`control`] injects remote mouse/keyboard input into Windows.
//!
//! Video and input travel only through the WebRTC peer connection (DTLS-SRTP,
//! peer-to-peer when possible, TURN relay otherwise). The backend sees only
//! small SDP/ICE/state JSON frames on a dedicated WebSocket, never media.
//!
//! [`spawn_manager`] wires these pieces together: it keeps the signaling
//! WebSocket alive (with backoff), runs one viewer session at a time, forwards
//! encoded H.264 access units to the RTP track (dropping stale frames until the
//! next keyframe), adapts the bitrate to the network and publishes a
//! [`StreamStatus`] for the Host UI.

#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
pub mod control;
#[cfg(windows)]
pub mod encoder;
#[cfg(windows)]
pub mod nv12;
#[cfg(windows)]
pub mod peer;
#[cfg(windows)]
pub mod pipeline;
#[cfg(windows)]
pub mod signaling;

#[cfg(windows)]
mod manager {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use futures_util::{SinkExt, StreamExt};
    use rtc::rtp_transceiver::PayloadType;
    use serde::Serialize;
    use serde_json::{json, Value};
    use tokio::sync::{mpsc, watch};
    use tokio::task::JoinHandle;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use url::Url;
    use webrtc::data_channel::{DataChannel, DataChannelEvent};
    use webrtc::peer_connection::{RTCIceCandidateInit, RTCPeerConnectionState};

    use crate::client::{HostApi, HostSocket, WsConnectError};
    use crate::engine::backoff_secs;

    use super::control;
    use super::encoder::auto_bitrate_bps;
    use super::peer::{ice_servers_from_json, PeerEvent, PeerNetStats, PeerSession};
    use super::pipeline::{
        spawn_pipeline, EncodedPacket, PipelineConfig, PipelineEvent, PipelineHandle,
        StreamSettings,
    };
    use super::signaling::{
        self, answer_payload, host_signal_frame, ice_payload, offer_sdp, parse_host_signal,
        remote_ice_candidate, stream_details, stream_state_payload, stream_stats_payload,
        HostSignal, StreamState,
    };

    /// Data channel label used for remote input and liveness pings.
    pub const CONTROL_LABEL: &str = "control";
    const PIPELINE_RETRY: Duration = Duration::from_secs(3);
    const PEER_DISCONNECT_GRACE: Duration = Duration::from_secs(6);
    const STATS_INTERVAL: Duration = Duration::from_secs(1);

    type WsSink = futures_util::stream::SplitSink<HostSocket, WsMessage>;

    /// State of the Host streaming subsystem, mirrored into the Host UI as
    /// JSON (`{"state": "streaming", ...}`).
    #[derive(Debug, Clone, PartialEq, Serialize)]
    #[serde(tag = "state", rename_all = "camelCase")]
    pub enum StreamStatus {
        /// The Host is not paired / presence is offline; no stream manager runs.
        Idle,
        /// Signaling WebSocket is being established or re-established.
        #[serde(rename_all = "camelCase")]
        Connecting {
            message: String,
            attempt: u32,
            retry_in_secs: u32,
        },
        /// Signaling is online, waiting for an Android viewer.
        #[serde(rename_all = "camelCase")]
        Ready {
            paused: bool,
            encoder: Option<String>,
            hardware: Option<bool>,
        },
        /// A viewer joined; WebRTC negotiation or renegotiation is in progress.
        #[serde(rename_all = "camelCase")]
        Negotiating {
            paused: bool,
            encoder: Option<String>,
            hardware: Option<bool>,
        },
        /// A viewer is connected and receiving video.
        #[serde(rename_all = "camelCase")]
        Streaming {
            paused: bool,
            width: u32,
            height: u32,
            fps: f32,
            target_fps: u32,
            bitrate_kbps: u32,
            target_bitrate_kbps: u32,
            encoder: String,
            hardware: bool,
            frames: u64,
            dropped: u64,
            rtt_ms: Option<u32>,
            available_bitrate_kbps: Option<u32>,
        },
        /// Capture or encoding failed; the manager keeps retrying in the
        /// background and recovers automatically.
        #[serde(rename_all = "camelCase")]
        Error { message: String },
    }

    enum StreamCommand {
        SetPaused(bool),
    }

    /// Cloneable handle owned by the presence engine. Dropping it aborts the
    /// stream manager and stops the capture/encode thread.
    pub struct StreamHandle {
        commands: mpsc::UnboundedSender<StreamCommand>,
        task: JoinHandle<()>,
    }

    impl StreamHandle {
        pub fn set_paused(&self, paused: bool) {
            let _ = self.commands.send(StreamCommand::SetPaused(paused));
        }
    }

    impl Drop for StreamHandle {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    struct StartedInfo {
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        encoder: String,
        hardware: bool,
    }

    #[derive(Debug, Clone, Default)]
    struct StatsSnapshot {
        fps: f32,
        capture_fps: f32,
        bitrate_kbps: u32,
        dropped: u64,
        rtt_ms: Option<u32>,
        available_kbps: Option<u32>,
    }

    #[derive(Default)]
    struct StatusCtx {
        signaling_retry: Option<(u32, u32)>,
        paused: bool,
        pipeline_error: Option<String>,
        info: Option<StartedInfo>,
        stats: StatsSnapshot,
    }

    fn publish(
        tx: &watch::Sender<StreamStatus>,
        ctx: &StatusCtx,
        session_active: bool,
        connected: bool,
        frames_sent: u64,
    ) {
        let info = ctx.info.as_ref();
        let encoder = info.map(|info| info.encoder.clone());
        let hardware = info.map(|info| info.hardware);
        let status = if let Some((attempt, retry_in_secs)) = ctx.signaling_retry {
            StreamStatus::Connecting {
                message: if attempt == 0 {
                    "Подключение к серверу…".to_string()
                } else {
                    "Нет связи с сервером сигнализации. Переподключаемся…".to_string()
                },
                attempt,
                retry_in_secs,
            }
        } else if let Some(message) = &ctx.pipeline_error {
            StreamStatus::Error {
                message: message.clone(),
            }
        } else if session_active {
            match info {
                Some(info) if connected => StreamStatus::Streaming {
                    paused: ctx.paused,
                    width: info.width,
                    height: info.height,
                    fps: ctx.stats.fps,
                    target_fps: info.fps,
                    bitrate_kbps: ctx.stats.bitrate_kbps,
                    target_bitrate_kbps: info.bitrate_kbps,
                    encoder: info.encoder.clone(),
                    hardware: info.hardware,
                    frames: frames_sent,
                    dropped: ctx.stats.dropped,
                    rtt_ms: ctx.stats.rtt_ms,
                    available_bitrate_kbps: ctx.stats.available_kbps,
                },
                _ => StreamStatus::Negotiating {
                    paused: ctx.paused,
                    encoder,
                    hardware,
                },
            }
        } else {
            StreamStatus::Ready {
                paused: ctx.paused,
                encoder,
                hardware,
            }
        };
        tx.send_replace(status);
    }

    /// Spawns the stream manager for a paired Host. The task keeps running
    /// until the returned handle is dropped (which aborts it) or the manager
    /// hits an unrecoverable configuration error.
    pub fn spawn_manager(
        server: Url,
        host_token: String,
        status_tx: watch::Sender<StreamStatus>,
        user_paused: Arc<AtomicBool>,
        initial_paused: bool,
    ) -> StreamHandle {
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        user_paused.store(initial_paused, Ordering::SeqCst);
        let task = tokio::spawn(run_manager(
            server,
            host_token,
            status_tx,
            command_rx,
            user_paused,
            initial_paused,
        ));
        StreamHandle {
            commands: command_tx,
            task,
        }
    }

    async fn run_manager(
        server: Url,
        token: String,
        status_tx: watch::Sender<StreamStatus>,
        mut commands: mpsc::UnboundedReceiver<StreamCommand>,
        user_paused: Arc<AtomicBool>,
        initial_paused: bool,
    ) {
        let api = match HostApi::new(server) {
            Ok(api) => api,
            Err(error) => {
                status_tx.send_replace(StreamStatus::Error {
                    message: format!(
                        "Не удалось создать клиент сервера: {}",
                        error.user_message()
                    ),
                });
                return;
            }
        };

        let mut ctx = StatusCtx {
            paused: initial_paused,
            ..Default::default()
        };
        // Pipeline pieces are kept outside the signaling reconnect loop so a
        // signaling hiccup never tears down capture or the hardware encoder.
        let mut pipeline_handle: Option<PipelineHandle> = None;
        let mut pipeline_packets: Option<mpsc::Receiver<EncodedPacket>> = None;
        let mut pipeline_events: Option<mpsc::UnboundedReceiver<PipelineEvent>> = None;
        let mut pipeline_retry_at: Option<Instant> = Some(Instant::now());
        let mut applied_pause: Option<bool> = None;
        let mut attempt: u32 = 0;

        loop {
            while let Ok(command) = commands.try_recv() {
                match command {
                    StreamCommand::SetPaused(paused) => {
                        user_paused.store(paused, Ordering::SeqCst);
                    }
                }
            }
            ctx.paused = user_paused.load(Ordering::SeqCst);
            ctx.signaling_retry = Some((attempt, 0));
            publish(&status_tx, &ctx, false, false, 0);

            let socket = match api.connect_stream_socket(&token).await {
                Ok(socket) => socket,
                Err(WsConnectError::TokenRejected) => {
                    // The presence engine owns pairing/token rejection; here
                    // we only retry slowly (e.g. backend temporarily 404).
                    attempt = attempt.saturating_add(1);
                    let delay = backoff_secs(attempt).max(5);
                    ctx.signaling_retry = Some((attempt, delay as u32));
                    publish(&status_tx, &ctx, false, false, 0);
                    wait_delay(delay, &mut commands, &user_paused).await;
                    continue;
                }
                Err(WsConnectError::Network(code)) => {
                    let _ = code;
                    attempt = attempt.saturating_add(1);
                    let delay = backoff_secs(attempt);
                    ctx.signaling_retry = Some((attempt, delay as u32));
                    publish(&status_tx, &ctx, false, false, 0);
                    wait_delay(delay, &mut commands, &user_paused).await;
                    continue;
                }
            };

            attempt = 0;
            ctx.signaling_retry = None;
            let (mut writer, mut reader) = socket.split();

            // Per-connection session state. A signaling reconnect always ends
            // the viewer session (the backend kicks the viewer too).
            let mut session_id: Option<String> = None;
            let mut ice_servers_json: Value = Value::Array(Vec::new());
            let mut peer: Option<PeerSession> = None;
            let mut peer_rx: Option<mpsc::UnboundedReceiver<PeerEvent>> = None;
            let mut dc: Option<Arc<dyn DataChannel>> = None;
            let mut motion: Option<Arc<dyn DataChannel>> = None;
            let mut input = control::InputSession::default();
            let mut pending_ice: Vec<RTCIceCandidateInit> = Vec::new();
            let mut connected = false;
            let mut need_keyframe = true;
            let mut payload_type: Option<PayloadType> = None;
            let mut frames_sent: u64 = 0;
            let mut last_pts: Option<i64> = None;
            let mut disconnected_since: Option<Instant> = None;
            let mut loss_streak: u32 = 0;
            let mut max_bitrate_kbps = 0_u32;
            let mut viewer_settings = StreamSettings::default();
            ctx.stats = StatsSnapshot::default();
            publish(&status_tx, &ctx, false, false, 0);

            let mut ticker = tokio::time::interval(STATS_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;

            loop {
                // (Re)start the capture/encode pipeline when due.
                if pipeline_handle.is_none()
                    && pipeline_retry_at.map_or(false, |at| Instant::now() >= at)
                {
                    pipeline_retry_at = None;
                    let config = PipelineConfig {
                        fps: viewer_settings.fps,
                        prefer_hardware: true,
                        bitrate: viewer_settings.bitrate_bps,
                        prefer_quality: viewer_settings.prefer_quality,
                        max_width: viewer_settings.max_width,
                        max_height: viewer_settings.max_height,
                    };
                    let parts = spawn_pipeline(config);
                    pipeline_handle = Some(parts.handle);
                    pipeline_packets = Some(parts.packets);
                    pipeline_events = Some(parts.events);
                    applied_pause = None;
                }
                if let Some(handle) = pipeline_handle.as_ref() {
                    let want_pause = ctx.paused || session_id.is_none();
                    if applied_pause != Some(want_pause) {
                        handle.pause(want_pause);
                        applied_pause = Some(want_pause);
                        if !want_pause {
                            // The first forwarded packet must be an IDR so the
                            // decoder can start immediately.
                            need_keyframe = true;
                        }
                    }
                }

                tokio::select! {
                    command = commands.recv() => {
                        match command {
                            Some(StreamCommand::SetPaused(paused)) => {
                                user_paused.store(paused, Ordering::SeqCst);
                                ctx.paused = paused;
                                if paused { input.release(); }
                                need_keyframe = true;
                                if connected {
                                    if let Some(sid) = session_id.as_deref() {
                                        let state = if paused { StreamState::Paused } else { StreamState::Streaming };
                                        let details = ctx.info.as_ref().map(|info| {
                                            stream_details(info.width, info.height, info.fps, info.bitrate_kbps, &info.encoder, info.hardware)
                                        });
                                        let payload = stream_state_payload(state, details.as_ref());
                                        if send_wrapped(&mut writer, sid, payload).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                                publish(&status_tx, &ctx, session_id.is_some(), connected, frames_sent);
                            }
                            None => return,
                        }
                    }
                    incoming = reader.next() => {
                        match incoming {
                            Some(Ok(WsMessage::Text(text))) => {
                                match parse_host_signal(text.as_str()) {
                                    HostSignal::Ready { .. } => {}
                                    HostSignal::ViewerJoined { session_id: new_sid, ice_servers } => {
                                        if let Some(old) = peer.take() {
                                            old.close().await;
                                        }
                                        session_id = Some(new_sid);
                                        ice_servers_json = ice_servers;
                                        peer = None;
                                        peer_rx = None;
                                        dc = None;
                                        motion = None;
                                        input = control::InputSession::default();
                                        pending_ice.clear();
                                        connected = false;
                                        need_keyframe = true;
                                        payload_type = None;
                                        frames_sent = 0;
                                        disconnected_since = None;
                                        loss_streak = 0;
                                        viewer_settings = StreamSettings::default();
                                        ctx.stats = StatsSnapshot::default();
                                        if pipeline_handle.is_none() {
                                            pipeline_retry_at = Some(Instant::now());
                                        }
                                        publish(&status_tx, &ctx, true, false, 0);
                                    }
                                    HostSignal::PeerLeft { session_id: left_sid, .. } => {
                                        if session_id.as_deref() == Some(left_sid.as_str()) {
                                            if let Some(old) = peer.take() {
                                                old.close().await;
                                            }
                                            session_id = None;
                                            peer_rx = None;
                                            dc = None;
                                            motion = None;
                                            input = control::InputSession::default();
                                            pending_ice.clear();
                                            connected = false;
                                            need_keyframe = true;
                                            payload_type = None;
                                            frames_sent = 0;
                                            disconnected_since = None;
                                            viewer_settings = StreamSettings::default();
                                            ctx.stats = StatsSnapshot::default();
                                            publish(&status_tx, &ctx, false, false, 0);
                                        }
                                    }
                                    HostSignal::PeerSignal { session_id: sig_sid, payload } => {
                                        if session_id.as_deref() == Some(sig_sid.as_str()) {
                                            if let Some(sdp) = offer_sdp(&payload) {
                                                // A fresh offer (first negotiation or viewer-side
                                                // reconnect) always gets a fresh peer connection.
                                                if let Some(old) = peer.take() {
                                                    old.close().await;
                                                }
                                                dc = None;
                                                motion = None;
                                                input = control::InputSession::default();
                                                connected = false;
                                                need_keyframe = true;
                                                payload_type = None;
                                                disconnected_since = None;
                                                frames_sent = 0;
                                                let (peer_tx, peer_events) = mpsc::unbounded_channel();
                                                // Replacing the receiver discards stale events
                                                // (e.g. ICE candidates) from the previous peer.
                                                peer_rx = Some(peer_events);
                                                let ice = ice_servers_from_json(&ice_servers_json);
                                                match PeerSession::create(ice, sdp, peer_tx).await {
                                                    Ok(session) => {
                                                        let answer = answer_payload(session.answer_sdp());
                                                        peer = Some(session);
                                                        let sent = send_wrapped(&mut writer, &sig_sid, answer).await;
                                                        if sent.is_err() {
                                                            break;
                                                        }
                                                        if let Some(current) = peer.as_ref() {
                                                            for candidate in pending_ice.drain(..) {
                                                                let _ = current.add_ice_candidate(candidate).await;
                                                            }
                                                        }
                                                    }
                                                    Err(error) => {
                                                        let _ = send_wrapped(
                                                            &mut writer,
                                                            &sig_sid,
                                                            signaling::error_payload("webrtc_failed", &error),
                                                        )
                                                        .await;
                                                    }
                                                }
                                                publish(&status_tx, &ctx, true, false, 0);
                                            } else if let Some(candidate) = remote_ice_candidate(&payload) {
                                                if let Some(current) = peer.as_ref() {
                                                    let _ = current.add_ice_candidate(candidate).await;
                                                } else if pending_ice.len() < 64 {
                                                    pending_ice.push(candidate);
                                                }
                                            }
                                        }
                                    }
                                    HostSignal::Error { message, .. } => {
                                        // Relay of a rejected frame (e.g. payload_too_large);
                                        // never contains secrets. Keep it for diagnostics only.
                                        let _ = message;
                                    }
                                    HostSignal::Unknown(_) => {}
                                }
                            }
                            Some(Ok(WsMessage::Ping(payload))) => {
                                if writer.send(WsMessage::Pong(payload)).await.is_err() {
                                    break;
                                }
                            }
                            Some(Ok(WsMessage::Pong(_))) => {}
                            Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                            Some(Ok(_)) => {}
                        }
                    }
                    packet = recv_packet(&mut pipeline_packets) => {
                        match packet {
                            Some(packet) => {
                                if connected {
                                    if let (Some(current), Some(pt)) = (peer.as_ref(), payload_type) {
                                        if !need_keyframe || packet.keyframe {
                                            need_keyframe = false;
                                            let target_fps = ctx.info.as_ref().map(|info| info.fps.max(1)).unwrap_or(30);
                                            let duration = last_pts.replace(packet.pts_ms)
                                                .filter(|_| frames_sent > 0)
                                                .map(|p| packet.pts_ms.saturating_sub(p))
                                                .filter(|d| (1..=1000).contains(d))
                                                .map(|d| Duration::from_millis(d as u64))
                                                .unwrap_or_else(|| Duration::from_secs_f64(1.0 / target_fps as f64));
                                            if let Err(_error) = current.write_sample(pt, packet.data, duration).await {
                                                // The track is no longer writable: treat as
                                                // peer failure and wait for a new offer.
                                                if let Some(old) = peer.take() {
                                                    old.close().await;
                                                }
                                                dc = None;
                                                motion = None;
                                                input = control::InputSession::default();
                                                connected = false;
                                                need_keyframe = true;
                                                payload_type = None;
                                                disconnected_since = None;
                                                publish(&status_tx, &ctx, session_id.is_some(), false, frames_sent);
                                            } else {
                                                frames_sent = frames_sent.wrapping_add(1);
                                            }
                                        }
                                    }
                                }
                                // Without a connected viewer (or before the first
                                // keyframe) packets are intentionally dropped: the
                                // bounded channel keeps only the newest frames.
                            }
                            None => {
                                let specific = drain_pipeline_error(&mut pipeline_events);
                                pipeline_handle = None;
                                pipeline_packets = None;
                                pipeline_events = None;
                                applied_pause = None;
                                pipeline_retry_at = Some(Instant::now() + PIPELINE_RETRY);
                                input.release();
                                motion = None;
                                mark_pipeline_failed(
                                    &mut ctx, specific, &mut peer, &mut dc, &mut connected,
                                    &mut need_keyframe, &mut payload_type, &mut frames_sent,
                                    &mut disconnected_since, &mut session_id, &mut writer,
                                ).await;
                                publish(&status_tx, &ctx, session_id.is_some(), false, frames_sent);
                            }
                        }
                    }
                    event = recv_pipeline_event(&mut pipeline_events) => {
                        match event {
                            Some(PipelineEvent::Started { width, height, fps, bitrate_kbps, encoder, hardware }) => {
                                let restarted = ctx.info.as_ref().map_or(true, |prev| {
                                    prev.width != width || prev.height != height
                                        || prev.fps != fps
                                        || prev.encoder != encoder || prev.hardware != hardware
                                });
                                let details_changed = restarted
                                    || ctx
                                        .info
                                        .as_ref()
                                        .map_or(true, |prev| prev.bitrate_kbps != bitrate_kbps);
                                let new_info = StartedInfo { width, height, fps, bitrate_kbps, encoder, hardware };
                                max_bitrate_kbps = auto_bitrate_bps(
                                    width,
                                    height,
                                    fps,
                                    viewer_settings.prefer_quality,
                                ) / 1000;
                                if restarted {
                                    need_keyframe = true;
                                }
                                if details_changed && connected {
                                    if let Some(sid) = session_id.as_deref() {
                                        let details = stream_details(width, height, fps, bitrate_kbps, &new_info.encoder, new_info.hardware);
                                        let state = if ctx.paused { StreamState::Paused } else { StreamState::Streaming };
                                        let _ = send_wrapped(&mut writer, sid, stream_state_payload(state, Some(&details))).await;
                                    }
                                }
                                ctx.info = Some(new_info);
                                ctx.pipeline_error = None;
                                publish(&status_tx, &ctx, session_id.is_some(), connected, frames_sent);
                            }
                            Some(PipelineEvent::Stats {
                                fps,
                                capture_fps,
                                bitrate_kbps,
                                dropped, metrics,
                            }) => {
                                ctx.stats.fps = fps;
                                ctx.stats.capture_fps = capture_fps;
                                ctx.stats.bitrate_kbps = bitrate_kbps;
                                ctx.stats.dropped = dropped;
                                if connected {
                                    if let Some(sid) = session_id.as_deref() {
                                        let mut payload = stream_stats_payload(
                                            capture_fps,
                                            fps,
                                            bitrate_kbps,
                                            dropped,
                                        );
                                        payload["metrics"] = metrics;
                                        let _ = send_wrapped(&mut writer, sid, payload).await;
                                    }
                                    publish(&status_tx, &ctx, session_id.is_some(), true, frames_sent);
                                }
                            }
                            Some(PipelineEvent::Warning { message }) => {
                                let _ = message;
                            }
                            Some(PipelineEvent::Error { message }) => {
                                pipeline_handle = None;
                                pipeline_packets = None;
                                pipeline_events = None;
                                applied_pause = None;
                                pipeline_retry_at = Some(Instant::now() + PIPELINE_RETRY);
                                input.release();
                                motion = None;
                                mark_pipeline_failed(
                                    &mut ctx, Some(message), &mut peer, &mut dc, &mut connected,
                                    &mut need_keyframe, &mut payload_type, &mut frames_sent,
                                    &mut disconnected_since, &mut session_id, &mut writer,
                                ).await;
                                publish(&status_tx, &ctx, session_id.is_some(), false, frames_sent);
                            }
                            None => {
                                let specific = drain_pipeline_error(&mut pipeline_events);
                                pipeline_handle = None;
                                pipeline_packets = None;
                                pipeline_events = None;
                                applied_pause = None;
                                pipeline_retry_at = Some(Instant::now() + PIPELINE_RETRY);
                                input.release();
                                motion = None;
                                mark_pipeline_failed(
                                    &mut ctx, specific, &mut peer, &mut dc, &mut connected,
                                    &mut need_keyframe, &mut payload_type, &mut frames_sent,
                                    &mut disconnected_since, &mut session_id, &mut writer,
                                ).await;
                                publish(&status_tx, &ctx, session_id.is_some(), false, frames_sent);
                            }
                        }
                    }
                    event = next_peer_event(&mut peer_rx) => {
                        match event {
                            Some(PeerEvent::Ice(candidate)) => {
                                if let Some(sid) = session_id.as_deref() {
                                    if let Some(payload) = ice_payload(&candidate) {
                                        if send_wrapped(&mut writer, sid, payload).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                            Some(PeerEvent::ConnectionState(state)) => {
                                match state {
                                    RTCPeerConnectionState::Connected => {
                                        if let Some(current) = peer.as_ref() {
                                            payload_type = current.negotiated_payload_type().await;
                                            connected = payload_type.is_some();
                                            disconnected_since = None;
                                            need_keyframe = true;
                                            frames_sent = 0;
                                            loss_streak = 0;
                                            if connected {
                                                if let Some(handle) = pipeline_handle.as_ref() {
                                                    handle.request_keyframe();
                                                }
                                                if let Some(sid) = session_id.as_deref() {
                                                    let state = if ctx.paused { StreamState::Paused } else { StreamState::Streaming };
                                                    let details = ctx.info.as_ref().map(|info| {
                                                        stream_details(info.width, info.height, info.fps, info.bitrate_kbps, &info.encoder, info.hardware)
                                                    });
                                                    let payload = stream_state_payload(state, details.as_ref());
                                                    if send_wrapped(&mut writer, sid, payload).await.is_err() {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                        publish(&status_tx, &ctx, session_id.is_some(), connected, frames_sent);
                                    }
                                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                                        if let Some(old) = peer.take() {
                                            old.close().await;
                                        }
                                        dc = None;
                                        motion = None;
                                        input = control::InputSession::default();
                                        peer_rx = None;
                                        pending_ice.clear();
                                        connected = false;
                                        need_keyframe = true;
                                        payload_type = None;
                                        disconnected_since = None;
                                        publish(&status_tx, &ctx, session_id.is_some(), false, frames_sent);
                                    }
                                    RTCPeerConnectionState::Disconnected => {
                                        input.release();
                                        if disconnected_since.is_none() {
                                            disconnected_since = Some(Instant::now());
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            Some(PeerEvent::DataChannel(channel)) => {
                                let label = channel.label().await.unwrap_or_default();
                                if label == CONTROL_LABEL && peer.is_some() {
                                    dc = Some(channel);
                                } else if label == "motion" && peer.is_some() {
                                    motion = Some(channel);
                                }
                            }
                            None => {}
                        }
                    }
                    movement = next_dc_event(&motion) => {
                        match movement {
                            Some(DataChannelEvent::OnMessage(msg)) if connected && disconnected_since.is_none() && dc.is_some()
                                && !ctx.paused && msg.data.len() < 1024 => {
                                if let Ok(value) = serde_json::from_slice::<Value>(&msg.data) {
                                    input.motion(&value);
                                }
                            }
                            Some(DataChannelEvent::OnClose) | None => motion = None,
                            _ => {}
                        }
                    }
                    dc_event = next_dc_event(&dc) => {
                        match dc_event {
                            Some(DataChannelEvent::OnMessage(message)) => {
                                if connected {
                                    if let Ok(text) = std::str::from_utf8(&message.data) {
                                        if let Ok(value) = serde_json::from_str::<Value>(text) {
                                            if let Some(new_settings) =
                                                control::parse_stream_settings(&value)
                                            {
                                                let changed = new_settings != viewer_settings;
                                                viewer_settings = new_settings;
                                                loss_streak = 0;
                                                if changed {
                                                    if let Some(info) = ctx.info.as_ref() {
                                                        max_bitrate_kbps = auto_bitrate_bps(
                                                            info.width,
                                                            info.height,
                                                            info.fps,
                                                            viewer_settings.prefer_quality,
                                                        ) / 1000;
                                                    }
                                                }
                                                // Send even when the manager state
                                                // matches: the long-lived pipeline may
                                                // still carry settings from a previous
                                                // viewer session. Equal settings are a
                                                // no-op inside the pipeline.
                                                if let Some(handle) = pipeline_handle.as_ref() {
                                                    handle.apply_settings(viewer_settings);
                                                }
                                            } else {
                                                if !ctx.paused && disconnected_since.is_none() { input.reliable(&value); }
                                            }
                                        }
                                    }
                                }
                            }
                            Some(DataChannelEvent::OnClose) | None => {
                                dc = None;
                                motion = None;
                                input = control::InputSession::default();
                            }
                            Some(_) => {}
                        }
                    }
                    _ = ticker.tick() => {
                        if let Some(since) = disconnected_since {
                            if since.elapsed() >= PEER_DISCONNECT_GRACE {
                                if let Some(old) = peer.take() {
                                    old.close().await;
                                }
                                dc = None;
                                motion = None;
                                input = control::InputSession::default();
                                peer_rx = None;
                                pending_ice.clear();
                                connected = false;
                                need_keyframe = true;
                                payload_type = None;
                                disconnected_since = None;
                                publish(&status_tx, &ctx, session_id.is_some(), false, frames_sent);
                            }
                        }
                        if connected {
                            if let Some(current) = peer.as_ref() {
                                let net = current.net_stats().await;
                                ctx.stats.rtt_ms = net.rtt_ms;
                                ctx.stats.available_kbps = net.available_outgoing_kbps;
                                if viewer_settings.bitrate_bps == 0 {
                                    adapt_bitrate(
                                        &mut ctx,
                                        &net,
                                        &mut loss_streak,
                                        pipeline_handle.as_ref(),
                                        max_bitrate_kbps,
                                    );
                                }
                                publish(&status_tx, &ctx, session_id.is_some(), true, frames_sent);
                            }
                        }
                    }
                }
            }

            // Signaling connection ended: tear down the viewer session (all
            // session locals are dropped at the end of this iteration).
            input.release();
            // The pipeline keeps running but is paused by the next loop iteration.
            if let Some(old) = peer.take() {
                old.close().await;
            }
            ctx.stats = StatsSnapshot::default();
            attempt = attempt.saturating_add(1);
            let delay = backoff_secs(attempt);
            ctx.signaling_retry = Some((attempt, delay as u32));
            publish(&status_tx, &ctx, false, false, 0);
            wait_delay(delay, &mut commands, &user_paused).await;
        }
    }

    async fn wait_delay(
        delay_secs: u64,
        commands: &mut mpsc::UnboundedReceiver<StreamCommand>,
        user_paused: &Arc<AtomicBool>,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(delay_secs);
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break,
                command = commands.recv() => match command {
                    Some(StreamCommand::SetPaused(paused)) => {
                        user_paused.store(paused, Ordering::SeqCst);
                    }
                    None => break,
                },
            }
        }
    }

    async fn send_wrapped(writer: &mut WsSink, session_id: &str, payload: Value) -> Result<(), ()> {
        let text = host_signal_frame(session_id, payload);
        writer
            .send(WsMessage::Text(text.into()))
            .await
            .map_err(|_| ())
    }

    async fn recv_packet(rx: &mut Option<mpsc::Receiver<EncodedPacket>>) -> Option<EncodedPacket> {
        match rx {
            Some(rx) => rx.recv().await,
            None => std::future::pending().await,
        }
    }

    async fn recv_pipeline_event(
        rx: &mut Option<mpsc::UnboundedReceiver<PipelineEvent>>,
    ) -> Option<PipelineEvent> {
        match rx {
            Some(rx) => rx.recv().await,
            None => std::future::pending().await,
        }
    }

    async fn next_peer_event(
        rx: &mut Option<mpsc::UnboundedReceiver<PeerEvent>>,
    ) -> Option<PeerEvent> {
        match rx {
            Some(rx) => rx.recv().await,
            None => std::future::pending().await,
        }
    }

    async fn next_dc_event(dc: &Option<Arc<dyn DataChannel>>) -> Option<DataChannelEvent> {
        match dc {
            Some(dc) => dc.poll().await,
            None => std::future::pending().await,
        }
    }

    fn drain_pipeline_error(
        rx: &mut Option<mpsc::UnboundedReceiver<PipelineEvent>>,
    ) -> Option<String> {
        let mut error = None;
        if let Some(rx) = rx.as_mut() {
            while let Ok(event) = rx.try_recv() {
                if let PipelineEvent::Error { message } = event {
                    error = Some(message);
                }
            }
        }
        error
    }

    /// Marks the pipeline as failed, stops the active peer and tells the viewer
    /// why the stream stopped. The signaling session stays open so the viewer
    /// can renegotiate once capture recovers.
    #[allow(clippy::too_many_arguments)]
    async fn mark_pipeline_failed(
        ctx: &mut StatusCtx,
        message: Option<String>,
        peer: &mut Option<PeerSession>,
        dc: &mut Option<Arc<dyn DataChannel>>,
        connected: &mut bool,
        need_keyframe: &mut bool,
        payload_type: &mut Option<PayloadType>,
        frames_sent: &mut u64,
        disconnected_since: &mut Option<Instant>,
        session_id: &mut Option<String>,
        writer: &mut WsSink,
    ) {
        let message =
            message.unwrap_or_else(|| "Захват экрана остановлен. Перезапускаем…".to_string());
        ctx.pipeline_error = Some(message.clone());
        ctx.info = None;
        ctx.stats = StatsSnapshot::default();
        *peer = None;
        *dc = None;
        *connected = false;
        *need_keyframe = true;
        *payload_type = None;
        *frames_sent = 0;
        *disconnected_since = None;
        if let Some(sid) = session_id.as_deref() {
            let payload =
                stream_state_payload(StreamState::Stopped, Some(&json!({ "message": message })));
            let _ = send_wrapped(writer, sid, payload).await;
        }
    }

    /// Adaptive bitrate: lowers the encoder target quickly on congestion or
    /// RTCP-reported loss and probes back up gradually when the network allows.
    fn adapt_bitrate(
        ctx: &mut StatusCtx,
        net: &PeerNetStats,
        loss_streak: &mut u32,
        pipeline: Option<&PipelineHandle>,
        max_kbps: u32,
    ) {
        let Some(handle) = pipeline else {
            return;
        };
        let Some(info) = ctx.info.as_ref() else {
            return;
        };
        let max_kbps = max_kbps.max(500);
        let min_kbps = 500.min(max_kbps);
        let current = info.bitrate_kbps.clamp(min_kbps, max_kbps);

        if let Some(lost) = net.remote_fraction_lost {
            if lost > 0.08 {
                *loss_streak = loss_streak.saturating_add(1);
            } else if lost < 0.02 {
                *loss_streak = 0;
            }
        }

        let mut target = current;
        if *loss_streak >= 2 {
            target = ((current as f64 * 0.75) as u32).max(min_kbps);
            *loss_streak = 0;
        } else if let Some(available) = net.available_outgoing_kbps {
            target = decide_bitrate_target(current, min_kbps, max_kbps, available);
        }

        if target != current {
            // The pipeline answers with `Started` once the encoder accepted
            // the new target; `ctx.info.bitrate_kbps` is updated there.
            handle.set_bitrate(target.saturating_mul(1000));
        }
    }

    /// Pure part of the adaptive bitrate policy: `available_kbps` is the ICE
    /// estimated outgoing capacity. Drops immediately on congestion, probes
    /// upward by at most ~12% per step and ignores small fluctuations.
    fn decide_bitrate_target(
        current: u32,
        min_kbps: u32,
        max_kbps: u32,
        available_kbps: u32,
    ) -> u32 {
        let desired = (((available_kbps as f64) * 0.85) as u32).clamp(min_kbps, max_kbps);
        if desired + current / 5 < current {
            desired
        } else if desired > current + current / 8 {
            (current + (current / 8).max(200))
                .min(desired)
                .min(max_kbps)
        } else {
            current
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn status_serializes_with_state_tag_and_camel_case_fields() {
            let status = StreamStatus::Streaming {
                paused: false,
                width: 1920,
                height: 1080,
                fps: 29.8,
                target_fps: 30,
                bitrate_kbps: 4200,
                target_bitrate_kbps: 6000,
                encoder: "NVIDIA H.264 Encoder MF".into(),
                hardware: true,
                frames: 120,
                dropped: 2,
                rtt_ms: Some(24),
                available_bitrate_kbps: Some(9000),
            };
            let value = serde_json::to_value(&status).unwrap();
            assert_eq!(value["state"], "streaming");
            assert_eq!(value["targetFps"], 30);
            assert_eq!(value["targetBitrateKbps"], 6000);
            assert_eq!(value["hardware"], true);
            assert_eq!(value["rttMs"], 24);
            assert_eq!(value["availableBitrateKbps"], 9000);
            assert_eq!(
                serde_json::to_value(StreamStatus::Idle).unwrap()["state"],
                "idle"
            );
            assert_eq!(
                serde_json::to_value(StreamStatus::Ready {
                    paused: true,
                    encoder: None,
                    hardware: None
                })
                .unwrap()["paused"],
                true
            );
        }

        #[test]
        fn publish_prefers_connecting_then_pipeline_error_then_session_states() {
            let (tx, rx) = watch::channel(StreamStatus::Idle);
            let mut ctx = StatusCtx::default();
            ctx.signaling_retry = Some((2, 2));
            publish(&tx, &ctx, false, false, 0);
            assert!(matches!(
                rx.borrow().clone(),
                StreamStatus::Connecting {
                    attempt: 2,
                    retry_in_secs: 2,
                    ..
                }
            ));

            ctx.signaling_retry = None;
            ctx.pipeline_error = Some("boom".into());
            publish(&tx, &ctx, true, true, 0);
            assert_eq!(
                rx.borrow().clone(),
                StreamStatus::Error {
                    message: "boom".into()
                }
            );

            ctx.pipeline_error = None;
            ctx.info = Some(StartedInfo {
                width: 1920,
                height: 1080,
                fps: 30,
                bitrate_kbps: 6000,
                encoder: "enc".into(),
                hardware: true,
            });
            publish(&tx, &ctx, false, false, 0);
            assert!(matches!(
                rx.borrow().clone(),
                StreamStatus::Ready {
                    paused: false,
                    hardware: Some(true),
                    ..
                }
            ));

            publish(&tx, &ctx, true, false, 0);
            assert!(matches!(
                rx.borrow().clone(),
                StreamStatus::Negotiating { .. }
            ));

            publish(&tx, &ctx, true, true, 42);
            let latest = rx.borrow().clone();
            match latest {
                StreamStatus::Streaming {
                    width,
                    frames,
                    encoder,
                    ..
                } => {
                    assert_eq!(width, 1920);
                    assert_eq!(frames, 42);
                    assert_eq!(encoder, "enc");
                }
                other => panic!("unexpected {other:?}"),
            }
            drop(tx);
        }

        #[test]
        fn adapt_bitrate_lowers_on_congestion_and_probes_up_gradually() {
            // Congestion: capacity 2000 kbps * 0.85 = 1700, far below 6000 → drop.
            assert_eq!(decide_bitrate_target(6000, 500, 6000, 2000), 1700);
            // Spare capacity: probe upward gradually instead of jumping to max.
            assert_eq!(decide_bitrate_target(2000, 500, 6000, 5000), 2250);
            // Healthy but close: inside the dead band, keep the current target.
            assert_eq!(decide_bitrate_target(2000, 500, 6000, 2100), 2000);
            // Never exceeds the resolution/fps based maximum or minimum.
            assert_eq!(decide_bitrate_target(6000, 500, 6000, 100_000), 6000);
            assert_eq!(decide_bitrate_target(6000, 500, 6000, 100), 500);
        }
    }
}

#[cfg(windows)]
pub use manager::{spawn_manager, StreamHandle, StreamStatus, CONTROL_LABEL};
