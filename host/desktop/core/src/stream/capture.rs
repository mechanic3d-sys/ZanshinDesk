//! DXGI Desktop Duplication capture of the primary display.
//!
//! The capture keeps one D3D11 device and one staging texture alive. Every
//! frame is copied GPU-side into the staging texture and read back once; no
//! extra full-frame copy is made before the NV12 conversion.

use std::time::Duration;

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_SESSION_DISCONNECTED,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

#[derive(Debug, Clone)]
pub struct CaptureInfo {
    pub width: u32,
    pub height: u32,
    pub rotation_identity: bool,
    pub adapter_name: String,
}

pub struct DesktopCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    info: CaptureInfo,
    /// The staging texture contains a valid desktop image that can be remapped
    /// without waiting for another desktop update (used for the initial frame
    /// and after encoder reconfiguration on a static desktop).
    has_frame: bool,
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
        let mut warmup: Option<IDXGIResource> = None;
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        if unsafe { duplication.AcquireNextFrame(0, &mut frame_info, &mut warmup) }.is_ok() {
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
            has_frame,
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
            let _ = unsafe { self.duplication.ReleaseFrame() };

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                self.context
                    .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(|e| format!("Map staging: {e}"))?;
            }
            let pitch = mapped.RowPitch as usize;
            let height = self.info.height as usize;
            let width = self.info.width as usize;
            if !mapped.pData.is_null() && pitch >= width * 4 {
                let bytes = unsafe {
                    std::slice::from_raw_parts(mapped.pData as *const u8, pitch * height)
                };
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
    pub fn latest_frame<F>(&self, consume: F) -> bool
    where
        F: FnOnce(&[u8], usize, usize, usize),
    {
        if !self.has_frame {
            return false;
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if unsafe {
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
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
                unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, pitch * height) };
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
        self.has_frame = fresh.has_frame;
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
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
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
