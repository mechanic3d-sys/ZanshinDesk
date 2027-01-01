//! Remote input injection for Windows.
//!
//! The Android viewer sends small JSON messages over the encrypted WebRTC
//! `control` data channel of its own authorized session. The Host never
//! accepts control from anywhere else. Coordinates are normalized (`0.0..=1.0`)
//! against the captured primary display so the viewer can map touches to the
//! aspect-fit video rectangle without knowing the desktop resolution.
//!
//! Protocol:
//! - `{"type":"mouse_move","x":0.5,"y":0.25}`
//! - `{"type":"mouse_move_relative","dx":0.01,"dy":-0.02}` (touchpad-style deltas)
//! - `{"type":"mouse_button","button":"left"|"right"|"middle","action":"down"|"up"|"tap","x":...,"y":...}`
//!   (`x`/`y` are optional and move the cursor before the button event)
//! - `{"type":"mouse_wheel","delta":1.0}` (notches, positive scrolls up)
//! - `{"type":"key","vk":13,"action":"down"|"up"|"tap"}` (Windows virtual-key code)
//! - `{"type":"text","text":"Привет"}` (Unicode text input)
//! - `{"type":"ping","t":123}` (liveness probe, no input is injected)
//! - `{"type":"settings","fps":60,"bitrate_kbps":0,"max_width":1920,"max_height":1080,"prefer_quality":false}`
//!   (viewer stream settings; parsed separately with [`parse_stream_settings`])

use serde_json::Value;

use super::pipeline::StreamSettings;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
};

const MAX_TEXT_UNITS: usize = 512;
const MAX_WHEEL_NOTCHES: f64 = 60.0;
/// Relative deltas are normalized to one primary-screen width/height and
/// stored as 1/10000 units so parsing stays integer-comparable and lossless.
const RELATIVE_UNITS_PER_SCREEN: f64 = 10_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonAction {
    Down,
    Up,
    Tap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Validated control event, decoupled from `SendInput` so parsing can be
/// unit-tested without injecting real input into the developer's desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlEvent {
    MouseMove {
        x: i32,
        y: i32,
    },
    MouseMoveRelative {
        dx: i32,
        dy: i32,
    },
    MouseButton {
        button: MouseButton,
        action: ButtonAction,
        point: Option<(i32, i32)>,
    },
    Wheel {
        /// Windows `mouseData` units (120 per notch, positive = up).
        delta: i32,
    },
    Key {
        vk: u16,
        action: ButtonAction,
    },
    Text {
        utf16: Vec<u16>,
    },
    Ping,
}

/// Parses one control message into an event; `None` means unsupported or
/// malformed message and nothing should be injected.
pub fn parse_control_event(value: &Value) -> Option<ControlEvent> {
    let kind = value.get("type")?.as_str()?;
    match kind {
        "mouse_move" => {
            let (x, y) = normalized_point(value)?;
            Some(ControlEvent::MouseMove { x, y })
        }
        "mouse_move_relative" => {
            let dx = relative_delta(value.get("dx")?.as_f64()?);
            let dy = relative_delta(value.get("dy")?.as_f64()?);
            Some(ControlEvent::MouseMoveRelative { dx, dy })
        }
        "mouse_button" => {
            let button = parse_button(value.get("button")?.as_str()?)?;
            let action = value
                .get("action")
                .and_then(Value::as_str)
                .and_then(parse_action)
                .unwrap_or(ButtonAction::Tap);
            Some(ControlEvent::MouseButton {
                button,
                action,
                point: normalized_point(value),
            })
        }
        "mouse_wheel" => {
            let notches = value
                .get("delta")
                .and_then(Value::as_f64)
                .filter(|delta| delta.is_finite())
                .unwrap_or(0.0);
            Some(ControlEvent::Wheel {
                delta: wheel_delta(notches),
            })
        }
        "key" => {
            let vk = value.get("vk")?.as_u64()?;
            if !(1..=254).contains(&vk) {
                return None;
            }
            let action = value
                .get("action")
                .and_then(Value::as_str)
                .and_then(parse_action)
                .unwrap_or(ButtonAction::Tap);
            Some(ControlEvent::Key {
                vk: vk as u16,
                action,
            })
        }
        "text" => {
            let text = value.get("text")?.as_str()?;
            let utf16 = text.encode_utf16().take(MAX_TEXT_UNITS).collect();
            Some(ControlEvent::Text { utf16 })
        }
        "ping" => Some(ControlEvent::Ping),
        _ => None,
    }
}

/// Parses a viewer `settings` message into normalized stream parameters.
/// Returns `None` for every non-settings message so the caller can route it to
/// the input injector instead.
pub fn parse_stream_settings(value: &Value) -> Option<StreamSettings> {
    if value.get("type")?.as_str()? != "settings" {
        return None;
    }
    let fps = value
        .get("fps")
        .and_then(Value::as_u64)
        .unwrap_or(60)
        .clamp(15, 120) as u32;
    let bitrate_kbps = value
        .get("bitrate_kbps")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(60_000) as u32;
    let max_width = value
        .get("max_width")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(7680) as u32;
    let max_height = value
        .get("max_height")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(4320) as u32;
    let prefer_quality = value
        .get("prefer_quality")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(
        StreamSettings {
            fps,
            bitrate_bps: bitrate_kbps.saturating_mul(1000),
            prefer_quality,
            max_width,
            max_height,
        }
        .normalized(),
    )
}

/// Handles one JSON control message. Returns `true` when the message was
/// recognized (and, except for `ping`, injected).
pub fn handle_control_message(value: &Value) -> bool {
    match parse_control_event(value) {
        Some(event) => {
            execute_event(event);
            true
        }
        None => false,
    }
}

fn execute_event(event: ControlEvent) {
    match event {
        ControlEvent::MouseMove { x, y } => {
            send_mouse_absolute(MOUSEEVENTF_MOVE, x, y);
        }
        ControlEvent::MouseMoveRelative { dx, dy } => {
            send_mouse_relative(dx, dy);
        }
        ControlEvent::MouseButton {
            button,
            action,
            point,
        } => {
            if let Some((x, y)) = point {
                send_mouse_absolute(MOUSEEVENTF_MOVE, x, y);
            }
            let (down, up) = match button {
                MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            };
            match action {
                ButtonAction::Down => {
                    send_mouse(&[mouse_input(down, 0, 0, 0)]);
                }
                ButtonAction::Up => {
                    send_mouse(&[mouse_input(up, 0, 0, 0)]);
                }
                ButtonAction::Tap => {
                    send_mouse(&[mouse_input(down, 0, 0, 0), mouse_input(up, 0, 0, 0)]);
                }
            }
        }
        ControlEvent::Wheel { delta } => {
            if delta != 0 {
                send_mouse(&[mouse_input(MOUSEEVENTF_WHEEL, 0, 0, delta as u32)]);
            }
        }
        ControlEvent::Key { vk, action } => match action {
            ButtonAction::Down => {
                send_key(vk, false);
            }
            ButtonAction::Up => {
                send_key(vk, true);
            }
            ButtonAction::Tap => {
                send_key(vk, false);
                send_key(vk, true);
            }
        },
        ControlEvent::Text { utf16 } => {
            let mut events = Vec::with_capacity(utf16.len() * 2);
            for unit in utf16 {
                events.push(unicode_input(unit, false));
                events.push(unicode_input(unit, true));
            }
            send_inputs(&events);
        }
        ControlEvent::Ping => {}
    }
}

fn parse_button(raw: &str) -> Option<MouseButton> {
    match raw {
        "left" => Some(MouseButton::Left),
        "right" => Some(MouseButton::Right),
        "middle" => Some(MouseButton::Middle),
        _ => None,
    }
}

fn parse_action(raw: &str) -> Option<ButtonAction> {
    match raw {
        "down" => Some(ButtonAction::Down),
        "up" => Some(ButtonAction::Up),
        "tap" => Some(ButtonAction::Tap),
        _ => None,
    }
}

/// Normalized coordinate (`0.0..=1.0`) → Windows absolute mouse coordinate
/// (`0..=65535`) over the primary monitor, which is what Desktop Duplication
/// captures.
pub fn absolute_coord(normalized: f64) -> i32 {
    let clamped = if normalized.is_finite() {
        normalized.clamp(0.0, 1.0)
    } else {
        0.0
    };
    (clamped * 65535.0).round() as i32
}

/// Converts a normalized relative cursor delta into 1/10000-screen units.
pub fn relative_delta(normalized: f64) -> i32 {
    if !normalized.is_finite() {
        return 0;
    }
    (normalized.clamp(-1.0, 1.0) * RELATIVE_UNITS_PER_SCREEN).round() as i32
}

/// Converts wheel notches to Windows `mouseData` units (120 per notch).
pub fn wheel_delta(notches: f64) -> i32 {
    if !notches.is_finite() {
        return 0;
    }
    (notches.clamp(-MAX_WHEEL_NOTCHES, MAX_WHEEL_NOTCHES) * 120.0).round() as i32
}

fn normalized_point(value: &Value) -> Option<(i32, i32)> {
    let x = value.get("x")?.as_f64()?;
    let y = value.get("y")?.as_f64()?;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some((absolute_coord(x), absolute_coord(y)))
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, mouse_data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_mouse_absolute(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32) {
    send_mouse(&[mouse_input(flags | MOUSEEVENTF_ABSOLUTE, dx, dy, 0)]);
}

/// Moves the cursor by a screen-relative delta from its real current position.
/// Absolute injection keeps the touchpad travel 1:1 with desktop pixels instead
/// of inheriting Windows pointer acceleration, and keeps edges/clamping exact.
fn send_mouse_relative(dx_units: i32, dy_units: i32) {
    if dx_units == 0 && dy_units == 0 {
        return;
    }
    let width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if width <= 1 || height <= 1 {
        return;
    }
    let mut cursor = POINT::default();
    if unsafe { GetCursorPos(&mut cursor) }.is_err() {
        return;
    }
    let nx = (cursor.x as f64 + dx_units as f64 * width as f64 / RELATIVE_UNITS_PER_SCREEN)
        / (width - 1) as f64;
    let ny = (cursor.y as f64 + dy_units as f64 * height as f64 / RELATIVE_UNITS_PER_SCREEN)
        / (height - 1) as f64;
    send_mouse_absolute(MOUSEEVENTF_MOVE, absolute_coord(nx), absolute_coord(ny));
}

fn send_mouse(events: &[INPUT]) {
    send_inputs(events);
}

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_key(vk: u16, up: bool) {
    let flags = if up {
        KEYEVENTF_KEYUP
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    send_inputs(&[key_input(vk, 0, flags)]);
}

fn unicode_input(unit: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    key_input(0, unit, flags)
}

fn send_inputs(events: &[INPUT]) -> bool {
    if events.is_empty() {
        return true;
    }
    let sent = unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) };
    sent as usize == events.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn absolute_coordinates_cover_the_primary_display() {
        assert_eq!(absolute_coord(-1.0), 0);
        assert_eq!(absolute_coord(0.0), 0);
        assert_eq!(absolute_coord(0.5), 32768);
        assert_eq!(absolute_coord(1.0), 65535);
        assert_eq!(absolute_coord(2.5), 65535);
        assert_eq!(absolute_coord(f64::NAN), 0);
    }

    #[test]
    fn relative_cursor_delta_uses_integer_screen_units() {
        assert_eq!(relative_delta(0.0), 0);
        assert_eq!(relative_delta(0.25), 2500);
        assert_eq!(relative_delta(-0.5), -5000);
        assert_eq!(relative_delta(100.0), 10_000);
        assert_eq!(relative_delta(-100.0), -10_000);
        assert_eq!(relative_delta(f64::NAN), 0);
    }

    #[test]
    fn wheel_notches_map_to_windows_delta() {
        assert_eq!(wheel_delta(1.0), 120);
        assert_eq!(wheel_delta(-1.0), -120);
        assert_eq!(wheel_delta(0.5), 60);
        assert_eq!(wheel_delta(1000.0), 7200);
        assert_eq!(wheel_delta(f64::NAN), 0);
    }

    #[test]
    fn parses_mouse_and_keyboard_events() {
        assert_eq!(
            parse_control_event(&json!({"type": "mouse_move", "x": 0.25, "y": 0.5})),
            Some(ControlEvent::MouseMove {
                x: absolute_coord(0.25),
                y: absolute_coord(0.5)
            })
        );
        assert_eq!(
            parse_control_event(&json!({"type": "mouse_move_relative", "dx": 0.25, "dy": -0.5})),
            Some(ControlEvent::MouseMoveRelative {
                dx: 2500,
                dy: -5000
            })
        );
        assert_eq!(
            parse_control_event(&json!({
                "type": "mouse_button", "button": "right", "action": "up", "x": 1.0, "y": 0.0
            })),
            Some(ControlEvent::MouseButton {
                button: MouseButton::Right,
                action: ButtonAction::Up,
                point: Some((65535, 0)),
            })
        );
        assert_eq!(
            parse_control_event(&json!({"type": "mouse_button", "button": "left"})),
            Some(ControlEvent::MouseButton {
                button: MouseButton::Left,
                action: ButtonAction::Tap,
                point: None,
            })
        );
        assert_eq!(
            parse_control_event(&json!({"type": "mouse_wheel", "delta": -2})),
            Some(ControlEvent::Wheel { delta: -240 })
        );
        assert_eq!(
            parse_control_event(&json!({"type": "key", "vk": 13, "action": "tap"})),
            Some(ControlEvent::Key {
                vk: 13,
                action: ButtonAction::Tap
            })
        );
        assert_eq!(
            parse_control_event(&json!({"type": "text", "text": "AЯ"})),
            Some(ControlEvent::Text {
                utf16: vec![0x41, 0x042F]
            })
        );
        assert_eq!(
            parse_control_event(&json!({"type": "ping", "t": 1})),
            Some(ControlEvent::Ping)
        );
    }

    #[test]
    fn rejects_malformed_and_unknown_messages_without_injecting() {
        assert_eq!(parse_control_event(&json!({"type": "rm -rf"})), None);
        assert_eq!(parse_control_event(&json!({})), None);
        assert_eq!(parse_control_event(&json!({"type": "key", "vk": 0})), None);
        assert_eq!(
            parse_control_event(&json!({"type": "key", "vk": 300})),
            None
        );
        assert_eq!(
            parse_control_event(&json!({"type": "mouse_button", "button": "side"})),
            None
        );
        assert_eq!(
            parse_control_event(&json!({"type": "mouse_move", "x": "left", "y": 0.5})),
            None
        );
        assert_eq!(
            parse_control_event(&json!({"type": "mouse_move_relative", "dx": 0.1})),
            None
        );
        assert_eq!(parse_control_event(&json!({"type": "text"})), None);
        // `ping` is recognized and injects nothing.
        assert!(handle_control_message(&json!({"type": "ping", "t": 1})));
        assert!(!handle_control_message(&json!({"type": "unknown"})));
    }

    #[test]
    fn parses_and_normalizes_viewer_stream_settings() {
        assert_eq!(
            parse_stream_settings(&json!({
                "type": "settings",
                "fps": 60,
                "bitrate_kbps": 8000,
                "max_width": 1920,
                "max_height": 1080,
                "prefer_quality": true
            })),
            Some(StreamSettings {
                fps: 60,
                bitrate_bps: 8_000_000,
                prefer_quality: true,
                max_width: 1920,
                max_height: 1080,
            })
        );
        assert_eq!(
            parse_stream_settings(&json!({"type": "settings", "fps": 999, "bitrate_kbps": 0})),
            Some(StreamSettings {
                fps: 120,
                bitrate_bps: 0,
                prefer_quality: false,
                max_width: 0,
                max_height: 0,
            })
        );
        // Resolution is either a complete even box or native.
        assert_eq!(
            parse_stream_settings(&json!({
                "type": "settings", "max_width": 1281, "max_height": 721
            }))
            .unwrap()
            .max_width,
            1280
        );
        assert_eq!(
            parse_stream_settings(&json!({
                "type": "settings", "max_width": 1280, "max_height": 0
            }))
            .unwrap()
            .max_width,
            0
        );
        assert!(
            parse_stream_settings(&json!({"type": "mouse_move", "x": 0.1, "y": 0.2})).is_none()
        );
        assert!(parse_stream_settings(&json!({})).is_none());
    }
}

/// Only reliable messages may cross a button/key boundary. Relative motion
/// carries cumulative travel so a lost datagram need not be retransmitted.
#[derive(Default)]
pub(super) struct InputSession {
    epoch: u64,
    seq: u64,
    travel: (f64, f64),
    future: Option<Value>,
    keys: Vec<u16>,
    buttons: Vec<MouseButton>,
}

impl InputSession {
    fn move_to(&mut self, value: &Value) {
        let (Some(x), Some(y)) = (value["travelX"].as_f64(), value["travelY"].as_f64()) else {
            return;
        };
        let dx = relative_delta(x - self.travel.0);
        let dy = relative_delta(y - self.travel.1);
        self.travel = (x, y);
        if dx != 0 || dy != 0 {
            execute_event(ControlEvent::MouseMoveRelative { dx, dy });
        }
    }

    pub fn motion(&mut self, value: &Value) {
        if value["type"] != "mouse_move_relative" {
            return;
        }
        let (Some(epoch), Some(seq)) = (value["epoch"].as_u64(), value["seq"].as_u64()) else {
            return;
        };
        if seq <= self.seq || epoch < self.epoch {
            return;
        }
        if epoch > self.epoch {
            if self
                .future
                .as_ref()
                .and_then(|v| v["seq"].as_u64())
                .unwrap_or(0)
                < seq
            {
                self.future = Some(value.clone());
            }
            return;
        }
        self.seq = seq;
        self.move_to(value);
    }

    pub fn reliable(&mut self, value: &Value) {
        if value["type"] == "mouse_move_relative" && value.get("seq").is_some() {
            self.motion(value);
            return;
        }
        let Some(event) = parse_control_event(value) else {
            return;
        };
        if let Some(epoch) = value["epoch"].as_u64() {
            self.move_to(value);
            self.epoch = epoch;
            self.seq = value["seq"].as_u64().unwrap_or(self.seq);
        }
        match &event {
            ControlEvent::Key { vk, action } => {
                self.keys.retain(|k| k != vk);
                if *action == ButtonAction::Down {
                    self.keys.push(*vk);
                }
            }
            ControlEvent::MouseButton { button, action, .. } => {
                self.buttons.retain(|b| b != button);
                if *action == ButtonAction::Down {
                    self.buttons.push(*button);
                }
            }
            _ => {}
        }
        execute_event(event);
        if let Some(next) = self.future.take() {
            self.motion(&next);
        }
    }

    pub fn release(&mut self) {
        for vk in self.keys.drain(..) {
            execute_event(ControlEvent::Key {
                vk,
                action: ButtonAction::Up,
            });
        }
        for button in self.buttons.drain(..) {
            execute_event(ControlEvent::MouseButton {
                button,
                action: ButtonAction::Up,
                point: None,
            });
        }
        self.future = None;
    }
}

impl Drop for InputSession {
    fn drop(&mut self) {
        self.release();
    }
}
