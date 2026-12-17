use anyhow::{anyhow, Result};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 pixel buffer (width * height * 4 bytes) ready for fallback codec or preview.
    pub rgba: Vec<u8>,
    pub capture_us: u32,
}

#[cfg(windows)]
pub struct DxgiCapturer {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    duplication: windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication,
    staging: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    gpu_copy_tex: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    pub width: u32,
    pub height: u32,
}

#[cfg(windows)]
impl DxgiCapturer {
    /// Initializes zero-copy Windows DXGI Desktop Duplication on monitor `output_index` (0 = primary),
    /// with D3D11 video + multithread protection enabled for direct NVENC Media Foundation sharing.
    pub fn new(output_index: u32) -> Result<Self> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D::{
            D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0,
        };
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            D3D11_SDK_VERSION,
        };
        use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIOutput1};

        unsafe {
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;

            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;

            let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned null device"))?;
            let context =
                context.ok_or_else(|| anyhow!("D3D11CreateDevice returned null context"))?;

            // Enable multithread protection so IMFDXGIDeviceManager + Hardware NVENC MFT can share this GPU device
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dxgi_device: IDXGIDevice = device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let output = adapter.EnumOutputs(output_index)?;
            let output_desc = output.GetDesc()?;
            let width = (output_desc.DesktopCoordinates.right
                - output_desc.DesktopCoordinates.left) as u32;
            let height = (output_desc.DesktopCoordinates.bottom
                - output_desc.DesktopCoordinates.top) as u32;

            let output1: IDXGIOutput1 = output.cast()?;
            let duplication = output1.DuplicateOutput(&device)?;

            Ok(Self {
                device,
                context,
                duplication,
                staging: None,
                gpu_copy_tex: None,
                width,
                height,
            })
        }
    }

    pub fn device(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11Device {
        &self.device
    }

    pub fn context(&self) -> &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext {
        &self.context
    }

    fn ensure_gpu_copy(
        &mut self,
        desc: &windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC,
    ) -> Result<()> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT,
        };

        if self.gpu_copy_tex.is_some() && self.width == desc.Width && self.height == desc.Height {
            return Ok(());
        }

        let mut tex_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: desc.SampleDesc,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        tex_desc.SampleDesc.Count = 1;
        tex_desc.SampleDesc.Quality = 0;

        unsafe {
            let mut tex = None;
            self.device
                .CreateTexture2D(&tex_desc, None, Some(&mut tex))?;
            self.gpu_copy_tex = tex;
            self.width = desc.Width;
            self.height = desc.Height;
        }
        Ok(())
    }

    /// **ZERO-COPY GPU CAPTURE:**
    /// Acquires the desktop surface directly in RTX 3070 VRAM and copies GPU->GPU into a
    /// persistent BGRA `ID3D11Texture2D` (zero CPU RAM readback!).
    /// Returns `Ok(Some((texture, capture_us)))` when a new frame arrives, or `Ok(None)` on timeout.
    pub fn capture_gpu_texture(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<(windows::Win32::Graphics::Direct3D11::ID3D11Texture2D, u32)>> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
        use windows::Win32::Graphics::Dxgi::{
            DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
        };

        let start = Instant::now();
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;

        let hr = unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
        };

        if let Err(err) = hr {
            if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(None);
            }
            if err.code() == DXGI_ERROR_ACCESS_LOST {
                return Err(anyhow!("DXGI_ERROR_ACCESS_LOST (desktop switched/UAC)"));
            }
            return Err(err.into());
        }

        // CRITICAL: Skip pointer-only updates (AccumulatedFrames == 0) once we have our initial frame!
        // Otherwise moving the mouse on a static desktop blasts 60 redundant full frames/sec and chokes WAN/WSS!
        if frame_info.AccumulatedFrames == 0 && self.gpu_copy_tex.is_some() {
            let _ = unsafe { self.duplication.ReleaseFrame() };
            return Ok(None);
        }

        let res = (|| -> Result<(ID3D11Texture2D, u32)> {
            let desktop_resource =
                resource.ok_or_else(|| anyhow!("DXGI returned empty desktop resource"))?;
            let gpu_tex: ID3D11Texture2D = desktop_resource.cast()?;
            let mut desc = Default::default();
            unsafe { gpu_tex.GetDesc(&mut desc) };

            self.ensure_gpu_copy(&desc)?;
            let dst = self.gpu_copy_tex.as_ref().unwrap().clone();
            unsafe {
                self.context.CopyResource(&dst, &gpu_tex);
            }
            Ok((dst, start.elapsed().as_micros() as u32))
        })();

        let _ = unsafe { self.duplication.ReleaseFrame() };
        res.map(Some)
    }

    /// Returns the last captured GPU texture even if the screen was static (useful for keyframes / benchmarks).
    pub fn last_gpu_texture(&self) -> Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        self.gpu_copy_tex.clone()
    }

    /// Creates a crisp GPU VRAM BGRA test pattern texture matching the monitor resolution
    /// (used by benchmarks when the desktop screen is completely idle).
    pub fn create_test_bgra_texture(
        &self,
    ) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let w = self.width;
        let h = self.height;
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                pixels[i] = ((x * 255) / w.max(1)) as u8;
                pixels[i + 1] = ((y * 255) / h.max(1)) as u8;
                pixels[i + 2] = (((x ^ y) & 0xFF) as u8).saturating_add(40);
                pixels[i + 3] = 255;
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
        }
        tex.ok_or_else(|| anyhow!("failed to create fallback VRAM test texture"))
    }

    fn ensure_staging(
        &mut self,
        desc: &windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC,
    ) -> Result<()> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };

        if self.staging.is_some() && self.width == desc.Width && self.height == desc.Height {
            return Ok(());
        }

        let mut staging_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: desc.SampleDesc,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        staging_desc.SampleDesc.Count = 1;
        staging_desc.SampleDesc.Quality = 0;

        unsafe {
            let mut tex = None;
            self.device
                .CreateTexture2D(&staging_desc, None, Some(&mut tex))?;
            self.staging = tex;
            self.width = desc.Width;
            self.height = desc.Height;
        }
        Ok(())
    }

    /// CPU RGBA capture path (used for optional lossless 4:4:4 LZ4 tile fallback).
    pub fn capture_rgba(&mut self, timeout_ms: u32, downscale: u32) -> Result<Option<CapturedFrame>> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::{
            ID3D11Texture2D, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
        };
        use windows::Win32::Graphics::Dxgi::{
            DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
        };

        let start = Instant::now();
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;

        let hr = unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
        };

        if let Err(err) = hr {
            if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(None);
            }
            if err.code() == DXGI_ERROR_ACCESS_LOST {
                return Err(anyhow!("DXGI_ERROR_ACCESS_LOST (desktop switched/UAC)"));
            }
            return Err(err.into());
        }

        // CRITICAL: Skip pointer-only updates (AccumulatedFrames == 0) once we have our initial frame!
        // Otherwise moving the mouse on a static desktop blasts 60 redundant full frames/sec and chokes WAN/WSS!
        if frame_info.AccumulatedFrames == 0 && self.gpu_copy_tex.is_some() {
            let _ = unsafe { self.duplication.ReleaseFrame() };
            return Ok(None);
        }

        let res = (|| -> Result<CapturedFrame> {
            let desktop_resource =
                resource.ok_or_else(|| anyhow!("DXGI returned empty desktop resource"))?;
            let gpu_tex: ID3D11Texture2D = desktop_resource.cast()?;
            let mut desc = Default::default();
            unsafe { gpu_tex.GetDesc(&mut desc) };

            self.ensure_staging(&desc)?;
            let staging = self.staging.as_ref().unwrap();

            unsafe {
                self.context.CopyResource(staging, &gpu_tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

                let scale = downscale.max(1);
                let out_w = (desc.Width / scale).max(1);
                let out_h = (desc.Height / scale).max(1);
                let mut rgba = vec![0u8; (out_w * out_h * 4) as usize];

                let src_base = mapped.pData as *const u8;
                let row_pitch = mapped.RowPitch as usize;

                for y in 0..out_h {
                    let src_row = src_base.add((y * scale) as usize * row_pitch);
                    let dst_row_offset = (y * out_w * 4) as usize;
                    for x in 0..out_w {
                        let sp = src_row.add((x * scale * 4) as usize);
                        let dp = dst_row_offset + (x * 4) as usize;
                        rgba[dp] = *sp.add(2);
                        rgba[dp + 1] = *sp.add(1);
                        rgba[dp + 2] = *sp;
                        rgba[dp + 3] = 255;
                    }
                }

                self.context.Unmap(staging, 0);

                Ok(CapturedFrame {
                    width: out_w,
                    height: out_h,
                    rgba,
                    capture_us: start.elapsed().as_micros() as u32,
                })
            }
        })();

        let _ = unsafe { self.duplication.ReleaseFrame() };
        res.map(Some)
    }
}
