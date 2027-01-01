//! Capture → NV12 → hardware H.264 encoding pipeline.
//!
//! The pipeline runs on its own OS thread because both DXGI Desktop
//! Duplication and hardware Media Foundation MFTs are synchronous and use COM.
//! Encoded access units are pushed into a small bounded Tokio channel; when
//! the WebRTC sender falls behind, stale packets are dropped instead of
//! accumulating latency.
//!
//! Frame pacing is deadline based: a frame is scheduled every `1/fps` from the
//! start of the previous encode, not from its completion. The earlier design
//! slept *after* encoding, which added encoder latency to every period and
//! capped 1080p at roughly 24–25 FPS on a 30 FPS target.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tokio::sync::mpsc as tokio_mpsc;

use super::capture::DesktopCapture;
pub use super::encoder::EncodedPacket;
use super::encoder::{auto_bitrate_bps, new_h264_encoder_for, H264Encoder};
use super::nv12::bgra_to_nv12_scaled;

const OUTPUT_QUEUE: usize = 2;
pub const DEFAULT_FPS: u32 = 60;
/// FPS values offered by the viewer. `0` in [StreamSettings] means Auto and
/// resolves to [DEFAULT_FPS]. Encoder fallback uses this ordered set.
const FPS_CANDIDATES: [u32; 5] = [120, 90, 60, 30, 15];
/// Re-encode the last captured frame at least this often so a static desktop
/// still proves liveness to the decoder and lets us recover from packet loss.
const KEEPALIVE: Duration = Duration::from_millis(1000);
const MAX_AUTO_BITRATE: u32 = 60_000_000;

/// Viewer-controlled stream settings. The values are sent over the control
/// data channel as a `settings` message and applied live by the pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamSettings {
    pub fps: u32,
    /// 0 = automatic (adaptive) bitrate, otherwise exact bits per second.
    pub bitrate_bps: u32,
    pub prefer_quality: bool,
    /// 0x0 = native desktop resolution. Otherwise the output is fitted into
    /// this box preserving the source aspect ratio (never upscaled).
    pub max_width: u32,
    pub max_height: u32,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            fps: DEFAULT_FPS,
            bitrate_bps: 0,
            prefer_quality: false,
            max_width: 0,
            max_height: 0,
        }
    }
}

impl StreamSettings {
    /// Resolved capture/encode target: Auto (`0`) uses 60 FPS.
    pub fn resolved_fps(self) -> u32 {
        if self.fps == 0 {
            DEFAULT_FPS
        } else {
            self.fps.clamp(15, 120)
        }
    }

    pub fn normalized(self) -> Self {
        let fps = if self.fps == 0 {
            0
        } else {
            self.fps.clamp(15, 120)
        };
        let bitrate_bps = if self.bitrate_bps == 0 {
            0
        } else {
            self.bitrate_bps.clamp(300_000, 60_000_000)
        };
        let (max_width, max_height) = if self.max_width >= 160 && self.max_height >= 160 {
            (
                (self.max_width & !1).min(7680),
                (self.max_height & !1).min(4320),
            )
        } else {
            (0, 0)
        };
        Self {
            fps,
            bitrate_bps,
            prefer_quality: self.prefer_quality,
            max_width,
            max_height,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub fps: u32,
    pub prefer_hardware: bool,
    /// 0 = derive from resolution and fps.
    pub bitrate: u32,
    pub prefer_quality: bool,
    pub max_width: u32,
    pub max_height: u32,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            fps: DEFAULT_FPS,
            prefer_hardware: true,
            bitrate: 0,
            prefer_quality: false,
            max_width: 0,
            max_height: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PipelineEvent {
    Started {
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        encoder: String,
        hardware: bool,
    },
    Stats {
        /// Encoded (submitted to encoder) frames per second.
        fps: f32,
        /// New desktop frames delivered by DXGI Desktop Duplication per second.
        capture_fps: f32,
        bitrate_kbps: u32,
        dropped: u64,
        metrics: serde_json::Value,
    },
    Warning {
        message: String,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineControl {
    Pause(bool),
    RequestKeyframe,
    /// New target bitrate in bits per second (adaptive bitrate decisions).
    /// Applied through the encoder's `ICodecAPI` when supported.
    SetBitrate(u32),
    /// Full reconfiguration requested by the viewer's settings sheet.
    Configure(StreamSettings),
}

pub struct PipelineHandle {
    control: Sender<PipelineControl>,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl PipelineHandle {
    pub fn pause(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        let _ = self.control.send(PipelineControl::Pause(paused));
    }

    pub fn request_keyframe(&self) {
        let _ = self.control.send(PipelineControl::RequestKeyframe);
    }

    pub fn set_bitrate(&self, bits_per_second: u32) {
        let _ = self
            .control
            .send(PipelineControl::SetBitrate(bits_per_second));
    }

    pub fn apply_settings(&self, settings: StreamSettings) {
        let _ = self
            .control
            .send(PipelineControl::Configure(settings.normalized()));
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.control.send(PipelineControl::Pause(false));
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for PipelineHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.control.send(PipelineControl::Pause(false));
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

pub struct Pipeline {
    pub handle: PipelineHandle,
    pub packets: tokio_mpsc::Receiver<EncodedPacket>,
    pub events: tokio_mpsc::UnboundedReceiver<PipelineEvent>,
}

pub fn spawn_pipeline(config: PipelineConfig) -> Pipeline {
    let (packet_tx, packet_rx) = tokio_mpsc::channel::<EncodedPacket>(OUTPUT_QUEUE);
    let (event_tx, event_rx) = tokio_mpsc::unbounded_channel::<PipelineEvent>();
    let (control_tx, control_rx) = mpsc::channel::<PipelineControl>();
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    let thread_paused = paused.clone();
    let join = thread::Builder::new()
        .name("zanshin-capture-encode".to_string())
        .spawn(move || {
            run_pipeline(
                config,
                packet_tx,
                event_tx,
                control_rx,
                thread_stop,
                thread_paused,
            );
        })
        .expect("spawn capture thread");
    Pipeline {
        handle: PipelineHandle {
            control: control_tx,
            stop,
            paused,
            join: Some(join),
        },
        packets: packet_rx,
        events: event_rx,
    }
}

fn interval_for_fps(fps: u32) -> Duration {
    Duration::from_nanos((1_000_000_000u64 / fps.max(1) as u64).max(1))
}

fn desired_bitrate(
    output_width: u32,
    output_height: u32,
    fps: u32,
    settings: &StreamSettings,
) -> u32 {
    if settings.bitrate_bps > 0 {
        settings.bitrate_bps.clamp(300_000, MAX_AUTO_BITRATE)
    } else {
        auto_bitrate_bps(output_width, output_height, fps, settings.prefer_quality)
    }
}

/// Fits the source resolution into an optional output bound while preserving
/// aspect ratio. Never upscales, always returns even dimensions ≥ 2.
pub fn fit_output_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let sw = (src_w & !1).max(2);
    let sh = (src_h & !1).max(2);
    if max_w < 2 || max_h < 2 {
        return (sw, sh);
    }
    let mw = max_w & !1;
    let mh = max_h & !1;
    if mw < 2 || mh < 2 || (sw <= mw && sh <= mh) {
        return (sw, sh);
    }
    let scale = (mw as f64 / sw as f64).min(mh as f64 / sh as f64);
    let w = (((sw as f64 * scale).round() as u32).max(2) & !1)
        .min(mw)
        .max(2);
    let h = (((sh as f64 * scale).round() as u32).max(2) & !1)
        .min(mh)
        .max(2);
    (w, h)
}

fn build_encoder(
    src_w: u32,
    src_h: u32,
    settings: &StreamSettings,
    prefer_hardware: bool,
) -> Result<(H264Encoder, u32, u32, u32, u32), String> {
    let settings = settings.normalized();
    let (output_width, output_height) =
        fit_output_dimensions(src_w, src_h, settings.max_width, settings.max_height);
    let requested_fps = settings.resolved_fps();
    let bitrate = desired_bitrate(output_width, output_height, requested_fps, &settings);
    let mut candidates = vec![requested_fps];
    let mut fallback: Vec<u32> = FPS_CANDIDATES
        .into_iter()
        .filter(|fps| *fps != requested_fps)
        .collect();
    fallback.sort_by_key(|fps| {
        (
            (*fps as i32 - requested_fps as i32).abs(),
            // Prefer the lower rate when two candidates are equally close.
            u8::from(*fps > requested_fps),
        )
    });
    candidates.extend(fallback);
    let mut last_error = String::new();
    for fps in candidates {
        let encoder = match new_h264_encoder_for(
            output_width,
            output_height,
            fps,
            bitrate,
            prefer_hardware,
            settings.prefer_quality,
        ) {
            Ok(encoder) => encoder,
            Err(error) => {
                last_error = error;
                continue;
            }
        };
        // The real achieved rate is what the viewer must see; if the requested
        // rate was unsupported, the encoder info carries the nearest fallback.
        return Ok((encoder, output_width, output_height, fps, bitrate));
    }
    Err(last_error)
}

fn snapshot_latest(
    capture: &mut DesktopCapture,
    output_width: u32,
    output_height: u32,
    out: &mut Vec<u8>,
) -> bool {
    let mut converted = false;
    capture.latest_frame(|bgra, pitch, src_w, src_h| {
        bgra_to_nv12_scaled(
            bgra,
            pitch,
            src_w,
            src_h,
            output_width as usize,
            output_height as usize,
            out,
        );
        converted = true;
    });
    converted
}

fn forward_packets(
    packets: Vec<EncodedPacket>,
    packet_tx: &tokio_mpsc::Sender<EncodedPacket>,
    stat_bytes: &mut usize,
    dropped: &mut u64,
    force_keyframe: &mut bool,
) -> Result<bool, ()> {
    let mut encoded_any = false;
    for packet in packets {
        if *force_keyframe && !packet.keyframe {
            *dropped += 1;
            continue;
        }
        let bytes = packet.data.len();
        match packet_tx.try_send(packet) {
            Ok(()) => {
                *force_keyframe = false;
                *stat_bytes += bytes;
                encoded_any = true;
            }
            Err(tokio_mpsc::error::TrySendError::Full(_)) => {
                // Invalidate the GOP. Never forward a dependent picture past a gap.
                *force_keyframe = true;
                *dropped += 1;
            }
            Err(tokio_mpsc::error::TrySendError::Closed(_)) => return Err(()),
        }
    }
    Ok(encoded_any)
}

fn run_pipeline(
    config: PipelineConfig,
    packet_tx: tokio_mpsc::Sender<EncodedPacket>,
    event_tx: tokio_mpsc::UnboundedSender<PipelineEvent>,
    control_rx: Receiver<PipelineControl>,
    stop: Arc<AtomicBool>,
    shared_paused: Arc<AtomicBool>,
) {
    let mut settings = StreamSettings {
        fps: config.fps,
        bitrate_bps: config.bitrate,
        prefer_quality: config.prefer_quality,
        max_width: config.max_width,
        max_height: config.max_height,
    }
    .normalized();
    let prefer_hardware = config.prefer_hardware;

    let mut capture = match DesktopCapture::new() {
        Ok(capture) => capture,
        Err(error) => {
            let _ = event_tx.send(PipelineEvent::Error {
                message: format!("Не удалось захватить экран: {error}"),
            });
            return;
        }
    };
    let info = capture.info().clone();
    let mut src_width = info.width;
    let mut src_height = info.height;
    let (mut encoder, mut output_width, mut output_height, mut fps, mut bitrate) =
        match build_encoder(src_width, src_height, &settings, prefer_hardware) {
            Ok(parts) => parts,
            Err(error) => {
                let _ = event_tx.send(PipelineEvent::Error {
                    message: format!("Не удалось запустить H.264-энкодер: {error}"),
                });
                return;
            }
        };
    let mut frame_interval = interval_for_fps(fps);
    emit_started(&event_tx, output_width, output_height, bitrate, &encoder);

    let mut nv12: Vec<u8> = Vec::new();
    let mut last_nv12: Vec<u8> = Vec::new();
    // The capture keeps the most recent desktop image in its staging texture,
    // so we can seed the pipeline even on a static desktop.
    let mut have_frame = snapshot_latest(&mut capture, output_width, output_height, &mut last_nv12);
    let mut paused = false;
    let mut force_keyframe = true;
    let mut resume_refresh = false;
    let mut next_due = Instant::now();
    let mut last_encoded: Option<Instant> = None;
    let mut stat_window_start = Instant::now();
    let mut stat_frames = 0u32;
    let mut stat_capture_frames = 0u32;
    let mut stat_bytes = 0usize;
    let mut dropped = 0u64;
    let started = Instant::now();
    let mut capture_ms = 0.0;
    let mut convert_ms = 0.0;
    let mut encode_ms = 0.0;
    let mut completed = 0u32;
    let mut submitted = std::collections::VecDeque::<(i64, Instant)>::new();
    macro_rules! deliver {
        ($items:expr) => {{
            let outputs = $items;
            for packet in &outputs {
                if let Some(idx) = submitted.iter().position(|(pts, _)| *pts == packet.pts_ms) {
                    let (_, time) = submitted.remove(idx).unwrap();
                    encode_ms += time.elapsed().as_secs_f64() * 1000.0;
                    completed += 1;
                }
            }
            stat_frames += outputs.len() as u32;
            forward_packets(
                outputs,
                &packet_tx,
                &mut stat_bytes,
                &mut dropped,
                &mut force_keyframe,
            )
            .is_ok()
        }};
    }
    let mut consecutive_encoder_errors = 0u32;

    while !stop.load(Ordering::Relaxed) {
        // Apply pending control messages.
        let mut pending_settings: Option<StreamSettings> = None;
        loop {
            match control_rx.try_recv() {
                Ok(PipelineControl::Pause(value)) => {
                    paused = value;
                    if !paused {
                        force_keyframe = true;
                        resume_refresh = true;
                        next_due = Instant::now();
                    }
                }
                Ok(PipelineControl::RequestKeyframe) => {
                    let _ = encoder.request_keyframe();
                    force_keyframe = true;
                    next_due = Instant::now();
                }
                Ok(PipelineControl::SetBitrate(bps)) => {
                    let bps = bps.clamp(300_000, MAX_AUTO_BITRATE);
                    if encoder.set_bitrate(bps) {
                        bitrate = bps;
                        emit_started(&event_tx, output_width, output_height, bitrate, &encoder);
                    }
                }
                Ok(PipelineControl::Configure(new_settings)) => {
                    let normalized = new_settings.normalized();
                    if normalized != settings {
                        let only_manual_bitrate = settings.bitrate_bps > 0
                            && normalized.bitrate_bps > 0
                            && normalized.fps == settings.fps
                            && normalized.prefer_quality == settings.prefer_quality
                            && normalized.max_width == settings.max_width
                            && normalized.max_height == settings.max_height;
                        if only_manual_bitrate && encoder.set_bitrate(normalized.bitrate_bps) {
                            // Manual bitrate changes apply immediately without a
                            // full encoder restart, so dragging the slider does
                            // not flash or drop the stream.
                            settings = normalized;
                            bitrate = normalized.bitrate_bps;
                            emit_started(&event_tx, output_width, output_height, bitrate, &encoder);
                        } else {
                            pending_settings = Some(normalized);
                        }
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // Session dropped the handle; stop promptly.
                    return;
                }
            }
        }
        if let Some(new_settings) = pending_settings {
            match build_encoder(src_width, src_height, &new_settings, prefer_hardware) {
                Ok((fresh, ow, oh, nfps, nb)) => {
                    encoder = fresh;
                    settings = new_settings;
                    output_width = ow;
                    output_height = oh;
                    fps = nfps;
                    bitrate = nb;
                    frame_interval = interval_for_fps(fps);
                    consecutive_encoder_errors = 0;
                    force_keyframe = true;
                    next_due = Instant::now();
                    have_frame =
                        snapshot_latest(&mut capture, output_width, output_height, &mut last_nv12);
                    emit_started(&event_tx, output_width, output_height, bitrate, &encoder);
                }
                Err(error) => {
                    let _ = event_tx.send(PipelineEvent::Warning {
                        message: format!("Не удалось применить настройки видео: {error}"),
                    });
                }
            }
        }

        if paused != shared_paused.load(Ordering::Relaxed) {
            paused = shared_paused.load(Ordering::Relaxed);
            if !paused {
                force_keyframe = true;
                resume_refresh = true;
                next_due = Instant::now();
            }
        }

        if paused {
            // Keep draining Desktop Duplication so queued frames do not pile
            // up. The latest image stays in staging and is snapshotted on
            // resume.
            match capture.next_frame(Duration::from_millis(15), |_, _, _, _| {}) {
                Ok(_) => {}
                Err(_) => {
                    let _ = capture.rebuild();
                }
            }
            resume_refresh = true;
            continue;
        }

        if resume_refresh {
            resume_refresh = false;
            let info = capture.info().clone();
            let src_changed = info.width != src_width || info.height != src_height;
            src_width = info.width;
            src_height = info.height;
            let (target_w, target_h) = fit_output_dimensions(
                src_width,
                src_height,
                settings.max_width,
                settings.max_height,
            );
            if src_changed || target_w != output_width || target_h != output_height {
                match build_encoder(src_width, src_height, &settings, prefer_hardware) {
                    Ok((fresh, ow, oh, nfps, nb)) => {
                        encoder = fresh;
                        output_width = ow;
                        output_height = oh;
                        fps = nfps;
                        bitrate = nb;
                        frame_interval = interval_for_fps(fps);
                        consecutive_encoder_errors = 0;
                        emit_started(&event_tx, output_width, output_height, bitrate, &encoder);
                    }
                    Err(error) => {
                        let _ = event_tx.send(PipelineEvent::Warning {
                            message: format!(
                                "Не удалось перезапустить энкодер после паузы: {error}"
                            ),
                        });
                    }
                }
            }
            force_keyframe = true;
            have_frame = snapshot_latest(&mut capture, output_width, output_height, &mut last_nv12);
            next_due = Instant::now();
        }

        match encoder.poll_output() {
            Ok(outputs) => {
                if !deliver!(outputs) {
                    return;
                }
            }
            Err(message) => {
                let _ = event_tx.send(PipelineEvent::Error { message });
                return;
            }
        }
        // Frame pacing: `next_due` is anchored to the start of the previous
        // encode, so encoder latency no longer stretches the frame period.
        let now = Instant::now();
        let keepalive_due = packet_tx.capacity() > 0
            && have_frame
            && last_encoded.map_or(true, |at| now.saturating_duration_since(at) >= KEEPALIVE);
        let keyframe_repeat =
            have_frame && force_keyframe && packet_tx.capacity() > 0 && now >= next_due;
        let must_repeat = keepalive_due || keyframe_repeat;
        let timeout = if must_repeat {
            Duration::ZERO
        } else {
            next_due
                .saturating_duration_since(now)
                .min(Duration::from_millis(40))
        };

        let target_w = output_width as usize;
        let target_h = output_height as usize;
        let mut captured = false;
        let before_capture = Instant::now();
        let mut captured_at = before_capture;
        let wait = if submitted.is_empty() {
            timeout
        } else {
            timeout.min(Duration::from_millis(2))
        };
        let capture_result = capture.next_frame(wait, |bgra, pitch, sw, sh| {
            captured_at = Instant::now();
            capture_ms += before_capture.elapsed().as_secs_f64() * 1000.0;
            bgra_to_nv12_scaled(bgra, pitch, sw, sh, target_w, target_h, &mut nv12);
            convert_ms += captured_at.elapsed().as_secs_f64() * 1000.0;
            captured = true;
        });

        let mut should_encode = false;
        let mut encode_last = false;
        match capture_result {
            Ok(true) if captured => {
                // If the desktop changed before the pacing deadline, hold the
                // newest frame until the deadline (unless an immediate repeat
                // was requested).
                let current = Instant::now();
                if !must_repeat && current < next_due {
                    thread::sleep(next_due - current);
                }
                should_encode = true;
                encode_last = false;
                stat_capture_frames += 1;
            }
            Ok(true) => {
                // Frame delivered but the conversion closure did not run
                // (unexpected); avoid a busy loop.
                let current = Instant::now();
                if current >= next_due {
                    next_due = current + frame_interval;
                }
            }
            Ok(false) => {
                // No desktop change within the timeout.
                let current = Instant::now();
                if must_repeat {
                    should_encode = true;
                    encode_last = true;
                } else if current >= next_due {
                    next_due = current + frame_interval;
                }
            }
            Err(_error) => {
                // Display mode change, UAC/lock screen or GPU reset: keep
                // retrying until the desktop is available again.
                let _ = event_tx.send(PipelineEvent::Warning {
                    message: "Захват экрана приостановлен (смена режима или блокировка). Восстанавливаем…".to_string(),
                });
                let mut rebuilt = false;
                while !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(120));
                    if capture.rebuild().is_ok() {
                        rebuilt = true;
                        break;
                    }
                }
                if !rebuilt {
                    return;
                }
                let fresh_info = capture.info().clone();
                src_width = fresh_info.width;
                src_height = fresh_info.height;
                match build_encoder(src_width, src_height, &settings, prefer_hardware) {
                    Ok((fresh, ow, oh, nfps, nb)) => {
                        encoder = fresh;
                        output_width = ow;
                        output_height = oh;
                        fps = nfps;
                        bitrate = nb;
                        frame_interval = interval_for_fps(fps);
                        consecutive_encoder_errors = 0;
                        force_keyframe = true;
                        have_frame = snapshot_latest(
                            &mut capture,
                            output_width,
                            output_height,
                            &mut last_nv12,
                        );
                        next_due = Instant::now();
                        emit_started(&event_tx, output_width, output_height, bitrate, &encoder);
                    }
                    Err(fatal) => {
                        let _ = event_tx.send(PipelineEvent::Error {
                            message: format!("Энкодер остановлен после смены режима: {fatal}"),
                        });
                        return;
                    }
                }
                continue;
            }
        }

        if should_encode && packet_tx.capacity() == 0 {
            // Skip raw frames before encoding, preserving all references.
            if !encode_last {
                std::mem::swap(&mut nv12, &mut last_nv12);
                have_frame = true;
            }
            dropped += 1;
            next_due = Instant::now() + frame_interval;
            last_encoded = None;
            std::thread::sleep(Duration::from_millis(2));
        } else if should_encode {
            if force_keyframe {
                let _ = encoder.request_keyframe();
            }
            let frame_start = Instant::now();
            let pts = if encode_last {
                frame_start
            } else {
                captured_at
            };
            let pts_hns = pts.duration_since(started).as_nanos() as i64 / 100;
            if submitted.len() >= 32 {
                submitted.pop_front();
            }
            submitted.push_back((pts_hns / 10_000, frame_start));
            let duration_hns = (10_000_000u64 / fps.max(1) as u64).max(1) as i64;
            let data: &[u8] = if encode_last { &last_nv12 } else { &nv12 };
            match encoder.encode_frame(data, pts_hns, duration_hns) {
                Ok(packets) => {
                    consecutive_encoder_errors = 0;
                    last_encoded = Some(Instant::now());
                    if !encode_last {
                        std::mem::swap(&mut nv12, &mut last_nv12);
                    }
                    have_frame = true;
                    if !deliver!(packets) {
                        return;
                    }
                }
                Err(error) => {
                    consecutive_encoder_errors += 1;
                    let _ = event_tx.send(PipelineEvent::Warning {
                        message: format!("Ошибка энкодера: {error}"),
                    });
                    if consecutive_encoder_errors >= 3 {
                        // Recreate the MFT once; if that fails, abort.
                        drop(encoder);
                        match build_encoder(src_width, src_height, &settings, prefer_hardware) {
                            Ok((fresh, ow, oh, nfps, nb)) => {
                                encoder = fresh;
                                output_width = ow;
                                output_height = oh;
                                fps = nfps;
                                bitrate = nb;
                                frame_interval = interval_for_fps(fps);
                                consecutive_encoder_errors = 0;
                                force_keyframe = true;
                                emit_started(
                                    &event_tx,
                                    output_width,
                                    output_height,
                                    bitrate,
                                    &encoder,
                                );
                            }
                            Err(fatal) => {
                                let _ = event_tx.send(PipelineEvent::Error {
                                    message: format!("Энкодер остановлен: {fatal}"),
                                });
                                return;
                            }
                        }
                    }
                }
            }
            // Anchor the next deadline to the start of this encode, not its
            // end. This is what allows a solid 30 or 60 FPS without encoder
            // latency accumulating into every frame period.
            next_due = frame_start + frame_interval;
        }

        // Periodic stats for adaptive logic / Host UI.
        let window = stat_window_start.elapsed();
        if window >= Duration::from_secs(1) {
            let seconds = window.as_secs_f32().max(0.001);
            let _ = event_tx.send(PipelineEvent::Stats {
                fps: stat_frames as f32 / seconds,
                capture_fps: stat_capture_frames as f32 / seconds,
                bitrate_kbps: ((stat_bytes as f32 * 8.0) / seconds / 1000.0) as u32,
                dropped,
                metrics: serde_json::json!({
                    "capture": (stat_capture_frames > 0).then(|| capture_ms / stat_capture_frames as f64),
                    "conversion": (stat_capture_frames > 0).then(|| convert_ms / stat_capture_frames as f64),
                    "encode": (completed > 0).then(|| encode_ms / completed as f64),
                    "queue": OUTPUT_QUEUE - packet_tx.capacity(),
                    "motion": 1,
                }),
            });
            capture_ms = 0.0;
            convert_ms = 0.0;
            encode_ms = 0.0;
            completed = 0;
            stat_window_start = Instant::now();
            stat_frames = 0;
            stat_capture_frames = 0;
            stat_bytes = 0;
        }
    }
}

fn emit_started(
    event_tx: &tokio_mpsc::UnboundedSender<PipelineEvent>,
    width: u32,
    height: u32,
    bitrate: u32,
    encoder: &H264Encoder,
) {
    let info = encoder.info();
    let _ = event_tx.send(PipelineEvent::Started {
        width,
        height,
        fps: info.fps.max(1),
        bitrate_kbps: bitrate / 1000,
        encoder: info.name.clone(),
        hardware: info.hardware,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_gap_requires_idr() {
        let (tx, mut rx) = tokio_mpsc::channel(1);
        let mut force = false;
        let mut dropped = 0;
        let mut bytes = 0;
        for (i, keyframe) in [true, false, false, true].into_iter().enumerate() {
            let frame = EncodedPacket {
                data: bytes::Bytes::new(),
                keyframe,
                pts_ms: i as i64,
            };
            forward_packets(vec![frame], &tx, &mut bytes, &mut dropped, &mut force).unwrap();
            if i == 1 {
                assert!(force);
                rx.try_recv().unwrap();
            }
        }
        assert_eq!(dropped, 2);
        assert_eq!(rx.try_recv().unwrap().pts_ms, 3);
        assert!(!force);
    }

    #[test]
    fn fit_dimensions_preserves_aspect_and_never_upscales() {
        assert_eq!(fit_output_dimensions(1920, 1080, 0, 0), (1920, 1080));
        assert_eq!(fit_output_dimensions(1920, 1080, 1920, 1080), (1920, 1080));
        assert_eq!(fit_output_dimensions(1920, 1080, 1280, 720), (1280, 720));
        assert_eq!(fit_output_dimensions(1920, 1200, 1920, 1080), (1728, 1080));
        assert_eq!(fit_output_dimensions(2560, 1440, 1920, 1080), (1920, 1080));
        assert_eq!(fit_output_dimensions(1280, 720, 1920, 1080), (1280, 720));
        assert_eq!(fit_output_dimensions(1366, 768, 1280, 720), (1280, 720));
        let (w, h) = fit_output_dimensions(1921, 1081, 1920, 1080);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        let (w, h) = fit_output_dimensions(3840, 2160, 1920, 1080);
        assert_eq!((w, h), (1920, 1080));
    }

    #[test]
    fn settings_normalization_clamps_invalid_values() {
        let normalized = StreamSettings {
            fps: 500,
            bitrate_bps: 1,
            prefer_quality: true,
            max_width: 1919,
            max_height: 1079,
        }
        .normalized();
        assert_eq!(normalized.fps, 120);
        assert_eq!(normalized.bitrate_bps, 300_000);
        assert_eq!(normalized.max_width, 1918);
        assert_eq!(normalized.max_height, 1078);
        assert!(normalized.prefer_quality);

        let native = StreamSettings {
            fps: 0,
            bitrate_bps: 0,
            prefer_quality: false,
            max_width: 640,
            max_height: 0,
        }
        .normalized();
        // fps == 0 is the Auto mode and resolves to a safe 60 FPS target.
        assert_eq!(native.fps, 0);
        assert_eq!(native.resolved_fps(), 60);
        assert_eq!(native.bitrate_bps, 0);
        assert_eq!((native.max_width, native.max_height), (0, 0));

        assert_eq!(
            StreamSettings {
                fps: 90,
                ..StreamSettings::default()
            }
            .normalized()
            .fps,
            90
        );
        assert_eq!(
            StreamSettings {
                fps: 120,
                ..StreamSettings::default()
            }
            .resolved_fps(),
            120
        );
    }

    #[test]
    fn desired_bitrate_manual_overrides_auto_and_quality_raises_auto_target() {
        let manual = StreamSettings {
            bitrate_bps: 7_000_000,
            ..StreamSettings::default()
        };
        assert_eq!(desired_bitrate(1920, 1080, 60, &manual), 7_000_000);

        let latency = StreamSettings::default();
        let quality = StreamSettings {
            prefer_quality: true,
            ..StreamSettings::default()
        };
        let latency_bps = desired_bitrate(1920, 1080, 60, &latency);
        let quality_bps = desired_bitrate(1920, 1080, 60, &quality);
        assert!(quality_bps > latency_bps);
        assert_eq!(latency_bps, auto_bitrate_bps(1920, 1080, 60, false));
        assert_eq!(quality_bps, auto_bitrate_bps(1920, 1080, 60, true));
    }

    #[test]
    fn frame_interval_matches_fps_budget() {
        assert_eq!(interval_for_fps(60), Duration::from_nanos(16_666_666));
        assert_eq!(interval_for_fps(30), Duration::from_nanos(33_333_333));
    }
}
