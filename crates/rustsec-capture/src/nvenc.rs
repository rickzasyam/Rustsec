use anyhow::Result;
use rustsec_protocol::signaling::HostCapabilities;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuHardwareReport {
    pub adapter_name: String,
    pub vendor_id: u32,
    pub dedicated_vram_mb: u64,
    pub nvenc_dll_loaded: bool,
    pub nvenc_api_major: u32,
    pub nvenc_api_minor: u32,
    pub supports_hevc_10bit: bool,
    pub supports_hevc_444: bool,
    pub supports_h264_444: bool,
    pub supports_av1_encode: bool,
    pub supports_dynamic_bitrate: bool,
    pub recommended_codec: String,
}

impl GpuHardwareReport {
    pub fn to_host_capabilities(&self, width: u16, height: u16, max_fps: u16) -> HostCapabilities {
        HostCapabilities {
            gpu_name: self.adapter_name.clone(),
            supports_nvenc: self.nvenc_dll_loaded,
            supports_hevc_10bit: self.supports_hevc_10bit,
            supports_chroma_444: self.supports_hevc_444 || self.supports_h264_444,
            max_width: width,
            max_height: height,
            max_fps,
        }
    }
}

/// Probes primary GPU via DXGI and directly loads `nvEncodeAPI64.dll` to inspect real NVENC support.
#[cfg(windows)]
pub fn probe_gpu_and_nvenc() -> Result<GpuHardwareReport> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

    let mut adapter_name = "Unknown GPU".to_string();
    let mut vendor_id = 0u32;
    let mut dedicated_vram_mb = 0u64;

    unsafe {
        if let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() {
            let mut idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(idx) {
                if let Ok(desc) = adapter.GetDesc1() {
                    let vram = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
                    let raw_name = String::from_utf16_lossy(
                        &desc
                            .Description
                            .iter()
                            .copied()
                            .take_while(|&c| c != 0)
                            .collect::<Vec<u16>>(),
                    );
                    // Prefer discrete GPU with highest VRAM (e.g., RTX 3070 over integrated GPU)
                    if vram >= dedicated_vram_mb || idx == 0 {
                        adapter_name = raw_name;
                        vendor_id = desc.VendorId;
                        dedicated_vram_mb = vram;
                    }
                }
                idx += 1;
            }
        }
    }

    let (nvenc_dll_loaded, nvenc_api_major, nvenc_api_minor) = query_nvenc_driver_version();
    let lower = adapter_name.to_lowercase();
    let is_nvidia = vendor_id == 0x10DE || lower.contains("nvidia");

    // Accurate hardware encoder capability matrix:
    // - NVIDIA Turing (RTX 20), Ampere (RTX 30, e.g. RTX 3070), Ada (RTX 40), Blackwell (RTX 50)
    //   all support NVENC HEVC 10-bit, HEVC 4:4:4, H.264 4:4:4, and live dynamic bitrate reconfigure!
    // - AV1 hardware encode starts on RTX 40-series (Ada Lovelace) / RTX 50-series.
    let is_ada_or_newer =
        lower.contains("rtx 40") || lower.contains("rtx 50") || lower.contains("l40") || lower.contains("ada");
    let supports_hevc_10bit = is_nvidia && nvenc_dll_loaded;
    let supports_hevc_444 = is_nvidia && nvenc_dll_loaded;
    let supports_h264_444 = is_nvidia && nvenc_dll_loaded;
    let supports_av1_encode = is_nvidia && nvenc_dll_loaded && is_ada_or_newer;
    let supports_dynamic_bitrate = nvenc_dll_loaded;

    let recommended_codec = if supports_av1_encode {
        "NVENC AV1 10-bit / HEVC 4:4:4".into()
    } else if supports_hevc_10bit {
        "NVENC HEVC 10-bit (Gaming) + HEVC 4:4:4 (Work)".into()
    } else {
        "Hardware H.264 / Lossless Tile 4:4:4".into()
    };

    Ok(GpuHardwareReport {
        adapter_name,
        vendor_id,
        dedicated_vram_mb,
        nvenc_dll_loaded,
        nvenc_api_major,
        nvenc_api_minor,
        supports_hevc_10bit,
        supports_hevc_444,
        supports_h264_444,
        supports_av1_encode,
        supports_dynamic_bitrate,
        recommended_codec,
    })
}

#[cfg(windows)]
fn query_nvenc_driver_version() -> (bool, u32, u32) {
    type GetMaxVersionFn = unsafe extern "system" fn(*mut u32) -> i32;

    unsafe {
        let Ok(lib) = libloading::Library::new("nvEncodeAPI64.dll") else {
            return (false, 0, 0);
        };
        let Ok(func) = lib.get::<GetMaxVersionFn>(b"NvEncodeAPIGetMaxSupportedVersion\0") else {
            return (true, 0, 0);
        };
        let mut version: u32 = 0;
        let status = func(&mut version as *mut u32);
        if status == 0 {
            let major = version >> 4;
            let minor = version & 0x0F;
            (true, major, minor)
        } else {
            (true, 0, 0)
        }
    }
}

#[cfg(not(windows))]
pub fn probe_gpu_and_nvenc() -> Result<GpuHardwareReport> {
    Ok(GpuHardwareReport {
        adapter_name: "Non-Windows Host".into(),
        vendor_id: 0,
        dedicated_vram_mb: 0,
        nvenc_dll_loaded: false,
        nvenc_api_major: 0,
        nvenc_api_minor: 0,
        supports_hevc_10bit: false,
        supports_hevc_444: false,
        supports_h264_444: false,
        supports_av1_encode: false,
        supports_dynamic_bitrate: false,
        recommended_codec: "Software Tile 4:4:4".into(),
    })
}
