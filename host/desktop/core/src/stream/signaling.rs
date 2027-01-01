//! Host side of the streaming signaling protocol.
//!
//! The backend relays small JSON frames between the authenticated Host
//! (`GET /api/v1/host/stream/ws`) and one Android viewer. This module only
//! parses/serializes those frames; transport and WebRTC live elsewhere.
//!
//! Frames received by the Host:
//! - `{"type":"ready","computerId":"...","iceServers":[...]}` once after connect,
//! - `{"type":"viewer_joined","sessionId":"...","iceServers":[...]}`,
//! - `{"type":"signal","sessionId":"...","payload":{"type":"offer","sdp":"..."}}`,
//! - `{"type":"signal","sessionId":"...","payload":{"type":"ice","candidate":{...}}}`,
//! - `{"type":"peer_left","sessionId":"...","reason":"..."}`.
//!
//! Frames sent by the Host:
//! - `{"type":"signal","sessionId":"...","payload":{"type":"answer","sdp":"..."}}`,
//! - `{"type":"signal","sessionId":"...","payload":{"type":"ice","candidate":{...}}}`,
//! - `{"type":"signal","sessionId":"...","payload":{"type":"stream_state",...}}`.

use serde_json::{json, Value};
use webrtc::peer_connection::RTCIceCandidateInit;

#[derive(Debug, Clone, PartialEq)]
pub enum HostSignal {
    Ready {
        computer_id: String,
        ice_servers: Value,
    },
    ViewerJoined {
        session_id: String,
        ice_servers: Value,
    },
    PeerLeft {
        session_id: String,
        reason: Option<String>,
    },
    PeerSignal {
        session_id: String,
        payload: Value,
    },
    Error {
        code: String,
        message: String,
    },
    Unknown(String),
}

pub fn parse_host_signal(text: &str) -> HostSignal {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return HostSignal::Unknown("invalid_json".to_string());
    };
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let session_id = value
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ice_servers = value
        .get("iceServers")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    match kind.as_str() {
        "ready" => HostSignal::Ready {
            computer_id: value
                .get("computerId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            ice_servers,
        },
        "viewer_joined" => HostSignal::ViewerJoined {
            session_id,
            ice_servers,
        },
        "peer_left" => HostSignal::PeerLeft {
            session_id,
            reason: value
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        "signal" => match value.get("payload") {
            Some(payload) if !session_id.is_empty() && payload.is_object() => {
                HostSignal::PeerSignal {
                    session_id,
                    payload: payload.clone(),
                }
            }
            _ => HostSignal::Unknown("malformed_signal".to_string()),
        },
        "error" => HostSignal::Error {
            code: value
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            message: value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        other => HostSignal::Unknown(other.to_string()),
    }
}

/// Extracts the SDP from an `offer` payload.
pub fn offer_sdp(payload: &Value) -> Option<String> {
    if payload.get("type").and_then(Value::as_str) != Some("offer") {
        return None;
    }
    payload
        .get("sdp")
        .and_then(Value::as_str)
        .filter(|sdp| !sdp.is_empty() && sdp.len() <= 64 * 1024)
        .map(str::to_string)
}

/// Extracts a trickled remote ICE candidate from an `ice` payload.
pub fn remote_ice_candidate(payload: &Value) -> Option<RTCIceCandidateInit> {
    if payload.get("type").and_then(Value::as_str) != Some("ice") {
        return None;
    }
    let candidate = payload.get("candidate")?.clone();
    serde_json::from_value::<RTCIceCandidateInit>(candidate).ok()
}

pub fn answer_payload(sdp: &str) -> Value {
    json!({ "type": "answer", "sdp": sdp })
}

pub fn ice_payload(candidate: &RTCIceCandidateInit) -> Option<Value> {
    serde_json::to_value(candidate)
        .ok()
        .map(|candidate| json!({ "type": "ice", "candidate": candidate }))
}

/// Host → backend → viewer wrapper for any signaling payload.
pub fn host_signal_frame(session_id: &str, payload: Value) -> String {
    json!({
        "type": "signal",
        "sessionId": session_id,
        "payload": payload,
    })
    .to_string()
}

/// `stream_state` payload sent to the viewer on state transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamState {
    Starting,
    Streaming,
    Paused,
    Stopped,
}

impl StreamState {
    pub fn as_str(self) -> &'static str {
        match self {
            StreamState::Starting => "starting",
            StreamState::Streaming => "streaming",
            StreamState::Paused => "paused",
            StreamState::Stopped => "stopped",
        }
    }
}

pub fn stream_state_payload(state: StreamState, details: Option<&Value>) -> Value {
    let mut value = json!({
        "type": "stream_state",
        "state": state.as_str(),
    });
    if let (Some(map), Some(details)) = (value.as_object_mut(), details) {
        if let Some(extra) = details.as_object() {
            for (key, item) in extra {
                map.insert(key.clone(), item.clone());
            }
        }
    }
    value
}

/// Details attached to `stream_state` from pipeline information.
pub fn stream_details(
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    encoder: &str,
    hardware: bool,
) -> Value {
    json!({
        "width": width,
        "height": height,
        "fps": fps,
        "bitrate_kbps": bitrate_kbps,
        "encoder": encoder,
        "hardware": hardware,
    })
}

/// Periodic Host-side capture/encode metrics; sent alongside `stream_state`
/// without changing connection state.
pub fn stream_stats_payload(
    capture_fps: f32,
    encode_fps: f32,
    bitrate_kbps: u32,
    dropped: u64,
) -> Value {
    let capture = (capture_fps as f64 * 10.0).round() / 10.0;
    let encode = (encode_fps as f64 * 10.0).round() / 10.0;
    json!({
        "type": "stream_stats",
        "capture_fps": capture,
        "encode_fps": encode,
        "bitrate_kbps": bitrate_kbps,
        "dropped": dropped,
    })
}

pub fn error_payload(code: &str, message: &str) -> Value {
    json!({ "type": "error", "code": code, "message": message })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ready_and_viewer_joined() {
        let ready = parse_host_signal(
            r#"{"type":"ready","computerId":"c1","iceServers":[{"urls":["stun:stun.example.test:3478"]}]}"#,
        );
        match ready {
            HostSignal::Ready {
                computer_id,
                ice_servers,
            } => {
                assert_eq!(computer_id, "c1");
                assert_eq!(ice_servers[0]["urls"][0], "stun:stun.example.test:3478");
            }
            other => panic!("unexpected {other:?}"),
        }

        let joined =
            parse_host_signal(r#"{"type":"viewer_joined","sessionId":"s1","iceServers":[]}"#);
        assert_eq!(
            joined,
            HostSignal::ViewerJoined {
                session_id: "s1".into(),
                ice_servers: json!([]),
            }
        );
    }

    #[test]
    fn parses_peer_signal_offer_and_candidate() {
        let offer = json!({
            "type": "signal",
            "sessionId": "s1",
            "payload": {"type": "offer", "sdp": "v=0\r\n"},
        });
        let parsed = parse_host_signal(&offer.to_string());
        match &parsed {
            HostSignal::PeerSignal {
                session_id,
                payload,
            } => {
                assert_eq!(session_id, "s1");
                assert_eq!(offer_sdp(payload).as_deref(), Some("v=0\r\n"));
            }
            other => panic!("unexpected {other:?}"),
        }

        let ice = json!({
            "type": "signal",
            "sessionId": "s1",
            "payload": {
                "type": "ice",
                "candidate": {"candidate": "candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host", "sdpMid": "0", "sdpMLineIndex": 0}
            },
        });
        let parsed = parse_host_signal(&ice.to_string());
        match parsed {
            HostSignal::PeerSignal { payload, .. } => {
                let candidate = remote_ice_candidate(&payload).expect("candidate");
                assert!(candidate.candidate.starts_with("candidate:1"));
                assert_eq!(candidate.sdp_mid.as_deref(), Some("0"));
                assert_eq!(candidate.sdp_mline_index, Some(0));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn rejects_wrong_signal_types_and_builds_frames() {
        assert!(offer_sdp(&json!({"type": "answer", "sdp": "v=0"})).is_none());
        assert!(remote_ice_candidate(&json!({"type": "offer"})).is_none());

        let frame = json!({
            "type": "signal",
            "sessionId": "s1",
            "payload": {"type": "answer", "sdp": "v=0"},
        });
        assert_eq!(
            host_signal_frame("s1", answer_payload("v=0")),
            frame.to_string()
        );

        let payload = stream_state_payload(
            StreamState::Streaming,
            Some(&stream_details(1920, 1080, 30, 6000, "NVIDIA", true)),
        );
        assert_eq!(payload["type"], "stream_state");
        assert_eq!(payload["state"], "streaming");
        assert_eq!(payload["width"], 1920);
        assert_eq!(payload["bitrate_kbps"], 6000);
        assert_eq!(payload["hardware"], true);

        let stats = stream_stats_payload(59.94, 58.0, 6000, 2);
        assert_eq!(stats["type"], "stream_stats");
        assert_eq!(stats["capture_fps"], 59.9);
        assert_eq!(stats["encode_fps"], 58.0);
        assert_eq!(stats["dropped"], 2);
    }

    #[test]
    fn parses_peer_left_and_error() {
        assert_eq!(
            parse_host_signal(r#"{"type":"peer_left","sessionId":"s1","reason":"viewer_left"}"#),
            HostSignal::PeerLeft {
                session_id: "s1".into(),
                reason: Some("viewer_left".into()),
            }
        );
        assert_eq!(
            parse_host_signal(r#"{"type":"error","code":"session_mismatch","message":"bad"}"#),
            HostSignal::Error {
                code: "session_mismatch".into(),
                message: "bad".into(),
            }
        );
        assert!(matches!(
            parse_host_signal("not json"),
            HostSignal::Unknown(_)
        ));
    }
}
