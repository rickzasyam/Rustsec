//! Video encoding on the graphics card (Media Foundation), one picture in and one picture out.

#[cfg(windows)]
use anyhow::{anyhow, Result};
#[cfg(windows)]
use rustsec_protocol::wire::Codec;
#[cfg(windows)]
use std::sync::{mpsc, Arc, Mutex, Once};
#[cfg(windows)]
use std::time::{Duration, Instant};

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
    pub codec: Codec,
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
    let max_bps = mean_bps.saturating_add(mean_bps / 7);
    // How much bigger than the others the picture after a sudden change may get: the next ones wait
    // for it. This can only be set once, so it also counts after the line got slower. With 1/6 s,
    // such a picture took half a second from 30 to 8 Mbps, now 150 ms. Movement looks the same
    // (0.2 dB less); with 1/60 s, scrolling took a quarter more than the line has.
    let vbv_bytes = (mean_bps / 8 / 30).clamp(96_000, 4_000_000);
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

/// An encoder needs a few milliseconds for a picture. One that takes this long never answers again,
/// as after a new start of the graphics driver.
#[cfg(windows)]
const PATIENCE: Duration = Duration::from_secs(3);

/// Ends the wait for an encoder that has gone silent since `busy`. Otherwise nobody could see this
/// PC any more until Rustsec is started anew. Goes on until the answer is dropped.
#[cfg(windows)]
fn watch_over(encoder: windows::Win32::Media::MediaFoundation::IMFShutdown, busy: Arc<Mutex<Option<Instant>>>) -> Result<mpsc::Sender<()>> {
    struct Stop(windows::Win32::Media::MediaFoundation::IMFShutdown);
    // SAFETY: encoders that work on their own can be used from every thread.
    unsafe impl Send for Stop {}
    let (stop, (watched, end)) = (Stop(encoder), mpsc::channel());
    std::thread::Builder::new().name("encoder watch".into()).spawn(move || {
        let stop = stop;
        while end.recv_timeout(Duration::from_millis(500)) == Err(mpsc::RecvTimeoutError::Timeout) {
            if busy.lock().unwrap().is_some_and(|since| since.elapsed() > PATIENCE) {
                let _ = unsafe { stop.0.Shutdown() };
                return;
            }
        }
    })?;
    Ok(watched)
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
    pub codec: Codec,
    pub is_hardware: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub current_bitrate_kbps: u32,
    provides_samples: bool,
    output_buf_size: u32,
    pending_need_input: usize,
    /// Since when it works on a picture.
    busy: Arc<Mutex<Option<Instant>>>,
    _watch: Option<mpsc::Sender<()>>,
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
            CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, CODECAPI_AVLowLatencyMode,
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
            search_order.push((Codec::Hevc, MFVideoFormat_HEVC, true));
        }
        search_order.push((Codec::H264, MFVideoFormat_H264, true));
        if !prefer_hevc {
            search_order.push((Codec::Hevc, MFVideoFormat_HEVC, true));
        }
        search_order.push((Codec::H264, MFVideoFormat_H264, false));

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
                            // The fastest: half the time of the middle setting (3.0 instead of 5.6 ms at 1440p on
                            // an RTX 3070), and at the same bitrate the pictures were only 0.2 dB worse.
                            let _ = api.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &VARIANT::from(0u32));
                            let _ = api.SetValue(
                                &CODECAPI_AVEncH264CABACEnable,
                                &VARIANT::from(true),
                            );
                            let _ = api.SetValue(
                                &CODECAPI_AVEncMPVDefaultBPictureCount,
                                &VARIANT::from(0u32),
                            );
                            // Nothing gets lost on the way, so whole pictures are only sent on request.
                            // This is the longest distance that every maker's encoder can store.
                            let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(65_535u32));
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
                        if codec == Codec::H264 {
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

                        let busy = Arc::new(Mutex::new(None));
                        let _watch = if is_async { Some(watch_over(mft.cast()?, busy.clone())?) } else { None };

                        Ok(Self {
                            busy,
                            _watch,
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
        *self.busy.lock().unwrap() = Some(Instant::now());
        let encoded = self.encode(nv12_tex, frame_index);
        *self.busy.lock().unwrap() = None;
        encoded
    }

    fn encode(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::Gpu;
    use crate::gpu_convert::Converter;
    use std::time::Duration;
    use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Media::MediaFoundation::MF_EVENT_FLAG_NO_WAIT;

    /// Encodes pictures numbered from 1, asks for a key picture before number `ask`.
    fn encode(hevc: bool, count: u64, ask: u64) -> Option<(String, Vec<Option<EncodedBitstream>>)> {
        let gpu = Gpu::new().ok()?;
        let (w, h) = (1920, 1080);
        let mut to_nv12 = Converter::to_nv12(&gpu, (w, h)).unwrap();
        let mut encoder = HwVideoEncoder::new(&gpu.device, w, h, 60, 8_000, hevc).unwrap();
        let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        let pictures = [40, 90, 140].map(|light| {
            gpu.texture((w, h), DXGI_FORMAT_B8G8R8A8_UNORM, bind, Some(&vec![light; (w * h * 4) as usize])).unwrap()
        });
        let encoded = (1..=count).map(|i| {
            if i == ask {
                encoder.force_keyframe();
            }
            encoder.encode_nv12_texture(to_nv12.convert(&pictures[i as usize % 3], 0).unwrap(), i).unwrap()
        });
        let encoded = encoded.collect();
        Some((encoder.encoder_name.clone(), encoded))
    }

    #[test]
    fn every_picture_comes_out_before_the_next_goes_in() {
        for hevc in [false, true] {
            let Some((name, encoded)) = encode(hevc, 20, 0) else { return };
            assert!(encoded.iter().all(|e| e.is_some()), "{name} holds pictures back");
        }
    }

    #[test]
    fn a_silent_encoder_is_given_up() {
        let encoding = std::thread::spawn(|| {
            let Ok(gpu) = Gpu::new() else { return };
            let mut to_nv12 = Converter::to_nv12(&gpu, (1280, 720)).unwrap();
            let mut encoder = HwVideoEncoder::new(&gpu.device, 1280, 720, 60, 8_000, true).unwrap();
            let Some(events) = &encoder.event_gen else { return };
            // Takes away its wish for a picture. It says nothing more until it gets one, just as it
            // may never answer again when the graphics driver starts over.
            std::thread::sleep(Duration::from_millis(100));
            while unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) }.is_ok() {}
            let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
            let picture = gpu.texture((1280, 720), DXGI_FORMAT_B8G8R8A8_UNORM, bind, Some(&vec![90; 1280 * 720 * 4])).unwrap();
            assert!(encoder.encode_nv12_texture(to_nv12.convert(&picture, 0).unwrap(), 1).is_err());
        });
        let start = Instant::now();
        while !encoding.is_finished() {
            // Getting the graphics card ready counts too, and the other tests want it at the same time.
            assert!(start.elapsed() < Duration::from_secs(20), "it waits forever");
            std::thread::sleep(Duration::from_millis(10));
        }
        encoding.join().unwrap();
    }

    #[test]
    fn a_whole_picture_is_only_sent_when_asked() {
        // They are many times bigger than the others, so each one is a hiccup on a slow line.
        for hevc in [false, true] {
            let Some((name, encoded)) = encode(hevc, 400, 250) else { return };
            let keys: Vec<_> = (1..).zip(&encoded).filter(|(_, e)| e.as_ref().is_some_and(|e| e.is_keyframe)).map(|(i, _)| i).collect();
            assert_eq!(keys, [1, 250], "{name}");
        }
    }

    #[test]
    fn another_scene_does_not_block_a_slow_line() {
        // The line got slower since the start, and then everything on the screen changes at once.
        // The pictures after that wait until this one is through.
        let Ok(gpu) = Gpu::new() else { return };
        let (w, h) = (1920u32, 1080u32);
        let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        // Small things of many colours, on other places in every scene.
        let scene = |n: u32| {
            let pixels: Vec<_> = (0..w * h).flat_map(|i| {
                let spot = (i % w / 6 + n * 7919).wrapping_mul(2654435761) ^ (i / w / 6 + n * 104729).wrapping_mul(1597334677);
                [(spot >> 8) as u8, (spot >> 16) as u8, (spot >> 24) as u8, 255]
            }).collect();
            gpu.texture((w, h), DXGI_FORMAT_B8G8R8A8_UNORM, bind, Some(&pixels)).unwrap()
        };
        let scenes = [0, 1, 2].map(scene);
        for hevc in [false, true] {
            let mut to_nv12 = Converter::to_nv12(&gpu, (w, h)).unwrap();
            let mut encoder = HwVideoEncoder::new(&gpu.device, w, h, 60, 30_000, hevc).unwrap();
            let sizes: Vec<_> = (0..90).map(|i| {
                if i == 30 {
                    encoder.set_bitrate_kbps(8_000);
                }
                encoder.encode_nv12_texture(to_nv12.convert(&scenes[i / 30], 0).unwrap(), i as u64 + 1).unwrap().unwrap().data.len()
            }).collect();
            let most = sizes[1..].iter().max().unwrap() / 1000;
            assert!(most < 200, "{} makes a picture of {most} kB, {most} ms of the line", encoder.encoder_name);
        }
    }
}
