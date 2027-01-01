//! Media Foundation H.264 encoder wrapper.
//!
//! Hardware encoder MFTs (including the NVIDIA NVENC MFT exposed by the
//! Windows driver) are preferred; when none can be initialised the Microsoft
//! software H.264 encoder is used as a fallback. The encoder accepts NV12
//! frames and returns Annex-B H.264 access units ready for WebRTC packetization
//! (every keyframe is prefixed with the cached SPS/PPS).

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr;
use std::slice;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bytes::Bytes;
use windows::core::Interface;
use windows::Win32::Media::MediaFoundation::{
    eAVEncH264VProfile_Base, CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncVideoForceKeyFrame, ICodecAPI, IMFActivate, IMFAttributes, IMFMediaBuffer,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, MEError,
    METransformDrainComplete, METransformHaveOutput, METransformNeedInput, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFStartup,
    MFT_FRIENDLY_NAME_Attribute, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFVideoTransferMatrix_BT709, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
    MF_EVENT_FLAG_NO_WAIT, MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MAX_KEYFRAME_SPACING, MF_MT_MPEG2_PROFILE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_YUV_MATRIX,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

pub type EncoderResult<T> = Result<T, String>;

/// One encoded H.264 access unit in Annex-B format.
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub data: Bytes,
    pub keyframe: bool,
    pub pts_ms: i64,
}

#[derive(Debug, Clone)]
pub struct EncoderInfo {
    pub name: String,
    pub hardware: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub profile: &'static str,
}

fn ensure_mf() -> EncoderResult<()> {
    static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
    let result = STARTED.get_or_init(|| unsafe {
        // Each encoder may run on its own capture thread; COM is initialised
        // per thread in `H264Encoder::new`. MTA is required by async MFTs.
        MFStartup(MF_VERSION, 0).map_err(|error| format!("MFStartup: {error}"))
    });
    result.clone()
}

fn init_com() {
    // RPC_E_CHANGED_MODE means the thread already runs in an STA (for
    // example a test harness). Media Foundation still works for synchronous
    // MFTs there, so only MTA-capable threads use hardware async MFTs.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// Bitrate heuristic for desktop content. Text and UI edges need more bits per
/// pixel than camera video; the values are intentionally conservative so a
/// single viewer does not saturate a typical home uplink.
pub fn recommended_bitrate(width: u32, height: u32, fps: u32) -> u32 {
    let pixels = (width as u64).saturating_mul(height as u64);
    let raw = pixels.saturating_mul(fps.max(1) as u64).saturating_mul(12) / 100;
    raw.clamp(1_500_000, 40_000_000) as u32
}

/// Automatic bitrate target for a resolution/FPS pair. The quality preference
/// allows a higher cap (and longer keyframe interval) while the latency
/// preference keeps headroom deliberately conservative.
pub fn auto_bitrate_bps(width: u32, height: u32, fps: u32, prefer_quality: bool) -> u32 {
    let base = recommended_bitrate(width, height, fps);
    if prefer_quality {
        ((base as u64 * 135 / 100).min(40_000_000)) as u32
    } else {
        base
    }
}

struct MftCandidate {
    activate: IMFActivate,
    name: String,
    hardware: bool,
}

fn mf_startup() -> EncoderResult<()> {
    ensure_mf()
}

fn enumerate_encoders() -> EncoderResult<Vec<MftCandidate>> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut result = Vec::new();
    // Hardware first (NVIDIA NVENC, Intel Quick Sync, AMD VCN, ...), then
    // synchronous software MFTs. Async software MFTs are not used because the
    // Windows inbox H.264 software encoder is synchronous.
    let groups: [(MFT_ENUM_FLAG, bool); 2] = [
        (
            MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
            true,
        ),
        (
            MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
            false,
        ),
    ];
    for (flags, hardware) in groups {
        let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
        let mut count = 0u32;
        let enumerated = unsafe {
            windows::Win32::Media::MediaFoundation::MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                Some(&input),
                Some(&output),
                &mut activates,
                &mut count,
            )
        };
        if let Err(error) = enumerated {
            if hardware {
                // No hardware encoder registered on this machine is normal.
                continue;
            }
            return Err(format!("MFTEnumEx: {error}"));
        }
        if activates.is_null() || count == 0 {
            if !activates.is_null() {
                unsafe { CoTaskMemFree(Some(activates as *const c_void)) };
            }
            continue;
        }
        unsafe {
            let entries = slice::from_raw_parts(activates, count as usize);
            for entry in entries {
                if let Some(activate) = entry {
                    let name = friendly_name(activate);
                    result.push(MftCandidate {
                        activate: activate.clone(),
                        name,
                        hardware,
                    });
                }
            }
            CoTaskMemFree(Some(activates as *const c_void));
        }
    }
    Ok(result)
}

fn friendly_name(activate: &IMFActivate) -> String {
    let mut buffer = [0u16; 256];
    let mut length = 0u32;
    unsafe {
        if activate
            .GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buffer, Some(&mut length))
            .is_ok()
            && length > 0
        {
            let end = (length as usize).saturating_sub(1).min(buffer.len());
            return String::from_utf16_lossy(&buffer[..end])
                .trim_end_matches('\0')
                .to_string();
        }
    }
    "Media Foundation H.264 encoder".to_string()
}

/// Attempts to initialise the hardware encoders first and the synchronous
/// software encoder afterwards. `use_hardware = false` is used by tests and as
/// an explicit fallback path.
pub fn new_h264_encoder(
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    use_hardware: bool,
) -> EncoderResult<H264Encoder> {
    new_h264_encoder_for(width, height, fps, bitrate, use_hardware, false)
}

/// Creates an encoder with an explicit latency/quality preference. Quality
/// mode uses a longer keyframe interval; latency mode requests more frequent
/// IDRs so a viewer can recover quickly after loss.
pub fn new_h264_encoder_for(
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    use_hardware: bool,
    prefer_quality: bool,
) -> EncoderResult<H264Encoder> {
    if width < 16 || height < 16 || width % 2 != 0 || height % 2 != 0 {
        return Err("H.264 encoder requires even dimensions of at least 16x16".into());
    }
    init_com();
    mf_startup()?;
    let candidates = enumerate_encoders()?;
    let mut errors = Vec::new();
    for candidate in candidates {
        if candidate.hardware && !use_hardware {
            continue;
        }
        let label = format!(
            "{} [{}]",
            candidate.name,
            if candidate.hardware {
                "hardware"
            } else {
                "software"
            }
        );
        match H264Encoder::try_new(
            candidate,
            width,
            height,
            fps.max(1),
            bitrate,
            prefer_quality,
        ) {
            Ok(encoder) => return Ok(encoder),
            Err(error) => errors.push(format!("{label}: {error}")),
        }
    }
    if errors.is_empty() {
        Err("В системе не найден H.264-энкодер Media Foundation.".into())
    } else {
        Err(format!(
            "Не удалось запустить H.264-энкодер: {}",
            errors.join("; ")
        ))
    }
}

pub struct H264Encoder {
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    activation: Option<IMFActivate>,
    events: Option<IMFMediaEventGenerator>,
    info: EncoderInfo,
    output_info: MFT_OUTPUT_STREAM_INFO,
    provides_samples: bool,
    need_input: u32,
    async_mode: bool,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    sent_config_only: bool,
    drain_complete: bool,
    closed: bool,
}

impl H264Encoder {
    fn try_new(
        candidate: MftCandidate,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        prefer_quality: bool,
    ) -> EncoderResult<Self> {
        let transform: IMFTransform = unsafe {
            candidate
                .activate
                .ActivateObject()
                .map_err(|error| format!("ActivateObject: {error}"))?
        };
        let attrs: IMFAttributes = unsafe {
            transform
                .GetAttributes()
                .map_err(|error| format!("GetAttributes: {error}"))?
        };
        let is_async = unsafe {
            attrs
                .GetUINT32(&MF_TRANSFORM_ASYNC)
                .map(|value| value != 0)
                .unwrap_or(false)
        };
        if is_async {
            unsafe {
                attrs
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .map_err(|error| format!("MF_TRANSFORM_ASYNC_UNLOCK: {error}"))?;
            }
        }
        // Output type first: hardware encoders derive their accepted input
        // types from the chosen output format.
        set_encoder_types(&transform, width, height, fps, bitrate, prefer_quality)?;

        let events: Option<IMFMediaEventGenerator> = if is_async {
            Some(
                transform
                    .cast()
                    .map_err(|error| format!("IMFMediaEventGenerator: {error}"))?,
            )
        } else {
            None
        };

        // SPS/PPS may be exposed on the negotiated output type before the
        // first frame is encoded. Keep them so every keyframe can repeat them.
        let codec_api: Option<ICodecAPI> = transform.cast().ok();
        let mut encoder = H264Encoder {
            transform,
            codec_api,
            activation: Some(candidate.activate),
            events,
            info: EncoderInfo {
                name: candidate.name,
                hardware: candidate.hardware,
                width,
                height,
                fps,
                bitrate,
                profile: "baseline",
            },
            output_info: MFT_OUTPUT_STREAM_INFO::default(),
            provides_samples: false,
            need_input: 0,
            async_mode: is_async,
            sps: None,
            pps: None,
            sent_config_only: false,
            drain_complete: false,
            closed: false,
        };
        if let Ok(output_type) = unsafe { encoder.transform.GetOutputCurrentType(0) } {
            if let Some(header) = read_blob(&output_type, &MF_MT_MPEG_SEQUENCE_HEADER) {
                encoder.absorb_parameter_sets(&header);
            }
            if is_async {
                // Hardware MFTs often start requesting input as soon as the
                // stream is started; this also reports the real output size.
            }
        }
        encoder.output_info = unsafe {
            encoder
                .transform
                .GetOutputStreamInfo(0)
                .map_err(|error| format!("GetOutputStreamInfo: {error}"))?
        };
        encoder.provides_samples =
            encoder.output_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let mut input_info =
            windows::Win32::Media::MediaFoundation::MFT_INPUT_STREAM_INFO::default();
        if unsafe { encoder.transform.GetInputStreamInfo(0, &mut input_info) }.is_ok() {
            eprintln!(
                "encoder '{}' input info: cbSize={} cbAlignment={} dwFlags=0x{:x}; output cbSize={} flags=0x{:x}",
                encoder.info.name,
                input_info.cbSize,
                input_info.cbAlignment,
                input_info.dwFlags,
                encoder.output_info.cbSize,
                encoder.output_info.dwFlags
            );
        }

        // Optional per-driver setting. Baseline profile also excludes B pictures.
        let _ = encoder.set_codec_u32(
            &windows::Win32::Media::MediaFoundation::CODECAPI_AVEncMPVDefaultBPictureCount,
            0,
        );
        unsafe {
            encoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|error| format!("BEGIN_STREAMING: {error}"))?;
            encoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|error| format!("START_OF_STREAM: {error}"))?;
        }
        // Pull initial events (hardware MFTs immediately advertise input
        // credits). Non-blocking: no frame has been submitted yet.
        if encoder.async_mode {
            let _ = encoder.pump_events(Duration::from_millis(2), false, &mut Vec::new());
        }
        Ok(encoder)
    }

    pub fn info(&self) -> &EncoderInfo {
        &self.info
    }

    /// Asks the encoder to emit the next frame as an IDR keyframe (with
    /// SPS/PPS repeated by [`Self::absorb_output`]).
    pub fn request_keyframe(&self) -> bool {
        self.set_codec_u32(&CODECAPI_AVEncVideoForceKeyFrame, 1)
    }

    /// Updates the target bitrate on encoders that support dynamic rate
    /// control (`ICodecAPI`). Returns false when unsupported.
    pub fn set_bitrate(&self, bitrate: u32) -> bool {
        let mean = self.set_codec_u32(&CODECAPI_AVEncCommonMeanBitRate, bitrate);
        let max = self.set_codec_u32(
            &CODECAPI_AVEncCommonMaxBitRate,
            bitrate.saturating_mul(5) / 4,
        );
        mean || max
    }

    fn set_codec_u32(&self, key: &windows::core::GUID, value: u32) -> bool {
        let Some(api) = &self.codec_api else {
            return false;
        };
        use windows::Win32::System::Variant::{
            VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_UI4,
        };
        let variant = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_UI4,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 { ulVal: value },
                }),
            },
        };
        unsafe { api.SetValue(key, &variant).is_ok() }
    }

    fn absorb_parameter_sets(&mut self, data: &[u8]) {
        for nal in split_nals(data) {
            match nal.first().map(|byte| byte & 0x1f) {
                Some(7) => self.sps = Some(nal.to_vec()),
                Some(8) => self.pps = Some(nal.to_vec()),
                _ => {}
            }
        }
    }

    /// Encodes one NV12 frame. `nv12` must contain `width * height * 3 / 2`
    /// tightly packed bytes (Y plane followed by interleaved UV). Returns any
    /// access units that became ready; asynchronous hardware encoders may
    /// return an empty list for a frame and emit it on a later call.
    pub fn encode_frame(
        &mut self,
        nv12: &[u8],
        pts_hns: i64,
        duration_hns: i64,
    ) -> EncoderResult<Vec<EncodedPacket>> {
        let expected = self.info.width as usize * self.info.height as usize * 3 / 2;
        if nv12.len() < expected {
            return Err(format!(
                "NV12 buffer too small: {} < {expected}",
                nv12.len()
            ));
        }
        let mut packets = Vec::new();

        if self.async_mode {
            // First collect whatever the MFT already produced and learn about
            // available input credits.
            self.pump_events(Duration::from_millis(0), false, &mut packets)?;
            let deadline = Instant::now() + Duration::from_millis(120);
            while self.need_input == 0 && Instant::now() < deadline {
                self.pump_events(Duration::from_millis(2), false, &mut packets)?;
            }
            if self.need_input == 0 {
                return Err("энкодер не запросил входной кадр (нет METransformNeedInput)".into());
            }
        }

        let sample = self.make_input_sample(nv12, pts_hns, duration_hns)?;
        match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
            Ok(()) => {}
            Err(error) if self.async_mode => {
                return Err(format!("ProcessInput (async): {error}"));
            }
            Err(error) => return Err(format!("ProcessInput: {error}")),
        }
        if self.async_mode {
            self.need_input = self.need_input.saturating_sub(1);
            // Drain ready output only. The capture loop polls outstanding samples.
            let _ = self.pump_events(Duration::ZERO, false, &mut packets)?;
        } else {
            self.drain_sync_outputs(&mut packets)?;
        }
        Ok(packets)
    }

    /// Pulls any output that an asynchronous encoder finished producing.
    pub fn poll_output(&mut self) -> EncoderResult<Vec<EncodedPacket>> {
        let mut packets = Vec::new();
        if self.async_mode {
            self.pump_events(Duration::from_millis(0), false, &mut packets)?;
        }
        Ok(packets)
    }

    /// Flushes delayed frames at the end of a stream.
    pub fn drain(&mut self) -> EncoderResult<Vec<EncodedPacket>> {
        let mut packets = Vec::new();
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        if self.async_mode {
            self.drain_complete = false;
            let deadline = Instant::now() + Duration::from_millis(150);
            while !self.drain_complete && Instant::now() < deadline {
                self.pump_events(Duration::from_millis(5), false, &mut packets)?;
            }
        } else {
            let _ = self.drain_sync_outputs(&mut packets);
        }
        Ok(packets)
    }

    fn make_input_sample(
        &self,
        nv12: &[u8],
        pts_hns: i64,
        duration_hns: i64,
    ) -> EncoderResult<IMFSample> {
        let width = self.info.width;
        let height = self.info.height;
        let length = width as usize * height as usize * 3 / 2;
        let buffer: IMFMediaBuffer = unsafe {
            MFCreateMemoryBuffer(length as u32)
                .map_err(|error| format!("MFCreateMemoryBuffer: {error}"))?
        };
        let mut data_ptr: *mut u8 = ptr::null_mut();
        let mut capacity = 0u32;
        unsafe {
            buffer
                .Lock(&mut data_ptr, Some(&mut capacity), None)
                .map_err(|error| format!("Lock: {error}"))?;
            if data_ptr.is_null() || (capacity as usize) < length {
                let _ = buffer.Unlock();
                return Err(format!(
                    "некорректный буфер NV12: capacity={capacity}, need={length}"
                ));
            }
            ptr::copy_nonoverlapping(nv12.as_ptr(), data_ptr, length);
            buffer
                .SetCurrentLength(length as u32)
                .map_err(|error| format!("SetCurrentLength: {error}"))?;
            buffer
                .Unlock()
                .map_err(|error| format!("Unlock: {error}"))?;
        }
        let sample =
            unsafe { MFCreateSample().map_err(|error| format!("MFCreateSample: {error}"))? };
        unsafe {
            sample
                .AddBuffer(&buffer)
                .map_err(|error| format!("AddBuffer: {error}"))?;
            sample
                .SetSampleTime(pts_hns)
                .map_err(|error| format!("SetSampleTime: {error}"))?;
            sample
                .SetSampleDuration(duration_hns)
                .map_err(|error| format!("SetSampleDuration: {error}"))?;
        }
        Ok(sample)
    }

    fn pump_events(
        &mut self,
        wait: Duration,
        stop_when_output: bool,
        packets: &mut Vec<EncodedPacket>,
    ) -> EncoderResult<()> {
        let Some(events) = self.events.clone() else {
            return Ok(());
        };
        let deadline = Instant::now() + wait;
        let mut got_output = false;
        loop {
            match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => {
                    let kind = unsafe { event.GetType().unwrap_or(0) };
                    if kind == MEError.0 as u32 {
                        let status = unsafe { event.GetStatus() }.unwrap_or_default();
                        return Err(format!("MFT error event (0x{:08x})", status.0));
                    }
                    if kind == METransformNeedInput.0 as u32 {
                        self.need_input = self.need_input.saturating_add(1);
                    } else if kind == METransformHaveOutput.0 as u32 {
                        self.drain_one_output(packets)?;
                        got_output = true;
                    } else if kind == METransformDrainComplete.0 as u32 {
                        self.drain_complete = true;
                    }
                    if stop_when_output && got_output {
                        return Ok(());
                    }
                }
                Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if Instant::now() >= deadline || (stop_when_output && got_output) {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_micros(200));
                }
                Err(error) => return Err(format!("GetEvent: {error}")),
            }
        }
    }

    fn allocate_output_sample(&self) -> EncoderResult<IMFSample> {
        let size = self.output_info.cbSize.max(256 * 1024);
        unsafe {
            let buffer: IMFMediaBuffer = MFCreateMemoryBuffer(size)
                .map_err(|error| format!("MFCreateMemoryBuffer: {error}"))?;
            let sample = MFCreateSample().map_err(|error| format!("MFCreateSample: {error}"))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|error| format!("AddBuffer: {error}"))?;
            Ok(sample)
        }
    }

    fn drain_one_output(&mut self, packets: &mut Vec<EncodedPacket>) -> EncoderResult<()> {
        loop {
            let provided = if self.provides_samples {
                None
            } else {
                Some(self.allocate_output_sample()?)
            };
            let mut outputs = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(provided),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let result = unsafe { self.transform.ProcessOutput(0, &mut outputs, &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut outputs[0].pSample) };
            let events = unsafe { ManuallyDrop::take(&mut outputs[0].pEvents) };
            drop(events);
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        self.absorb_output(&sample, packets)?;
                    }
                    if status
                        & windows::Win32::Media::MediaFoundation::MFT_OUTPUT_DATA_BUFFER_INCOMPLETE
                            .0 as u32
                        != 0
                    {
                        continue;
                    }
                    return Ok(());
                }
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // Encoder wants to switch output type (usually after the
                    // first keyframe). Select the new available type.
                    let new_type = unsafe {
                        self.transform
                            .GetOutputAvailableType(0, 0)
                            .map_err(|err| format!("GetOutputAvailableType: {err}"))?
                    };
                    unsafe {
                        self.transform
                            .SetOutputType(0, &new_type, 0)
                            .map_err(|err| format!("SetOutputType(stream change): {err}"))?;
                    }
                    return Ok(());
                }
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    return Ok(());
                }
                Err(error) => return Err(format!("ProcessOutput: {error}")),
            }
        }
    }

    fn drain_sync_outputs(&mut self, packets: &mut Vec<EncodedPacket>) -> EncoderResult<()> {
        loop {
            let before = packets.len();
            self.drain_one_output(packets)?;
            if packets.len() == before {
                // `MF_E_TRANSFORM_NEED_MORE_INPUT` or stream change: nothing
                // else is pending for this frame.
                return Ok(());
            }
        }
    }

    fn absorb_output(
        &mut self,
        sample: &IMFSample,
        packets: &mut Vec<EncodedPacket>,
    ) -> EncoderResult<()> {
        let buffer = unsafe {
            sample
                .ConvertToContiguousBuffer()
                .map_err(|error| format!("ConvertToContiguousBuffer: {error}"))?
        };
        let mut data_ptr: *mut u8 = ptr::null_mut();
        let mut length = 0u32;
        unsafe {
            buffer
                .Lock(&mut data_ptr, None, Some(&mut length))
                .map_err(|error| format!("Lock: {error}"))?;
        }
        let bytes = unsafe {
            if data_ptr.is_null() || length == 0 {
                Vec::new()
            } else {
                slice::from_raw_parts(data_ptr, length as usize).to_vec()
            }
        };
        unsafe {
            let _ = buffer.Unlock();
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let pts_hns = unsafe { sample.GetSampleTime() }.unwrap_or(0);
        let pts_ms = pts_hns / 10_000;

        let nals: Vec<Vec<u8>> = split_nals(&bytes).into_iter().map(|n| n.to_vec()).collect();
        let mut has_keyframe = false;
        let mut has_slice = false;
        let mut has_sps = false;
        let mut has_pps = false;
        for nal in &nals {
            match nal.first().map(|byte| byte & 0x1f) {
                Some(7) => {
                    has_sps = true;
                    self.sps = Some(nal.clone());
                }
                Some(8) => {
                    has_pps = true;
                    self.pps = Some(nal.clone());
                }
                Some(5) => {
                    has_keyframe = true;
                    has_slice = true;
                }
                Some(1) => has_slice = true,
                _ => {}
            }
        }
        if !has_slice {
            // Configuration-only output; SPS/PPS will be attached to the
            // first real access unit.
            return Ok(());
        }

        let mut annex_b = Vec::with_capacity(bytes.len() + 64);
        if has_keyframe {
            if !has_sps {
                if let Some(sps) = &self.sps {
                    annex_b.extend_from_slice(&[0, 0, 0, 1]);
                    annex_b.extend_from_slice(sps);
                }
            }
            if !has_pps {
                if let Some(pps) = &self.pps {
                    annex_b.extend_from_slice(&[0, 0, 0, 1]);
                    annex_b.extend_from_slice(pps);
                }
            }
        }
        for nal in &nals {
            annex_b.extend_from_slice(&[0, 0, 0, 1]);
            annex_b.extend_from_slice(nal);
        }
        let _ = self.sent_config_only;
        packets.push(EncodedPacket {
            data: Bytes::from(annex_b),
            keyframe: has_keyframe,
            pts_ms,
        });
        Ok(())
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
        if let Some(activation) = self.activation.take() {
            let _ = unsafe { activation.ShutdownObject() };
        }
        self.closed = true;
    }
}

fn read_blob(attributes: &IMFMediaType, key: &windows::core::GUID) -> Option<Vec<u8>> {
    unsafe {
        let size = attributes.GetBlobSize(key).ok()? as usize;
        if size == 0 || size > 1024 * 1024 {
            return None;
        }
        let mut buffer = vec![0u8; size];
        let mut actual = 0u32;
        attributes
            .GetBlob(key, &mut buffer, Some(&mut actual))
            .ok()?;
        buffer.truncate(actual as usize);
        Some(buffer)
    }
}

fn set_encoder_types(
    transform: &IMFTransform,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    prefer_quality: bool,
) -> EncoderResult<()> {
    // MF_MT_FRAME_SIZE packs the width into the high 32 bits and the height
    // into the low 32 bits (MFGetAttributeSize / MFSetAttributeSize order).
    // The reversed packing made the encoder treat 1920x1080 NV12 as 1080x1920,
    // which garbled every frame on the viewer.
    let frame_size = ((width as u64) << 32) | height as u64;
    let frame_rate = ((fps as u64) << 32) | 1;
    let aspect = (1u64 << 32) | 1;

    let output = unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType: {e}"))?;
    let apply_output = |profile: bool| -> windows::core::Result<()> {
        unsafe {
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            output.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            output.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
            output.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
            output.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, aspect)?;
            if profile {
                output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
            }
            let keyframe_seconds = if prefer_quality { 2 } else { 1 };
            let _ = output.SetUINT32(
                &MF_MT_MAX_KEYFRAME_SPACING,
                fps.saturating_mul(keyframe_seconds).max(1),
            );
            let _ = output.SetUINT32(&windows::Win32::Media::MediaFoundation::MF_LOW_LATENCY, 1);
            transform.SetOutputType(0, &output, 0)
        }
    };
    if let Err(first) = apply_output(true) {
        if let Err(second) = apply_output(false) {
            eprintln!("apply_output(true) failed: {first}; apply_output(false) failed: {second}");
            // Fall back to an encoder-provided output type and only override the
            // essential stream parameters.
            let available = unsafe {
                transform
                    .GetOutputAvailableType(0, 0)
                    .map_err(|e| format!("GetOutputAvailableType: {e}"))?
            };
            unsafe {
                let fr = available.GetUINT64(&MF_MT_FRAME_RATE);
                let sz = available.GetUINT64(&MF_MT_FRAME_SIZE);
                let br = available.GetUINT32(&MF_MT_AVG_BITRATE);
                eprintln!(
                    "available output type: frame_rate={fr:?} frame_size={sz:?} bitrate={br:?}"
                );
                let _ = available.SetUINT32(&MF_MT_AVG_BITRATE, bitrate);
                let _ = available.SetUINT64(&MF_MT_FRAME_SIZE, frame_size);
                let _ = available.SetUINT64(&MF_MT_FRAME_RATE, frame_rate);
                transform
                    .SetOutputType(0, &available, 0)
                    .map_err(|e| format!("SetOutputType: {e}"))?;
            }
        }
    }

    let input = unsafe { MFCreateMediaType() }.map_err(|e| format!("MFCreateMediaType: {e}"))?;
    let set_input = || -> windows::core::Result<()> {
        unsafe {
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
            input.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
            input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, aspect)?;
            let _ = input.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            transform.SetInputType(0, &input, 0)
        }
    };
    if let Err(first_error) = set_input() {
        // Try the encoder's own NV12 types (some hardware MFTs report their
        // exact accepted configuration only through enumeration).
        let mut fixed = false;
        for index in 0..8 {
            let Ok(available) = (unsafe { transform.GetInputAvailableType(0, index) }) else {
                break;
            };
            unsafe {
                let _ = available.SetUINT64(&MF_MT_FRAME_SIZE, frame_size);
                let _ = available.SetUINT64(&MF_MT_FRAME_RATE, frame_rate);
                if transform.SetInputType(0, &available, 0).is_ok() {
                    fixed = true;
                    break;
                }
            }
        }
        if !fixed {
            return Err(format!("SetInputType: {first_error}"));
        }
    }
    Ok(())
}

/// Splits a length-prefixed (AVCC) or Annex-B H.264 byte stream into NAL units
/// (without start codes or length prefixes). Returns an empty vector when the
/// buffer does not look like H.264 data at all.
pub fn split_nals(data: &[u8]) -> Vec<&[u8]> {
    if data.is_empty() {
        return Vec::new();
    }
    // Annex-B: look for the first start code at the beginning of the buffer.
    if data.starts_with(&[0, 0, 0, 1]) || data.starts_with(&[0, 0, 1]) {
        return split_annex_b(data);
    }
    // AVCC: 4-byte big-endian lengths. Only accept if the whole buffer parses
    // exactly, otherwise fall back to treating the sample as one NAL.
    if let Some(nals) = try_split_avcc(data) {
        return nals;
    }
    // Some encoders omit leading zero bytes of the first start code; search
    // for an internal start code before giving up.
    let mut index = 0;
    while index + 3 < data.len() {
        if data[index..].starts_with(&[0, 0, 0, 1]) || data[index..].starts_with(&[0, 0, 1]) {
            return split_annex_b(&data[index..]);
        }
        index += 1;
    }
    vec![data]
}

fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut index = 0;
    while index + 3 <= data.len() {
        if data[index..].starts_with(&[0, 0, 0, 1]) {
            starts.push((index, 4));
            index += 4;
        } else if data[index..].starts_with(&[0, 0, 1]) {
            starts.push((index, 3));
            index += 3;
        } else {
            index += 1;
        }
    }
    let mut nals = Vec::new();
    for (position, (start, prefix)) in starts.iter().enumerate() {
        let nal_start = start + prefix;
        let nal_end = starts
            .get(position + 1)
            .map(|(next, _)| *next)
            .unwrap_or(data.len());
        if nal_end > nal_start {
            nals.push(&data[nal_start..nal_end]);
        }
    }
    nals
}

fn try_split_avcc(data: &[u8]) -> Option<Vec<&[u8]>> {
    let mut nals = Vec::new();
    let mut offset = 0usize;
    while offset < data.len() {
        if offset + 4 > data.len() {
            return None;
        }
        let length = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        offset += 4;
        if length == 0 || length > data.len() - offset {
            return None;
        }
        nals.push(&data[offset..offset + length]);
        offset += length;
    }
    if nals.is_empty() {
        None
    } else {
        Some(nals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_nv12(width: u32, height: u32, tick: u8) -> Vec<u8> {
        let y_size = width as usize * height as usize;
        let mut frame = vec![0u8; y_size * 3 / 2];
        for y in 0..height as usize {
            for x in 0..width as usize {
                frame[y * width as usize + x] =
                    ((x * 255 / width as usize) as u8).wrapping_add(tick);
            }
        }
        for uv in frame[y_size..].iter_mut() {
            *uv = 128;
        }
        frame
    }

    #[test]
    fn split_nals_handles_annex_b_and_avcc() {
        let annex_b = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xce];
        let nals = split_nals(&annex_b);
        assert_eq!(nals.len(), 2);
        assert_eq!(nals[0], &[0x67, 0x42]);
        assert_eq!(nals[1], &[0x68, 0xce]);

        let mut avcc = Vec::new();
        avcc.extend_from_slice(&2u32.to_be_bytes());
        avcc.extend_from_slice(&[0x67, 0x42]);
        avcc.extend_from_slice(&3u32.to_be_bytes());
        avcc.extend_from_slice(&[0x65, 1, 2]);
        let nals = split_nals(&avcc);
        assert_eq!(nals.len(), 2);
        assert_eq!(nals[1], &[0x65, 1, 2]);
    }

    #[test]
    fn recommended_bitrate_scales_with_resolution_and_fps() {
        let sd = recommended_bitrate(1280, 720, 30);
        let full_hd = recommended_bitrate(1920, 1080, 30);
        let full_hd_60 = recommended_bitrate(1920, 1080, 60);
        assert!(sd >= 1_500_000);
        assert!(full_hd > sd);
        assert!(full_hd_60 > full_hd);
        assert!(recommended_bitrate(7680, 4320, 60) <= 40_000_000);
    }

    fn run_encoder_probe(hardware: bool) -> (EncoderInfo, usize, usize, bool, bool) {
        let width = 640;
        let height = 360;
        let mut encoder = new_h264_encoder(width, height, 30, 2_000_000, hardware)
            .expect("H.264 encoder should initialise");
        let info = encoder.info().clone();
        let mut frames = 0usize;
        let mut total = 0usize;
        let mut seen_keyframe = false;
        let mut seen_config = false;
        let mut tick: u8 = 0;
        let mut pts = 0i64;
        for _ in 0..20 {
            let frame = synthetic_nv12(width, height, tick);
            tick = tick.wrapping_add(13);
            let packets = encoder.encode_frame(&frame, pts, 333_333).unwrap();
            pts += 333_333;
            for packet in &packets {
                frames += 1;
                total += packet.data.len();
                assert!(
                    packet.data.starts_with(&[0, 0, 0, 1]),
                    "WebRTC H.264 payloader expects Annex-B start codes"
                );
                let nals = split_nals(&packet.data);
                assert!(nals
                    .iter()
                    .any(|nal| nal.first().map(|b| b & 0x1f) == Some(5)
                        || nal.first().map(|b| b & 0x1f) == Some(1)));
                if packet.keyframe {
                    seen_keyframe = true;
                    seen_config |= nals
                        .iter()
                        .any(|nal| nal.first().map(|b| b & 0x1f) == Some(7))
                        && nals
                            .iter()
                            .any(|nal| nal.first().map(|b| b & 0x1f) == Some(8));
                }
            }
            // Hardware MFTs may deliver output a frame or two later.
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if let Ok(packets) = encoder.drain() {
            for packet in &packets {
                frames += 1;
                total += packet.data.len();
                if packet.keyframe {
                    seen_keyframe = true;
                }
            }
        }
        (info, frames, total, seen_keyframe, seen_config)
    }

    #[test]
    fn encodes_synthetic_frames_with_hardware_encoder_when_available() {
        let (info, frames, total, keyframe, config) = run_encoder_probe(true);
        println!(
            "encoder={} hardware={} packets={} bytes={} keyframe={} config={}",
            info.name, info.hardware, frames, total, keyframe, config
        );
        assert!(frames > 0, "hardware encoder produced no packets");
        assert!(total > 0);
        assert!(keyframe, "output must contain an IDR keyframe");
        assert!(config, "keyframe must carry SPS/PPS");
    }

    #[test]
    fn encodes_synthetic_frames_with_software_fallback() {
        let (info, frames, total, keyframe, config) = run_encoder_probe(false);
        println!(
            "encoder={} hardware={} packets={} bytes={} keyframe={} config={}",
            info.name, info.hardware, frames, total, keyframe, config
        );
        assert!(!info.hardware, "software path must not pick a hardware MFT");
        assert!(frames > 0, "software encoder produced no packets");
        assert!(total > 0);
        assert!(keyframe, "output must contain an IDR keyframe");
        assert!(config, "keyframe must carry SPS/PPS");
    }
}
