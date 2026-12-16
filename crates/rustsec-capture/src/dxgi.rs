use anyhow::{anyhow, Result};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 pixel buffer (width * height * 4 bytes) ready for encoding or preview.
    pub rgba: Vec<u8>,
    pub capture_us: u32,
}

#[cfg(windows)]
pub struct DxgiCapturer {
    device: windows::Win32::Graphics::Direct3D11::ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    duplication: windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication,
    staging: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    pub width: u32,
    pub height: u32,
}

#[cfg(windows)]
impl DxgiCapturer {
    /// Initializes zero-copy Windows DXGI Desktop Duplication on monitor `output_index` (0 = primary).
    pub fn new(output_index: u32) -> Result<Self> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D::{
            D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0,
        };
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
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
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;

            let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned null device"))?;
            let context =
                context.ok_or_else(|| anyhow!("D3D11CreateDevice returned null context"))?;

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
                width,
                height,
            })
        }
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

    /// Acquires the next changed desktop frame with `timeout_ms`.
    /// Returns `Ok(None)` if the screen did not change within `timeout_ms` (saving bandwidth in Work Mode!).
    /// `downscale`: 1 = native resolution, 2 = half width & height, 3 = one-third.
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
                        // DXGI desktop surface is BGRA8 -> convert to RGBA8 cleanly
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
