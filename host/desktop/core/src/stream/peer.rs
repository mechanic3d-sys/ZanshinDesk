//! One WebRTC peer connection that publishes the Windows screen as an H.264
//! track and accepts the viewer's `control` data channel for remote input.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RtpCodecKind,
};
use rtc::rtp_transceiver::PayloadType;
use serde_json::Value;
use tokio::sync::mpsc;
use webrtc::data_channel::DataChannel;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::peer_connection::{
    register_default_interceptors, MediaEngine, PeerConnection, PeerConnectionBuilder,
    PeerConnectionEventHandler, RTCConfigurationBuilder, RTCIceCandidateInit,
    RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription, RTCStatsReportEntry,
    Registry, StatsSelector,
};
use webrtc::rtp_transceiver::RtpSender;

pub use webrtc::peer_connection::RTCIceServer;

/// H.264 payload type offered to viewers. The actual payload type used for
/// sending is re-read from the negotiated sender parameters.
pub const H264_PAYLOAD_TYPE: u8 = 102;
pub const H264_FMTP: &str =
    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";

/// Events emitted by the WebRTC callbacks for the stream manager.
pub enum PeerEvent {
    Ice(RTCIceCandidateInit),
    ConnectionState(RTCPeerConnectionState),
    DataChannel(Arc<dyn DataChannel>),
}

struct PeerHandler {
    tx: mpsc::UnboundedSender<PeerEvent>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for PeerHandler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(candidate) = event.candidate.to_json() {
            let _ = self.tx.send(PeerEvent::Ice(candidate));
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let _ = self.tx.send(PeerEvent::ConnectionState(state));
    }

    async fn on_data_channel(&self, data_channel: Arc<dyn DataChannel>) {
        let _ = self.tx.send(PeerEvent::DataChannel(data_channel));
    }
}

/// Network health harvested from the WebRTC statistics report; used for the
/// viewer's status line and for adaptive bitrate control.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeerNetStats {
    pub rtt_ms: Option<u32>,
    pub available_outgoing_kbps: Option<u32>,
    /// RTCP-reported packet loss fraction (0.0..=1.0) for the video stream.
    pub remote_fraction_lost: Option<f64>,
}

pub struct PeerSession {
    pc: Box<dyn PeerConnection>,
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<dyn RtpSender>,
    ssrc: u32,
    answer_sdp: String,
}

impl PeerSession {
    /// Builds a fresh connection for a viewer offer and produces the SDP
    /// answer. ICE gathering starts immediately; trickled candidates arrive
    /// asynchronously through [`PeerEvent::Ice`] in `events`.
    pub async fn create(
        ice_servers: Vec<RTCIceServer>,
        offer_sdp: String,
        events: mpsc::UnboundedSender<PeerEvent>,
    ) -> Result<Self, String> {
        let mut media_engine = MediaEngine::default();
        let video_codec = RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec {
                mime_type: rtc::peer_connection::configuration::media_engine::MIME_TYPE_H264
                    .to_owned(),
                clock_rate: 90_000,
                channels: 0,
                sdp_fmtp_line: H264_FMTP.to_owned(),
                rtcp_feedback: vec![],
            },
            payload_type: H264_PAYLOAD_TYPE,
            ..Default::default()
        };
        media_engine
            .register_codec(video_codec.clone(), RtpCodecKind::Video)
            .map_err(|error| format!("не удалось зарегистрировать H.264: {error}"))?;
        let registry = register_default_interceptors(Registry::new(), &mut media_engine)
            .map_err(|error| format!("interceptors: {error}"))?;

        let config = RTCConfigurationBuilder::new()
            .with_ice_servers(ice_servers)
            .build();
        let handler = Arc::new(PeerHandler { tx: events });
        let pc = PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_media_engine(media_engine)
            .with_interceptor_registry(registry)
            .with_handler(handler)
            // Bind an ephemeral UDP port on all interfaces; host/srflx/relay
            // candidates are gathered from there (STUN/TURN via iceServers).
            .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
            .build()
            .await
            .map_err(|error| format!("WebRTC PeerConnection: {error}"))?;

        let ssrc = random_ssrc();
        let track = Arc::new(
            TrackLocalStaticSample::new(
                Instant::now(),
                MediaStreamTrack::new(
                    "zanshindesk-screen".to_string(),
                    "screen".to_string(),
                    "screen".to_string(),
                    RtpCodecKind::Video,
                    vec![RTCRtpEncodingParameters {
                        rtp_coding_parameters: RTCRtpCodingParameters {
                            ssrc: Some(ssrc),
                            ..Default::default()
                        },
                        codec: video_codec.rtp_codec.clone(),
                        ..Default::default()
                    }],
                ),
            )
            .map_err(|error| format!("TrackLocalStaticSample: {error}"))?,
        );
        let sender = pc
            .add_track(Arc::clone(&track) as Arc<dyn TrackLocal>)
            .await
            .map_err(|error| format!("add_track: {error}"))?;

        let offer = RTCSessionDescription::offer(offer_sdp)
            .map_err(|error| format!("некорректный SDP offer: {error}"))?;
        pc.set_remote_description(offer)
            .await
            .map_err(|error| format!("set_remote_description: {error}"))?;
        let answer = pc
            .create_answer(None)
            .await
            .map_err(|error| format!("create_answer: {error}"))?;
        pc.set_local_description(answer.clone())
            .await
            .map_err(|error| format!("set_local_description: {error}"))?;

        Ok(Self {
            pc: Box::new(pc),
            track,
            sender,
            ssrc,
            answer_sdp: answer.sdp,
        })
    }

    pub fn answer_sdp(&self) -> &str {
        &self.answer_sdp
    }

    pub async fn add_ice_candidate(&self, candidate: RTCIceCandidateInit) -> Result<(), String> {
        self.pc
            .add_ice_candidate(candidate)
            .await
            .map_err(|error| format!("add_ice_candidate: {error}"))
    }

    /// Payload type negotiated with the viewer for the H.264 sender. Only
    /// meaningful after the connection reaches `Connected`.
    pub async fn negotiated_payload_type(&self) -> Option<PayloadType> {
        let parameters = self.sender.get_parameters().await.ok()?;
        parameters
            .rtp_parameters
            .codecs
            .first()
            .map(|codec| codec.payload_type)
    }

    /// Writes one encoded H.264 access unit (Annex-B) into the RTP track.
    pub async fn write_sample(
        &self,
        payload_type: PayloadType,
        data: Bytes,
        duration: Duration,
    ) -> Result<(), String> {
        let sample = Sample {
            data,
            duration,
            ..Sample::new(Instant::now())
        };
        self.track
            .sample_writer(self.ssrc, payload_type)
            .write_sample(&sample)
            .await
            .map_err(|error| format!("write_sample: {error}"))
    }

    pub async fn net_stats(&self) -> PeerNetStats {
        let report = self.pc.get_stats(Instant::now(), StatsSelector::None).await;
        let mut stats = PeerNetStats::default();
        let mut best_available = 0.0_f64;
        let mut pair_rtt_ms: Option<u32> = None;
        for pair in report.candidate_pairs() {
            let available = pair.available_outgoing_bitrate;
            if available.is_finite() && available > best_available {
                best_available = available;
            }
            let rtt = pair.current_round_trip_time;
            if rtt.is_finite() && rtt > 0.0 {
                let rtt_ms = (rtt * 1000.0).round() as u32;
                pair_rtt_ms = Some(pair_rtt_ms.map_or(rtt_ms, |current| current.min(rtt_ms)));
            }
        }
        if best_available > 0.0 {
            stats.available_outgoing_kbps = Some((best_available / 1000.0).round() as u32);
        }
        for entry in report.iter() {
            if let RTCStatsReportEntry::RemoteInboundRtp(remote) = entry {
                if remote.fraction_lost.is_finite() && remote.fraction_lost >= 0.0 {
                    stats.remote_fraction_lost = Some(remote.fraction_lost);
                }
                let rtt = remote.round_trip_time;
                if rtt.is_finite() && rtt > 0.0 {
                    stats.rtt_ms = Some((rtt * 1000.0).round() as u32);
                }
            }
        }
        if stats.rtt_ms.is_none() {
            stats.rtt_ms = pair_rtt_ms;
        }
        stats
    }

    pub async fn close(self) {
        let _ = self.pc.close().await;
    }
}

/// Converts the backend's `iceServers` JSON array into WebRTC ICE servers.
pub fn ice_servers_from_json(value: &Value) -> Vec<RTCIceServer> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut servers = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let urls: Vec<String> = match object.get("urls") {
            Some(Value::String(url)) => vec![url.clone()],
            Some(Value::Array(list)) => list
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        if urls.is_empty() {
            continue;
        }
        let username = object
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let credential = object
            .get("credential")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        servers.push(RTCIceServer {
            urls,
            username,
            credential,
        });
    }
    servers
}

fn random_ssrc() -> u32 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0x5A4E_5348_4B4E);
    let mixed = (nanos ^ (nanos >> 32)) as u32;
    if mixed == 0 {
        1
    } else {
        mixed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_ice_servers_from_backend_json() {
        let value = json!([
            {"urls": ["stun:stun.l.google.com:19302", "stun:stun1.example.test:3478"]},
            {"urls": "turn:turn.example.test:3478?transport=udp", "username": "u", "credential": "p"},
            {"urls": []},
            {"username": "ignored"}
        ]);
        let servers = ice_servers_from_json(&value);
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].urls.len(), 2);
        assert_eq!(servers[0].username, "");
        assert_eq!(
            servers[1].urls,
            vec!["turn:turn.example.test:3478?transport=udp"]
        );
        assert_eq!(servers[1].username, "u");
        assert_eq!(servers[1].credential, "p");
        assert!(ice_servers_from_json(&json!({})).is_empty());
    }

    #[test]
    fn ssrc_is_never_zero() {
        assert_ne!(random_ssrc(), 0);
    }
}
