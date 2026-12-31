//! Capture → NV12 → hardware H.264 encoding pipeline.
//!
//! The pipeline runs on its own OS thread because both DXGI Desktop
//! Duplication and hardware Media Foundation MFTs are synchronous and use COM.
//! Encoded access units are pushed into a small bounded Tokio channel; when
//! the WebRTC sender falls behind, stale packets are dropped instead of
//! accumulating latency.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use tokio::sync::mpsc as tokio_mpsc;

use super::capture::DesktopCapture;
pub use super::encoder::EncodedPacket;
use super::encoder::{new_h264_encoder, recommended_bitrate, H264Encoder};
use super::nv12::bgra_to_nv12;

const OUTPUT_QUEUE: usize = 8;
const DEFAULT_FPS: u32 = 30;
/// Re-encode the last captured frame at least this often so a static desktop
/// still proves liveness to the decoder and lets us recover from packet loss.
const KEEPALIVE: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub fps: u32,
    pub prefer_hardware: bool,
    /// 0 = derive from resolution and fps.
    pub bitrate: u32,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            fps: DEFAULT_FPS,
            prefer_hardware: true,
            bitrate: 0,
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
        fps: f32,
        bitrate_kbps: u32,
        dropped: u64,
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
    /// New target bitrate in bits per second. Applied through the encoder's
    /// `ICodecAPI` when supported; otherwise the request is ignored.
    SetBitrate(u32),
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

fn run_pipeline(
    config: PipelineConfig,
    packet_tx: tokio_mpsc::Sender<EncodedPacket>,
    event_tx: tokio_mpsc::UnboundedSender<PipelineEvent>,
    control_rx: Receiver<PipelineControl>,
    stop: Arc<AtomicBool>,
    shared_paused: Arc<AtomicBool>,
) {
    let fps = config.fps.clamp(5, 120);
    let frame_interval = Duration::from_secs(1) / fps;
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
    let mut width = info.width & !1;
    let mut height = info.height & !1;
    let mut bitrate = if config.bitrate > 0 {
        config.bitrate
    } else {
        recommended_bitrate(width, height, fps)
    };
    let mut encoder = match new_h264_encoder(width, height, fps, bitrate, config.prefer_hardware) {
        Ok(encoder) => encoder,
        Err(error) => {
            let _ = event_tx.send(PipelineEvent::Error {
                message: format!("Не удалось запустить H.264-энкодер: {error}"),
            });
            return;
        }
    };
    emit_started(&event_tx, width, height, fps, bitrate, &encoder);

    let mut nv12: Vec<u8> = Vec::new();
    let mut last_nv12: Vec<u8> = Vec::new();
    let mut have_frame = false;
    let mut paused = false;
    let mut force_keyframe = false;
    let mut last_encode = Instant::now() - KEEPALIVE;
    let mut stat_window_start = Instant::now();
    let mut stat_frames = 0u32;
    let mut stat_bytes = 0usize;
    let mut dropped = 0u64;
    let started = Instant::now();
    let mut consecutive_encoder_errors = 0u32;

    while !stop.load(Ordering::Relaxed) {
        // Apply pending control messages.
        loop {
            match control_rx.try_recv() {
                Ok(PipelineControl::Pause(value)) => {
                    paused = value;
                    if !paused {
                        force_keyframe = true;
                    }
                }
                Ok(PipelineControl::RequestKeyframe) => {
                    let _ = encoder.request_keyframe();
                    force_keyframe = true;
                }
                Ok(PipelineControl::SetBitrate(bps)) => {
                    let bps = bps.clamp(300_000, 60_000_000);
                    if encoder.set_bitrate(bps) {
                        bitrate = bps;
                        emit_started(&event_tx, width, height, fps, bitrate, &encoder);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // Session dropped the handle; stop promptly.
                    return;
                }
            }
        }
        if paused != shared_paused.load(Ordering::Relaxed) {
            paused = shared_paused.load(Ordering::Relaxed);
            if !paused {
                force_keyframe = true;
            }
        }

        if paused {
            // Keep draining Desktop Duplication so queued frames do not
            // pile up, but do not convert or encode anything.
            match capture.next_frame(Duration::from_millis(15), |_, _, _, _| {}) {
                Ok(_) => {}
                Err(_) => {
                    // Rebuild lazily when resuming.
                    let _ = capture.rebuild();
                }
            }
            have_frame = false;
            continue;
        }

        // Wait for a frame. If the desktop is static, AcquireNextFrame times
        // out; we then either repeat the last frame (keepalive / keyframe) or
        // loop back and keep waiting.
        let now = Instant::now();
        let since_last = now.duration_since(last_encode);
        let timeout = if have_frame && since_last >= KEEPALIVE {
            Duration::from_millis(1)
        } else {
            let remaining = frame_interval.saturating_sub(since_last);
            remaining.clamp(Duration::from_millis(4), Duration::from_millis(40))
        };

        let mut captured = false;
        let capture_result = capture.next_frame(timeout, |bgra, pitch, src_w, src_h| {
            bgra_to_nv12(bgra, pitch, src_w, src_h, &mut nv12);
            captured = true;
        });
        match capture_result {
            Ok(true) if captured => {
                // Apply frame pacing: Desktop Duplication can deliver frames
                // at the monitor refresh rate (60/120/144 Hz). We encode at
                // most `fps`; waiting here lets DXGI coalesce intermediate
                // frames so we always pick up the newest one.
                let since = last_encode.elapsed();
                if since < frame_interval {
                    thread::sleep(frame_interval - since);
                }
                // A resolution change is detected by the capture error path;
                // here dimensions are stable and match the encoder.
                if force_keyframe {
                    let _ = encoder.request_keyframe();
                }
                let pts_hns = started.elapsed().as_nanos() as i64 / 100;
                let duration_hns = (10_000_000 / fps as i64).max(1);
                match encoder.encode_frame(&nv12, pts_hns, duration_hns) {
                    Ok(packets) => {
                        consecutive_encoder_errors = 0;
                        let mut encoded_any = false;
                        for packet in packets {
                            if packet.keyframe {
                                force_keyframe = false;
                            }
                            encoded_any = true;
                            stat_bytes += packet.data.len();
                            match packet_tx.try_send(packet) {
                                Ok(()) => {}
                                Err(tokio_mpsc::error::TrySendError::Full(dropped_packet)) => {
                                    if dropped_packet.keyframe {
                                        // Keyframes are rare and important;
                                        // keep the latest one if the queue
                                        // frees up within this burst.
                                        if let Ok(permit) = packet_tx.try_reserve() {
                                            permit.send(dropped_packet);
                                        } else {
                                            dropped += 1;
                                        }
                                    } else {
                                        dropped += 1;
                                    }
                                }
                                Err(_) => return,
                            }
                        }
                        if encoded_any {
                            stat_frames += 1;
                            last_encode = Instant::now();
                            // Keep the encoded frame for keepalive/keyframe
                            // repeats without copying the whole NV12 buffer.
                            std::mem::swap(&mut nv12, &mut last_nv12);
                            have_frame = true;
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
                            match new_h264_encoder(
                                width,
                                height,
                                fps,
                                bitrate,
                                config.prefer_hardware,
                            ) {
                                Ok(fresh) => {
                                    encoder = fresh;
                                    consecutive_encoder_errors = 0;
                                    force_keyframe = true;
                                    emit_started(&event_tx, width, height, fps, bitrate, &encoder);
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
            }
            Ok(true) => {
                // Frame delivered but the conversion closure did not run
                // (unexpected); treat as idle.
            }
            Ok(false) => {
                // No desktop change within the timeout.
                let since_last = last_encode.elapsed();
                if have_frame && (force_keyframe || since_last >= KEEPALIVE) {
                    if force_keyframe {
                        let _ = encoder.request_keyframe();
                    }
                    let pts_hns = started.elapsed().as_nanos() as i64 / 100;
                    let duration_hns = (10_000_000 / fps as i64).max(1);
                    match encoder.encode_frame(&last_nv12, pts_hns, duration_hns) {
                        Ok(packets) => {
                            consecutive_encoder_errors = 0;
                            let mut encoded_any = false;
                            for packet in packets {
                                if packet.keyframe {
                                    force_keyframe = false;
                                }
                                encoded_any = true;
                                stat_bytes += packet.data.len();
                                if packet_tx.try_send(packet).is_err() {
                                    dropped += 1;
                                }
                            }
                            if encoded_any {
                                stat_frames += 1;
                                last_encode = Instant::now();
                            }
                        }
                        Err(error) => {
                            consecutive_encoder_errors += 1;
                            let _ = event_tx.send(PipelineEvent::Warning {
                                message: format!("Ошибка энкодера: {error}"),
                            });
                            if consecutive_encoder_errors >= 3 {
                                drop(encoder);
                                match new_h264_encoder(
                                    width,
                                    height,
                                    fps,
                                    bitrate,
                                    config.prefer_hardware,
                                ) {
                                    Ok(fresh) => {
                                        encoder = fresh;
                                        consecutive_encoder_errors = 0;
                                        force_keyframe = true;
                                        emit_started(
                                            &event_tx, width, height, fps, bitrate, &encoder,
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
                }
            }
            Err(error) => {
                // Display mode change, UAC/lock screen or GPU reset: keep
                // retrying until the desktop is available again.
                let _ = event_tx.send(PipelineEvent::Warning {
                    message: "Захват экрана приостановлен (смена режима или блокировка). Восстанавливаем…".to_string(),
                });
                let mut rebuilt = false;
                while !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(120));
                    match capture.rebuild() {
                        Ok(()) => {
                            rebuilt = true;
                            break;
                        }
                        Err(_) => {
                            let _ = error;
                            continue;
                        }
                    }
                }
                if !rebuilt {
                    return;
                }
                let fresh_info = capture.info().clone();
                let fresh_w = fresh_info.width & !1;
                let fresh_h = fresh_info.height & !1;
                if fresh_w != width || fresh_h != height {
                    width = fresh_w;
                    height = fresh_h;
                    bitrate = if config.bitrate > 0 {
                        config.bitrate
                    } else {
                        recommended_bitrate(width, height, fps)
                    };
                }
                // Always recreate the encoder after a capture rebuild: the
                // mode change may have altered colour/range assumptions and a
                // fresh stream starts with an IDR + SPS/PPS.
                drop(encoder);
                match new_h264_encoder(width, height, fps, bitrate, config.prefer_hardware) {
                    Ok(fresh) => {
                        encoder = fresh;
                        force_keyframe = true;
                        consecutive_encoder_errors = 0;
                        // The previous encoder may have been dropped while
                        // the desktop was locked; start with a fresh frame.
                        have_frame = false;
                        emit_started(&event_tx, width, height, fps, bitrate, &encoder);
                    }
                    Err(fatal) => {
                        let _ = event_tx.send(PipelineEvent::Error {
                            message: format!("Энкодер остановлен после смены режима: {fatal}"),
                        });
                        return;
                    }
                }
            }
        }

        // Periodic stats for adaptive logic / Host UI.
        let window = stat_window_start.elapsed();
        if window >= Duration::from_secs(1) {
            let seconds = window.as_secs_f32().max(0.001);
            let _ = event_tx.send(PipelineEvent::Stats {
                fps: stat_frames as f32 / seconds,
                bitrate_kbps: ((stat_bytes as f32 * 8.0) / seconds / 1000.0) as u32,
                dropped,
            });
            stat_window_start = Instant::now();
            stat_frames = 0;
            stat_bytes = 0;
        }
    }
}

fn emit_started(
    event_tx: &tokio_mpsc::UnboundedSender<PipelineEvent>,
    width: u32,
    height: u32,
    _fps: u32,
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
