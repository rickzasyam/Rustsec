//! The connection to the graphics card, shared by everything that handles pictures.

use anyhow::{anyhow, Context, Result};
use std::ffi::c_void;
use std::mem::transmute;
use windows::core::{s, w, Interface, PCSTR};
use windows::Win32::Graphics::Direct3D::{Fxc::D3DCompile, ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

#[derive(Clone)]
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

impl Gpu {
    pub fn new() -> Result<Self> {
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let (device, context) = (device.context("no graphics card")?, context.context("no graphics card")?);
            // Media Foundation uses the card from its own threads.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            // Our small jobs go before the frames of a game that keeps the card busy.
            let _ = device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(7);
            Ok(Self { device, context })
        }
    }

    /// NVIDIA's cards doze off between small jobs, and then a picture takes twice as long. As long as
    /// this device exists they keep their full speed, as for games with Reflex. Returns whether it is
    /// such a card. The numbers are from NVIDIA's public nvapi.h and nvapi_interface.h.
    pub fn stay_awake(&self) -> bool {
        #[repr(C)]
        struct SleepMode {
            version: u32,
            low_latency: u8,
            boost: u8,
            interval_us: u32,
            others: [u8; 32],
        }
        let version = size_of::<SleepMode>() as u32 | 1 << 16;
        let mode = SleepMode { version, low_latency: 0, boost: 1, interval_us: 0, others: [0; 32] };
        unsafe {
            let library = LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32);
            let Some(find) = library.ok().and_then(|l| GetProcAddress(l, s!("nvapi_QueryInterface"))) else { return false };
            let find: unsafe extern "C" fn(u32) -> *const c_void = transmute(find);
            let initialize: Option<unsafe extern "C" fn() -> i32> = transmute(find(0x0150_E828));
            let set_sleep_mode: Option<unsafe extern "C" fn(*mut c_void, *const SleepMode) -> i32> = transmute(find(0xAC1C_A9E0));
            let (Some(initialize), Some(set_sleep_mode)) = (initialize, set_sleep_mode) else { return false };
            initialize() == 0 && set_sleep_mode(self.device.as_raw(), &mode) == 0
        }
    }

    /// `pixels` are rows without gaps.
    pub fn texture(&self, size: (u32, u32), format: DXGI_FORMAT, bind: D3D11_BIND_FLAG, pixels: Option<&[u8]>) -> Result<ID3D11Texture2D> {
        self.make_texture(size, format, D3D11_USAGE_DEFAULT, bind.0 as u32, 0, pixels)
    }

    /// A texture the processor can read.
    pub fn readable(&self, size: (u32, u32), format: DXGI_FORMAT) -> Result<ID3D11Texture2D> {
        self.make_texture(size, format, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32, None)
    }

    fn make_texture(&self, (width, height): (u32, u32), format: DXGI_FORMAT, usage: D3D11_USAGE, bind: u32, access: u32, pixels: Option<&[u8]>) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: usage,
            BindFlags: bind,
            CPUAccessFlags: access,
            MiscFlags: 0,
        };
        let init = pixels.map(|p| D3D11_SUBRESOURCE_DATA {
            pSysMem: p.as_ptr().cast(),
            SysMemPitch: p.len() as u32 / height,
            SysMemSlicePitch: 0,
        });
        let mut texture = None;
        unsafe { self.device.CreateTexture2D(&desc, init.as_ref().map(|i| i as *const _), Some(&mut texture))? };
        texture.context("no texture")
    }

    pub fn view(&self, texture: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView> {
        let mut view = None;
        unsafe { self.device.CreateShaderResourceView(texture, None, Some(&mut view))? };
        view.context("no view")
    }

    /// Hands `read` the memory of a readable resource and the length of its rows.
    pub fn map<T>(&self, resource: &ID3D11Resource, read: impl FnOnce(*const u8, usize) -> T) -> Result<T> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context.Map(resource, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let result = read(mapped.pData.cast(), mapped.RowPitch as usize);
            self.context.Unmap(resource, 0);
            Ok(result)
        }
    }

    /// The whole picture as BGRA rows without gaps.
    pub fn pixels(&self, texture: &ID3D11Texture2D) -> Result<Vec<u8>> {
        let mut desc = Default::default();
        unsafe { texture.GetDesc(&mut desc) };
        let copy = self.readable((desc.Width, desc.Height), desc.Format)?;
        unsafe { self.context.CopyResource(&copy, texture) };
        self.map(&copy.cast()?, |data, pitch| {
            (0..desc.Height as usize)
                .flat_map(|y| unsafe { std::slice::from_raw_parts(data.add(y * pitch), desc.Width as usize * 4) })
                .copied()
                .collect()
        })
    }
}

pub fn compile(source: &str, entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    let bytes = |b: &ID3DBlob| unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()).to_vec() };
    let result = unsafe {
        D3DCompile(source.as_ptr().cast(), source.len(), s!("rustsec"), None, None, entry, target, 0, 0, &mut code, Some(&mut errors))
    };
    match (result, code) {
        (Ok(()), Some(code)) => Ok(bytes(&code)),
        (e, _) => Err(anyhow!("shader: {e:?} {}", errors.map_or(String::new(), |b| String::from_utf8_lossy(&bytes(&b)).into_owned()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_by_nvidia_agrees_to_stay_awake() {
        let Ok(gpu) = Gpu::new() else { return };
        let maker = unsafe { gpu.device.cast::<IDXGIDevice>().unwrap().GetAdapter().unwrap().GetDesc().unwrap().VendorId };
        assert_eq!(gpu.stay_awake(), maker == 0x10DE);
    }
}
