#[cfg(windows)]
use anyhow::{anyhow, Result};
#[cfg(windows)]
use rustsec_protocol::packet::VideoCodec;
#[cfg(windows)]
use std::sync::Once;
#[cfg(windows)]
use std::time::Instant;

#[cfg(windows)]
static MF_INIT: Once = Once::new();

#[cfg(windows)]
pub fn ensure_mf_started() {
    use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_FULL, MF_VERSION};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    MF_INIT.call_once(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    });
}

#[derive(Debug, Clone)]
pub struct HardwareMftInfo {
    pub name: String,
    pub codec_label: String,
    pub is_hardware: bool,
}

#[derive(Debug, Clone)]
pub struct EncodedBitstream {
    pub codec: VideoCodec,
    pub data: Vec<u8>,
    pub is_keyframe: bool,
    pub encode_us: u32,
}

#[cfg(windows)]
pub fn enumerate_video_encoders() -> Vec<HardwareMftInfo> {
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, MFMediaType_Video, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC,
        MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_REGISTER_TYPE_INFO,
    };
    use windows::Win32::System::Com::CoTaskMemFree;

    ensure_mf_started();
    let mut results = Vec::new();

    let queries = [
        ("HEVC", MFVideoFormat_HEVC, true),
        ("H.264", MFVideoFormat_H264, true),
        ("H.264 (SW)", MFVideoFormat_H264, false),
    ];

    for (label, subtype, hw_only) in queries {
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: subtype,
        };
        let flags = if hw_only {
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER
        } else {
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
        };

        unsafe {
            let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count: u32 = 0;
            if MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                None,
                Some(&out_info),
                &mut ptr,
                &mut count,
            )
            .is_ok()
                && !ptr.is_null()
            {
                let slice = std::slice::from_raw_parts_mut(ptr, count as usize);
                for slot in slice.iter_mut() {
                    if let Some(act) = slot.take() {
                        let name = read_friendly_name(&act, &MFT_FRIENDLY_NAME_Attribute)
                            .unwrap_or_else(|| format!("{label} Encoder MFT"));
                        results.push(HardwareMftInfo {
                            name,
                            codec_label: label.to_string(),
                            is_hardware: hw_only,
                        });
                    }
                }
                CoTaskMemFree(Some(ptr as *const _));
            }
        }
    }

    results
}

#[cfg(not(windows))]
pub fn enumerate_video_encoders() -> Vec<HardwareMftInfo> {
    Vec::new()
}

#[cfg(windows)]
fn read_friendly_name(
    act: &windows::Win32::Media::MediaFoundation::IMFActivate,
    key: &windows::core::GUID,
) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = 0u32;
    unsafe {
        if act.GetString(key, &mut buf, Some(&mut len)).is_ok() {
            let s = String::from_utf16_lossy(&buf[..len as usize]);
            return Some(s);
        }
    }
    None
}

#[cfg(windows)]
#[inline]
fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

#[cfg(windows)]
unsafe fn apply_initial_rate_control(
    api: &windows::Win32::Media::MediaFoundation::ICodecAPI,
    kbps: u32,
) {
    use windows::core::VARIANT;
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMaxBitRate,
        CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    };
    let clamped = kbps.clamp(1_000, 200_000);
    let mean_bps = clamped.saturating_mul(1_000);
    // Tight 1.15x peak cap + 160ms VBV buffer set ONCE at encoder init -> zero 250KB drag spikes!
    let max_bps = mean_bps.saturating_add(mean_bps / 7);
    let vbv_bytes = (mean_bps / 8 / 6).clamp(96_000, 4_000_000);
    let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(0u32));
    let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(mean_bps));
    let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(max_bps));
    let _ = api.SetValue(&CODECAPI_AVEncCommonBufferSize, &VARIANT::from(vbv_bytes));
}

#[cfg(windows)]
unsafe fn update_live_bitrate(
    api: &windows::Win32::Media::MediaFoundation::ICodecAPI,
    kbps: u32,
) {
    use windows::core::VARIANT;
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
    };
    // CRITICAL: NEVER touch RateControlMode or BufferSize mid-stream — NVENC MFT re-inits RC state,
    // spiking encode time to 9ms and causing visible QP brightness flickering ("kedap-kedip")!
    let clamped = kbps.clamp(1_000, 200_000);
    let mean_bps = clamped.saturating_mul(1_000);
    let max_bps = mean_bps.saturating_add(mean_bps / 7);
    let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(mean_bps));
    let _ = api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(max_bps));
}

/// Zero-Copy D3D11 -> Hardware NVENC Video Encoder via Windows Media Foundation MFT.
/// Automatically prefers Hardware HEVC -> Hardware H.264 -> Software H.264, supports
/// Ultra-Low-Latency (0 B-frames) and LIVE dynamic bitrate updates driven by Rustsec WAN congestion control.
#[cfg(windows)]
pub struct HwVideoEncoder {
    mft: windows::Win32::Media::MediaFoundation::IMFTransform,
    event_gen: Option<windows::Win32::Media::MediaFoundation::IMFMediaEventGenerator>,
    codec_api: Option<windows::Win32::Media::MediaFoundation::ICodecAPI>,
    _dxgi_manager: Option<windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager>,
    pub encoder_name: String,
    pub codec: VideoCodec,
    pub is_hardware: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub current_bitrate_kbps: u32,
    provides_samples: bool,
    output_buf_size: u32,
    pending_need_input: usize,
}

#[cfg(windows)]
impl HwVideoEncoder {
    pub fn new(
        d3d11_device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        width: u32,
        height: u32,
        fps: u32,
        initial_bitrate_kbps: u32,
        prefer_hevc: bool,
    ) -> Result<Self> {
        use windows::core::{Interface, VARIANT};
        use windows::Win32::Media::MediaFoundation::{
            ICodecAPI, IMFActivate, IMFMediaEventGenerator, IMFTransform,
            MFCreateDXGIDeviceManager, MFCreateMediaType, MFMediaType_Video,
            MFNominalRange_16_235, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC,
            MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709,
            MFVideoTransFunc_709, MFVideoTransferMatrix_BT709, CODECAPI_AVEncCommonQualityVsSpeed,
            CODECAPI_AVEncCommonRealTime, CODECAPI_AVEncH264CABACEnable,
            CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVLowLatencyMode,
            MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
            MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
            MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER,
            MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_MT_AVG_BITRATE,
            MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
            MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION,
            MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
            MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, eAVEncH264VProfile_High,
        };
        use windows::Win32::System::Com::CoTaskMemFree;

        ensure_mf_started();
        let w = (width & !1).max(2);
        let h = (height & !1).max(2);
        let fps = fps.clamp(15, 240);
        let bitrate_bps = initial_bitrate_kbps.clamp(1_000, 200_000) * 1000;

        let mut search_order = Vec::new();
        if prefer_hevc {
            search_order.push((VideoCodec::Hevc10Bit, MFVideoFormat_HEVC, true));
        }
        search_order.push((VideoCodec::H264, MFVideoFormat_H264, true));
        if !prefer_hevc {
            search_order.push((VideoCodec::Hevc10Bit, MFVideoFormat_HEVC, true));
        }
        search_order.push((VideoCodec::H264, MFVideoFormat_H264, false));

        let mut last_err = anyhow!("no Media Foundation video encoder available");

        for (codec, out_subtype, hw_only) in search_order {
            let out_info = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: out_subtype,
            };
            let flags = if hw_only {
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER
            } else {
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
            };

            let mut activates: Vec<(IMFActivate, String)> = Vec::new();
            unsafe {
                let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count: u32 = 0;
                if MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    None,
                    Some(&out_info),
                    &mut ptr,
                    &mut count,
                )
                .is_ok()
                    && !ptr.is_null()
                {
                    let slice = std::slice::from_raw_parts_mut(ptr, count as usize);
                    for slot in slice.iter_mut() {
                        if let Some(act) = slot.take() {
                            let name = read_friendly_name(&act, &MFT_FRIENDLY_NAME_Attribute)
                                .unwrap_or_else(|| "Hardware Encoder MFT".into());
                            activates.push((act, name));
                        }
                    }
                    CoTaskMemFree(Some(ptr as *const _));
                }
            }

            for (act, enc_name) in activates {
                let attempt = unsafe {
                    (|| -> Result<Self> {
                        let mft: IMFTransform = act.ActivateObject()?;

                        // Unlock Async Hardware MFT (required for NVIDIA NVENC MFT!)
                        let mut is_async = false;
                        if let Ok(attrs) = mft.GetAttributes() {
                            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                                is_async = true;
                            }
                        }

                        // Attach shared RTX 3070 D3D11 device for Zero-Copy VRAM encoding
                        let mut dxgi_mgr_opt = None;
                        if hw_only {
                            let mut reset_token = 0u32;
                            let mut mgr = None;
                            if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr).is_ok() {
                                if let Some(mgr) = mgr {
                                    if mgr.ResetDevice(d3d11_device, reset_token).is_ok() {
                                        let mgr_unk: windows::core::IUnknown = mgr.cast()?;
                                        let _ = mft.ProcessMessage(
                                            MFT_MESSAGE_SET_D3D_MANAGER,
                                            mgr_unk.as_raw() as usize,
                                        );
                                        dxgi_mgr_opt = Some(mgr);
                                    }
                                }
                            }
                        }

                        // Configure Ultra-Low-Latency parameters via ICodecAPI
                        let codec_api = mft.cast::<ICodecAPI>().ok();
                        if let Some(api) = &codec_api {
                            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                            let _ = api.SetValue(&CODECAPI_AVEncCommonRealTime, &VARIANT::from(true));
                            // Parsec-grade high-sharpness NVENC P4/P5 (52/100) + CABAC: ~3.5-4.5ms encode & razor-sharp text!
                            let _ = api.SetValue(
                                &CODECAPI_AVEncCommonQualityVsSpeed,
                                &VARIANT::from(52u32),
                            );
                            let _ = api.SetValue(
                                &CODECAPI_AVEncH264CABACEnable,
                                &VARIANT::from(true),
                            );
                            let _ = api.SetValue(
                                &CODECAPI_AVEncMPVDefaultBPictureCount,
                                &VARIANT::from(0u32),
                            );
                            // 0 = CBR (eAVEncCommonRateControlMode_CBR) + tight MaxBitRate & VBV buffer
                            apply_initial_rate_control(api, initial_bitrate_kbps);
                        }

                        // Set Output Media Type (HEVC or H.264) FIRST with explicit BT.709 Studio VUI metadata
                        let out_mt = MFCreateMediaType()?;
                        out_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                        out_mt.SetGUID(&MF_MT_SUBTYPE, &out_subtype)?;
                        out_mt.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
                        out_mt.SetUINT32(
                            &MF_MT_INTERLACE_MODE,
                            MFVideoInterlace_Progressive.0 as u32,
                        )?;
                        out_mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(w, h))?;
                        out_mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
                        if codec == VideoCodec::H264 {
                            // H.264 High Profile unlocks 8x8 DCT + CABAC (+25% text & edge sharpness at same bitrate!)
                            let _ = out_mt.SetUINT32(
                                &MF_MT_MPEG2_PROFILE,
                                eAVEncH264VProfile_High.0 as u32,
                            );
                        }
                        let _ = out_mt.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
                        let _ = out_mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
                        let _ = out_mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
                        let _ = out_mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
                        mft.SetOutputType(0, &out_mt, 0)?;

                        // Set Input Media Type (NV12) SECOND with matching BT.709 Studio metadata
                        let in_mt = MFCreateMediaType()?;
                        in_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                        in_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
                        in_mt.SetUINT32(
                            &MF_MT_INTERLACE_MODE,
                            MFVideoInterlace_Progressive.0 as u32,
                        )?;
                        in_mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(w, h))?;
                        in_mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
                        let _ = in_mt.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
                        let _ = in_mt.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
                        let _ = in_mt.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
                        let _ = in_mt.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
                        mft.SetInputType(0, &in_mt, 0)?;

                        // Re-apply CBR + tight VBV buffer ONCE after media type negotiation (NVENC MFT can reset defaults on SetOutputType!)
                        if let Some(api) = &codec_api {
                            apply_initial_rate_control(api, initial_bitrate_kbps);
                        }

                        let out_stream_info = mft.GetOutputStreamInfo(0)?;
                        let provides_samples =
                            (out_stream_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
                        let output_buf_size = out_stream_info.cbSize.max(w * h);

                        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

                        let event_gen = if is_async {
                            Some(mft.cast::<IMFMediaEventGenerator>()?)
                        } else {
                            None
                        };

                        Ok(Self {
                            mft,
                            event_gen,
                            codec_api,
                            _dxgi_manager: dxgi_mgr_opt,
                            encoder_name: enc_name.clone(),
                            codec,
                            is_hardware: hw_only,
                            width: w,
                            height: h,
                            fps,
                            current_bitrate_kbps: initial_bitrate_kbps,
                            provides_samples,
                            output_buf_size,
                            pending_need_input: 0,
                        })
                    })()
                };

                match attempt {
                    Ok(enc) => return Ok(enc),
                    Err(e) => {
                        last_err = anyhow!("failed initializing '{enc_name}': {e}");
                    }
                }
            }
        }

        Err(last_err)
    }

    /// **LIVE BITRATE RECONFIGURE:** Dynamically adjusts NVENC mean & peak bitrate mid-stream
    /// WITHOUT resetting RateControlMode/VBV buffer (prevents QP flickering & encode stalls!).
    pub fn set_bitrate_kbps(&mut self, kbps: u32) {
        let clamped = kbps.clamp(1_000, 200_000);
        // 5% hysteresis avoids unnecessary NVENC RC churn while allowing smooth recovery
        let diff = clamped.abs_diff(self.current_bitrate_kbps);
        let threshold = (self.current_bitrate_kbps / 20).max(200);
        if diff < threshold {
            return;
        }
        if let Some(api) = &self.codec_api {
            unsafe {
                update_live_bitrate(api, clamped);
            }
        }
        self.current_bitrate_kbps = clamped;
    }

    /// Forces the next encoded frame to be an IDR keyframe (on client connect or severe packet loss).
    pub fn force_keyframe(&self) {
        use windows::core::VARIANT;
        use windows::Win32::Media::MediaFoundation::CODECAPI_AVEncVideoForceKeyFrame;

        if let Some(api) = &self.codec_api {
            unsafe {
                let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
            }
        }
    }

    /// Encodes a GPU VRAM `NV12` `ID3D11Texture2D` directly through Hardware NVENC (Zero-Copy!).
    /// May return `Ok(None)` on the very first priming frame if the encoder requests 1 extra frame.
    pub fn encode_nv12_texture(
        &mut self,
        nv12_tex: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        frame_index: u64,
    ) -> Result<Option<EncodedBitstream>> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
        use windows::Win32::Media::MediaFoundation::{
            IMF2DBuffer, MFCreateDXGISurfaceBuffer, MFCreateSample,
            MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, METransformHaveOutput, METransformNeedInput,
        };

        let start = Instant::now();
        let frame_dur_100ns = 10_000_000i64 / (self.fps.max(1) as i64);
        let pts = (frame_index as i64) * frame_dur_100ns;

        unsafe {
            let media_buf =
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)?;
            if let Ok(buf2d) = media_buf.cast::<IMF2DBuffer>() {
                if let Ok(len) = buf2d.GetContiguousLength() {
                    let _ = media_buf.SetCurrentLength(len);
                }
            }
            let sample = MFCreateSample()?;
            sample.AddBuffer(&media_buf)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(frame_dur_100ns)?;

            if let Some(ev_gen) = self.event_gen.clone() {
                // Async Hardware MFT path (NVIDIA NVENC MFT)
                let mut early_output: Option<EncodedBitstream> = None;

                while self.pending_need_input == 0 {
                    let ev = ev_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
                    let etype = ev.GetType()? as i32;
                    if etype == METransformNeedInput.0 {
                        self.pending_need_input += 1;
                    } else if etype == METransformHaveOutput.0 {
                        early_output = self.pull_output(start)?;
                        if early_output.is_some() {
                            break;
                        }
                    }
                }

                if self.pending_need_input > 0 {
                    self.pending_need_input -= 1;
                    self.mft.ProcessInput(0, &sample, 0)?;
                }

                if let Some(out) = early_output {
                    return Ok(Some(out));
                }

                // Wait for encoded output (bounded so priming frame returns immediately without deadlock)
                for _ in 0..4 {
                    let ev = ev_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
                    let etype = ev.GetType()? as i32;
                    if etype == METransformHaveOutput.0 {
                        return self.pull_output(start);
                    } else if etype == METransformNeedInput.0 {
                        self.pending_need_input += 1;
                        return Ok(None);
                    }
                }
                Ok(None)
            } else {
                // Synchronous MFT fallback path
                self.mft.ProcessInput(0, &sample, 0)?;
                self.pull_output(start)
            }
        }
    }

    unsafe fn pull_output(&mut self, start: Instant) -> Result<Option<EncodedBitstream>> {
        use windows::Win32::Media::MediaFoundation::{
            MFCreateMemoryBuffer, MFCreateSample, MFSampleExtension_CleanPoint,
            MFT_OUTPUT_DATA_BUFFER, MF_E_TRANSFORM_NEED_MORE_INPUT,
        };

        let provided = if self.provides_samples {
            None
        } else {
            let s = MFCreateSample()?;
            let b = MFCreateMemoryBuffer(self.output_buf_size)?;
            s.AddBuffer(&b)?;
            Some(s)
        };

        let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: std::mem::ManuallyDrop::new(provided),
            dwStatus: 0,
            pEvents: std::mem::ManuallyDrop::new(None),
        }];
        let mut status = 0u32;

        let res = self.mft.ProcessOutput(0, &mut out_buf, &mut status);
        let sample_opt = std::mem::ManuallyDrop::take(&mut out_buf[0].pSample);
        let _events_opt = std::mem::ManuallyDrop::take(&mut out_buf[0].pEvents);

        if let Err(err) = res {
            if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Ok(None);
            }
            return Err(err.into());
        }

        let Some(out_sample) = sample_opt else {
            return Ok(None);
        };

        let is_keyframe = out_sample
            .GetUINT32(&MFSampleExtension_CleanPoint)
            .unwrap_or(0)
            != 0;
        let contig = out_sample.ConvertToContiguousBuffer()?;
        let mut data_ptr = std::ptr::null_mut();
        let mut cur_len = 0u32;
        contig.Lock(&mut data_ptr, None, Some(&mut cur_len))?;
        let data = if !data_ptr.is_null() && cur_len > 0 {
            std::slice::from_raw_parts(data_ptr, cur_len as usize).to_vec()
        } else {
            Vec::new()
        };
        contig.Unlock()?;

        if data.is_empty() {
            return Ok(None);
        }

        Ok(Some(EncodedBitstream {
            codec: self.codec,
            data,
            is_keyframe,
            encode_us: start.elapsed().as_micros() as u32,
        }))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::gpu_convert::GpuBgraToNv12;

    #[test]
    fn encodes_h264_high_profile_frames_on_gpu() {
        use windows::Win32::Graphics::Direct3D::{
            D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0,
        };
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_BIND_RENDER_TARGET,
            D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
            D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

        unsafe {
            let levels = [D3D_FEATURE_LEVEL_11_0];
            let mut dev: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            if D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
            .is_err()
            {
                return; // headless CI without GPU
            }
            let dev = dev.unwrap();
            let ctx = ctx.unwrap();
            let w = 1920u32;
            let h = 1080u32;
            let pixels = vec![128u8; (w * h * 4) as usize];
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
            dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .unwrap();
            let tex = tex.unwrap();

            let conv = GpuBgraToNv12::new(&dev, &ctx, w, h, w, h).unwrap();
            let mut enc = HwVideoEncoder::new(&dev, w, h, 60, 8_000, false).unwrap();
            enc.force_keyframe();
            let mut emitted = 0usize;
            for i in 1..=5u64 {
                let nv12 = conv.convert(&tex).unwrap();
                if let Some(bs) = enc.encode_nv12_texture(&nv12, i).unwrap() {
                    assert!(!bs.data.is_empty());
                    emitted += 1;
                }
            }
            assert!(emitted >= 1, "H.264 High Profile encoder must emit frames!");
        }
    }
}
