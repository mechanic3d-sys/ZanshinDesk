//! DXGI Desktop Duplication capture of the primary display.
//!
//! The capture keeps one D3D11 device and one staging texture alive. Every
//! frame is copied GPU-side into the staging texture and read back once; no
//! extra full-frame copy is made before the NV12 conversion.

use std::time::Duration;

use std::ffi::c_void;

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ_WRITE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_MORE_DATA, DXGI_ERROR_SESSION_DISCONNECTED,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

#[derive(Debug, Clone)]
pub struct CaptureInfo {
    pub width: u32,
    pub height: u32,
    pub rotation_identity: bool,
    pub adapter_name: String,
}

#[derive(Debug, Clone)]
struct CursorShapeData {
    kind: u32,
    width: u32,
    height: u32,
    pitch: u32,
    hot_x: i32,
    hot_y: i32,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Default)]
struct CursorPosition {
    x: i32,
    y: i32,
    visible: bool,
}

pub struct DesktopCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    info: CaptureInfo,
    /// Latest `GetFramePointerShape` bitmap (BGRA, monochrome AND/XOR or masked).
    cursor_shape: Option<CursorShapeData>,
    /// Latest pointer hot-spot position in desktop coordinates.
    cursor_position: CursorPosition,
    /// The staging texture contains a valid desktop image that can be remapped
    /// without waiting for another desktop update (used for the initial frame
    /// and after encoder reconfiguration on a static desktop).
    has_frame: bool,
    /// True when the cursor has already been composited into `staging` for the
    /// current desktop frame, so repeated `latest_frame` calls do not blend or
    /// invert the cursor twice.
    cursor_applied: bool,
}

fn update_cursor_metadata(
    duplication: &IDXGIOutputDuplication,
    frame_info: &DXGI_OUTDUPL_FRAME_INFO,
    shape: &mut Option<CursorShapeData>,
    position: &mut CursorPosition,
) {
    // PointerPosition is only valid on frames that actually carry a pointer
    // update; ordinary desktop updates may leave it zeroed.
    if frame_info.LastMouseUpdateTime != 0 {
        position.x = frame_info.PointerPosition.Position.x;
        position.y = frame_info.PointerPosition.Position.y;
        position.visible = frame_info.PointerPosition.Visible.as_bool();
    }
    if frame_info.PointerShapeBufferSize == 0 {
        return;
    }
    let mut buffer = vec![0u8; (frame_info.PointerShapeBufferSize as usize).max(64 * 1024)];
    loop {
        let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        let mut required = 0u32;
        let size = buffer.len() as u32;
        let result = unsafe {
            duplication.GetFramePointerShape(
                size,
                buffer.as_mut_ptr() as *mut c_void,
                &mut required,
                &mut info,
            )
        };
        match result {
            Ok(()) => {
                let known_kind = matches!(
                    info.Type,
                    t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32
                        || t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32
                        || t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32
                );
                if !known_kind || info.Width == 0 || info.Height == 0 || info.Pitch == 0 {
                    return;
                }
                let expected = (info.Pitch as usize).saturating_mul(info.Height as usize);
                let needed = if required > 0 {
                    required as usize
                } else {
                    expected
                };
                if needed > buffer.len() {
                    return;
                }
                *shape = Some(CursorShapeData {
                    kind: info.Type,
                    width: info.Width,
                    height: info.Height,
                    pitch: info.Pitch,
                    hot_x: info.HotSpot.x,
                    hot_y: info.HotSpot.y,
                    data: buffer[..needed].to_vec(),
                });
                return;
            }
            Err(error)
                if error.code() == DXGI_ERROR_MORE_DATA
                    && required as usize > buffer.len()
                    && required <= 1024 * 1024 =>
            {
                buffer.resize(required as usize, 0);
            }
            Err(_) => return,
        }
    }
}

fn mono_bit(shape: &CursorShapeData, row: usize, x: usize) -> bool {
    let byte_index = row
        .saturating_mul(shape.pitch as usize)
        .saturating_add(x / 8);
    if x / 8 >= shape.pitch as usize {
        return false;
    }
    match shape.data.get(byte_index) {
        Some(byte) => (byte >> (7 - (x & 7))) & 1 != 0,
        None => false,
    }
}

/// Composites the real Windows cursor onto a top-down BGRA frame in place.
/// `position` is the cursor hot spot in desktop pixels. Returns true when at
/// least one cursor pixel was drawn.
fn composite_cursor(
    pixels: &mut [u8],
    pitch: usize,
    width: usize,
    height: usize,
    shape: Option<&CursorShapeData>,
    position: &CursorPosition,
) -> bool {
    let Some(shape) = shape else {
        return false;
    };
    if !position.visible || pixels.len() < pitch.saturating_mul(height) {
        return false;
    }
    let mono = shape.kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32;
    let masked = shape.kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32;
    let color = shape.kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32;
    if !mono && !masked && !color {
        return false;
    }
    let shape_height = if mono {
        shape.height as usize / 2
    } else {
        shape.height as usize
    };
    if shape_height == 0 || shape.width == 0 {
        return false;
    }
    let left = position.x - shape.hot_x;
    let top = position.y - shape.hot_y;
    let mut drawn = false;

    for sy in 0..shape_height {
        let dy = top + sy as i32;
        if dy < 0 || dy >= height as i32 {
            continue;
        }
        for sx in 0..shape.width as usize {
            let dx = left + sx as i32;
            if dx < 0 || dx >= width as i32 {
                continue;
            }
            let dst = dy as usize * pitch + dx as usize * 4;
            let dst_px = &mut pixels[dst..dst + 4];
            if mono {
                let and = mono_bit(shape, sy, sx);
                let xor = mono_bit(shape, sy + shape_height, sx);
                match (and, xor) {
                    // AND=1, XOR=0 -> transparent.
                    (true, false) => continue,
                    (false, false) => {
                        dst_px[0] = 0;
                        dst_px[1] = 0;
                        dst_px[2] = 0;
                    }
                    (false, true) => {
                        dst_px[0] = 255;
                        dst_px[1] = 255;
                        dst_px[2] = 255;
                    }
                    (true, true) => {
                        dst_px[0] = 255 - dst_px[0];
                        dst_px[1] = 255 - dst_px[1];
                        dst_px[2] = 255 - dst_px[2];
                    }
                }
                dst_px[3] = 255;
                drawn = true;
                continue;
            }
            let src_index = sy
                .saturating_mul(shape.pitch as usize)
                .saturating_add(sx * 4);
            let Some(src) = shape.data.get(src_index..src_index + 4) else {
                continue;
            };
            if masked {
                // MASKED_COLOR: alpha 0 replaces the desktop pixel, alpha 0xFF
                // inverts it (DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR).
                match src[3] {
                    0 => {
                        dst_px[0] = src[0];
                        dst_px[1] = src[1];
                        dst_px[2] = src[2];
                    }
                    0xFF => {
                        dst_px[0] = 255 - dst_px[0];
                        dst_px[1] = 255 - dst_px[1];
                        dst_px[2] = 255 - dst_px[2];
                    }
                    _ => continue,
                }
                dst_px[3] = 255;
                drawn = true;
            } else {
                let alpha = src[3] as u32;
                if alpha == 0 {
                    continue;
                }
                if alpha == 255 {
                    dst_px[0] = src[0];
                    dst_px[1] = src[1];
                    dst_px[2] = src[2];
                } else {
                    let inv = 255 - alpha;
                    for channel in 0..3 {
                        dst_px[channel] = ((src[channel] as u32 * alpha
                            + dst_px[channel] as u32 * inv
                            + 127)
                            / 255) as u8;
                    }
                }
                dst_px[3] = 255;
                drawn = true;
            }
        }
    }
    drawn
}

impl DesktopCapture {
    /// Creates a capture session for the primary display (`EnumOutputs(0)`).
    pub fn new() -> Result<Self, String> {
        unsafe {
            // MTA is required for DXGI duplication; ignore RPC_E_CHANGED_MODE.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let factory: IDXGIFactory1 =
            unsafe { CreateDXGIFactory1() }.map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
        let adapter: IDXGIAdapter = unsafe { factory.EnumAdapters(0) }
            .map_err(|e| format!("нет доступного видеоадаптера: {e}"))?;
        let adapter_name = unsafe { adapter.GetDesc() }
            .map(|desc| {
                let end = desc
                    .Description
                    .iter()
                    .position(|ch| *ch == 0)
                    .unwrap_or(desc.Description.len());
                String::from_utf16_lossy(&desc.Description[..end])
            })
            .unwrap_or_else(|_| "GPU".to_string());
        let output = unsafe { adapter.EnumOutputs(0) }
            .map_err(|e| format!("не найден основной дисплей: {e}"))?;
        let output1: IDXGIOutput1 = output.cast().map_err(|e| format!("IDXGIOutput1: {e}"))?;

        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                Some(&adapter),
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
        }
        let device = device.ok_or_else(|| "D3D11CreateDevice не вернул устройство".to_string())?;
        let context = context.ok_or_else(|| "D3D11CreateDevice не вернул контекст".to_string())?;
        let duplication = unsafe { output1.DuplicateOutput(&device) }
            .map_err(|e| format!("DuplicateOutput: {e}"))?;
        let desc = unsafe { duplication.GetDesc() };
        let rotation_identity = desc.Rotation == DXGI_MODE_ROTATION_IDENTITY;
        let width = desc.ModeDesc.Width;
        let height = desc.ModeDesc.Height;
        if width < 16 || height < 16 {
            return Err(format!("некорректный размер дисплея {width}x{height}"));
        }
        let staging = create_staging(&device, width, height)?;

        // DXGI requires the first frame to be acquired and released before the
        // desktop image is fully initialised, otherwise some drivers keep
        // returning the same initial frame. Copy it into staging so the
        // pipeline already has a valid picture even if the desktop stays
        // completely static (including right after resume or an encoder
        // reconfiguration).
        let mut has_frame = false;
        let mut cursor_shape: Option<CursorShapeData> = None;
        let mut cursor_position = CursorPosition::default();
        let mut warmup: Option<IDXGIResource> = None;
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        if unsafe { duplication.AcquireNextFrame(0, &mut frame_info, &mut warmup) }.is_ok() {
            update_cursor_metadata(
                &duplication,
                &frame_info,
                &mut cursor_shape,
                &mut cursor_position,
            );
            if let Some(resource) = warmup.as_ref() {
                if let Ok(texture) = resource.cast::<ID3D11Texture2D>() {
                    let mut texture_desc = D3D11_TEXTURE2D_DESC::default();
                    unsafe { texture.GetDesc(&mut texture_desc) };
                    if texture_desc.Width == width && texture_desc.Height == height {
                        unsafe { context.CopyResource(&staging, &texture) };
                        has_frame = true;
                    }
                }
            }
            let _ = unsafe { duplication.ReleaseFrame() };
        }

        Ok(Self {
            device,
            context,
            duplication,
            staging,
            info: CaptureInfo {
                width,
                height,
                rotation_identity,
                adapter_name,
            },
            cursor_shape,
            cursor_position,
            has_frame,
            cursor_applied: false,
        })
    }

    pub fn info(&self) -> &CaptureInfo {
        &self.info
    }

    /// Waits for the next desktop frame and invokes `consume` with the mapped
    /// BGRA buffer (`pitch` bytes per row, top-down). Returns `Ok(true)` when a
    /// frame was delivered and `Ok(false)` when `timeout` elapsed without any
    /// desktop change. Errors are fatal for this duplication object; the
    /// caller should rebuild the capture (display mode change, desktop switch,
    /// GPU reset).
    pub fn next_frame<F>(&mut self, timeout: Duration, consume: F) -> Result<bool, String>
    where
        F: FnOnce(&[u8], usize, usize, usize),
    {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let timeout_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        let acquired = unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
        };
        match acquired {
            Ok(()) => {}
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
            Err(error)
                if error.code() == DXGI_ERROR_ACCESS_LOST
                    || error.code() == DXGI_ERROR_SESSION_DISCONNECTED =>
            {
                return Err(format!("Desktop Duplication потерян: {error}"));
            }
            Err(error) => return Err(format!("AcquireNextFrame: {error}")),
        }
        let mut copied = false;
        let result = (|| -> Result<(), String> {
            let resource =
                resource.ok_or_else(|| "AcquireNextFrame вернул пустой кадр".to_string())?;
            let texture: ID3D11Texture2D = resource
                .cast()
                .map_err(|e| format!("IDXGIResource -> ID3D11Texture2D: {e}"))?;
            let mut texture_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut texture_desc) };
            // Copy into the staging texture of matching size. If the display
            // was resized between AcquireNextFrame and now, force a rebuild.
            if texture_desc.Width != self.info.width || texture_desc.Height != self.info.height {
                return Err(format!(
                    "разрешение дисплея изменилось: {}x{} -> {}x{}",
                    self.info.width, self.info.height, texture_desc.Width, texture_desc.Height
                ));
            }
            unsafe {
                self.context.CopyResource(&self.staging, &texture);
            }
            copied = true;
            self.cursor_applied = false;
            update_cursor_metadata(
                &self.duplication,
                &frame_info,
                &mut self.cursor_shape,
                &mut self.cursor_position,
            );
            let _ = unsafe { self.duplication.ReleaseFrame() };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                self.context
                    .Map(&self.staging, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut mapped))
                    .map_err(|e| format!("Map staging: {e}"))?;
            }
            let pitch = mapped.RowPitch as usize;
            let height = self.info.height as usize;
            let width = self.info.width as usize;
            if !mapped.pData.is_null() && pitch >= width * 4 {
                let bytes = unsafe {
                    std::slice::from_raw_parts_mut(mapped.pData as *mut u8, pitch * height)
                };
                composite_cursor(
                    bytes,
                    pitch,
                    width,
                    height,
                    self.cursor_shape.as_ref(),
                    &self.cursor_position,
                );
                self.cursor_applied = true;
                consume(bytes, pitch, width, height);
            }
            unsafe { self.context.Unmap(&self.staging, 0) };
            Ok(())
        })();
        if result.is_err() {
            // Make sure the frame is released even on the error path.
            let _ = unsafe { self.duplication.ReleaseFrame() };
        }
        if copied {
            self.has_frame = true;
        }
        result.map(|_| true)
    }

    /// Invokes `consume` with the most recent desktop image held in staging,
    /// without waiting for a new desktop update. Returns `false` when no frame
    /// has been captured yet.
    pub fn latest_frame<F>(&mut self, consume: F) -> bool
    where
        F: FnOnce(&[u8], usize, usize, usize),
    {
        if !self.has_frame {
            return false;
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if unsafe {
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ_WRITE, 0, Some(&mut mapped))
        }
        .is_err()
        {
            return false;
        }
        let pitch = mapped.RowPitch as usize;
        let width = self.info.width as usize;
        let height = self.info.height as usize;
        if !mapped.pData.is_null() && pitch >= width * 4 {
            let bytes =
                unsafe { std::slice::from_raw_parts_mut(mapped.pData as *mut u8, pitch * height) };
            if !self.cursor_applied {
                composite_cursor(
                    bytes,
                    pitch,
                    width,
                    height,
                    self.cursor_shape.as_ref(),
                    &self.cursor_position,
                );
                self.cursor_applied = true;
            }
            consume(bytes, pitch, width, height);
        }
        unsafe { self.context.Unmap(&self.staging, 0) };
        true
    }

    /// Rebuilds the capture session after a mode change or access loss.
    pub fn rebuild(&mut self) -> Result<(), String> {
        let fresh = Self::new()?;
        self.device = fresh.device;
        self.context = fresh.context;
        self.duplication = fresh.duplication;
        self.staging = fresh.staging;
        self.info = fresh.info;
        self.cursor_shape = fresh.cursor_shape;
        self.cursor_position = fresh.cursor_position;
        self.has_frame = fresh.has_frame;
        self.cursor_applied = fresh.cursor_applied;
        Ok(())
    }
}

fn create_staging(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32 | D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(|e| format!("CreateTexture2D(staging): {e}"))?;
    }
    texture.ok_or_else(|| "CreateTexture2D(staging) не вернул текстуру".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composites_color_cursor_at_hotspot() {
        let mut pixels = vec![10u8; 8 * 8 * 4];
        let shape = CursorShapeData {
            kind: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            width: 2,
            height: 2,
            pitch: 8,
            hot_x: 1,
            hot_y: 1,
            // BGRA: opaque red, half-alpha green, transparent, opaque blue.
            data: vec![
                0, 0, 255, 255, 0, 255, 0, 128, 0, 0, 0, 0, 255, 0, 0, 255,
            ],
        };
        let pos = CursorPosition {
            x: 3,
            y: 4,
            visible: true,
        };
        assert!(composite_cursor(
            &mut pixels,
            32,
            8,
            8,
            Some(&shape),
            &pos
        ));
        let at = |x: usize, y: usize| -> (u8, u8, u8) {
            let i = y * 32 + x * 4;
            (pixels[i], pixels[i + 1], pixels[i + 2])
        };
        // Hotspot (3,4) -> shape top-left at (2,3).
        assert_eq!(at(2, 3), (0, 0, 255));
        assert_eq!(at(3, 3), (5, 133, 5));
        assert_eq!(at(2, 4), (10, 10, 10));
        assert_eq!(at(3, 4), (255, 0, 0));
    }

    #[test]
    fn composites_monochrome_and_clips_at_edges() {
        // 8x2 cursor: AND rows = [0x20, 0xFF], XOR rows = [0xFF, 0x00].
        // Row 0: shape x=0 has AND=0/XOR=1 (white), shape x=2 has
        // AND=1/XOR=1 (invert); row 1 is fully transparent.
        let shape = CursorShapeData {
            kind: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            width: 8,
            height: 4,
            pitch: 1,
            hot_x: 0,
            hot_y: 0,
            data: vec![0x20, 0xFF, 0xFF, 0x00],
        };
        let mut pixels = vec![40u8; 8 * 3 * 4];
        let pos = CursorPosition {
            x: 2,
            y: 2,
            visible: true,
        };
        assert!(composite_cursor(
            &mut pixels,
            32,
            8,
            3,
            Some(&shape),
            &pos
        ));
        // Row 2, screen x=2 (shape x=0): AND=0 XOR=1 -> white.
        let i = 2 * 32 + 2 * 4;
        assert_eq!(&pixels[i..i + 3], &[255, 255, 255]);
        // Row 2, screen x=4 (shape x=2): AND=1 XOR=1 -> invert.
        let i = 2 * 32 + 4 * 4;
        assert_eq!(&pixels[i..i + 3], &[215, 215, 215]);
        // Out-of-bounds cursor rows must not modify anything or panic.
        let pos = CursorPosition {
            x: 100,
            y: 100,
            visible: true,
        };
        assert!(!composite_cursor(
            &mut pixels,
            32,
            8,
            3,
            Some(&shape),
            &pos
        ));
    }

    #[test]
    fn hidden_cursor_is_not_composited() {
        let shape = CursorShapeData {
            kind: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            width: 1,
            height: 1,
            pitch: 4,
            hot_x: 0,
            hot_y: 0,
            data: vec![255, 255, 255, 255],
        };
        let before = vec![7u8; 16];
        let mut pixels = before.clone();
        let pos = CursorPosition {
            x: 0,
            y: 0,
            visible: false,
        };
        assert!(!composite_cursor(
            &mut pixels,
            16,
            2,
            2,
            Some(&shape),
            &pos
        ));
        assert_eq!(pixels, before);
    }

    #[test]
    fn capture_probe_primary_display() {
        match DesktopCapture::new() {
            Ok(mut capture) => {
                let info = capture.info().clone();
                println!(
                    "capture: {}x{} adapter='{}' rotation_identity={}",
                    info.width, info.height, info.adapter_name, info.rotation_identity
                );
                let mut pixels = 0usize;
                let mut seen = false;
                for _ in 0..12 {
                    match capture.next_frame(Duration::from_millis(50), |bgra, pitch, w, h| {
                        pixels = bgra.len();
                        assert!(pitch >= w * 4);
                        assert_eq!(bgra.len(), pitch * h);
                    }) {
                        Ok(true) => {
                            seen = true;
                            break;
                        }
                        Ok(false) => continue,
                        Err(error) => panic!("capture failed: {error}"),
                    }
                }
                println!("capture frame seen={seen} bytes={pixels}");
                assert!(pixels > 0 || !seen);
            }
            Err(error) => {
                // Headless CI sessions / locked workstations cannot duplicate
                // the desktop; the real interactive host has a frame.
                println!("capture unavailable in this session: {error}");
            }
        }
    }
}
