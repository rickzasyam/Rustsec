#[cfg(windows)]
use crate::gpu_convert::{nv12_to_rgba, GpuNv12ToRgba};
#[cfg(windows)]
use crate::hw_encoder::ensure_mf_started;
#[cfg(windows)]
use anyhow::{anyhow, Result};
#[cfg(windows)]
use rustsec_protocol::packet::VideoCodec;
#[cfg(windows)]
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct DecodedVideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub decode_us: u32,
}

#[cfg(windows)]
#[inline]
fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

/// Low-Latency Windows Media Foundation H.264 / HEVC Video Decoder with D3D11 DXVA GPU Acceleration!
/// - Attaches `IMFDXGIDeviceManager` so decoding runs on RTX 3070 NVDEC / Intel QSV / AMD VCN hardware.
/// - Converts GPU-decoded NV12 surfaces directly on GPU (`GpuNv12ToRgba`), with seamless CPU fallback.
/// - Enables `CODECAPI_AVLowLatencyMode = TRUE` for minimal frame reordering delay.
#[cfg(windows)]
pub struct HwVideoDecoder {
    mft: windows::Win32::Media::MediaFoundation::IMFTransform,
    d3d_device: Option<windows::Win32::Graphics::Direct3D11::ID3D11Device>,
    d3d_context: Option<windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext>,
    _dxgi_manager: Option<windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager>,
    gpu_nv12_conv: Option<GpuNv12ToRgba>,
    pub decoder_name: String,
    pub is_dxva_gpu: bool,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    display_width: u32,
    display_height: u32,
    stride: usize,
    provides_samples: bool,
    output_buf_size: u32,
    frame_counter: u64,
}

#[cfg(windows)]
impl HwVideoDecoder {
    pub fn new(codec: VideoCodec, width: u32, height: u32) -> Result<Self> {
        use windows::core::{Interface, VARIANT};
        use windows::Win32::Graphics::Direct3D::{
            D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0,
        };
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            D3D11_SDK_VERSION,
        };
        use windows::Win32::Media::MediaFoundation::{
            ICodecAPI, IMFActivate, IMFTransform, MFCreateDXGIDeviceManager, MFCreateMediaType,
            MFMediaType_Video, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_HEVC,
            CODECAPI_AVLowLatencyMode, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_HARDWARE,
            MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute,
            MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
            MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
            MFT_REGISTER_TYPE_INFO, MF_LOW_LATENCY, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
            MF_MT_SUBTYPE,
        };
        use windows::Win32::System::Com::CoTaskMemFree;

        ensure_mf_started();

        let in_subtype = match codec {
            VideoCodec::Hevc10Bit | VideoCodec::Hevc444 => MFVideoFormat_HEVC,
            VideoCodec::H264 => MFVideoFormat_H264,
            other => {
                return Err(anyhow!(
                    "unsupported bitstream codec for MFT decoder: {other:?}"
                ))
            }
        };

        // Create dedicated client D3D11 video device for DXVA hardware decoding (NVDEC / QSV / VCN)
        let (d3d_device, d3d_context) = unsafe {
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
            .is_ok()
            {
                if let Some(d) = &dev {
                    if let Ok(mt) = d.cast::<ID3D11Multithread>() {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                }
                (dev, ctx)
            } else {
                (None, None)
            }
        };

        let in_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: in_subtype,
        };

        let mut activates: Vec<(IMFActivate, String)> = Vec::new();
        unsafe {
            let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count: u32 = 0;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_DECODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&in_info),
                None,
                &mut ptr,
                &mut count,
            )?;
            if !ptr.is_null() {
                let slice = std::slice::from_raw_parts_mut(ptr, count as usize);
                for slot in slice.iter_mut() {
                    if let Some(act) = slot.take() {
                        let mut name_buf = [0u16; 256];
                        let mut nlen = 0u32;
                        let name = if act
                            .GetString(&MFT_FRIENDLY_NAME_Attribute, &mut name_buf, Some(&mut nlen))
                            .is_ok()
                        {
                            String::from_utf16_lossy(&name_buf[..nlen as usize])
                        } else {
                            "MediaFoundation Decoder MFT".into()
                        };
                        activates.push((act, name));
                    }
                }
                CoTaskMemFree(Some(ptr as *const _));
            }
        }

        let mut last_err = anyhow!("no Media Foundation decoder available for {codec:?}");

        for (act, dec_name) in activates {
            let attempt = unsafe {
                (|| -> Result<Self> {
                    let mft: IMFTransform = act.ActivateObject()?;

                    // Attach D3D11 DXVA device manager for hardware GPU decoding (NVDEC/QSV/VCN)!
                    let mut dxgi_mgr = None;
                    let mut is_dxva_gpu = false;
                    if let Some(dev) = &d3d_device {
                        let mut reset_token = 0u32;
                        let mut mgr = None;
                        if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr).is_ok() {
                            if let Some(mgr) = mgr {
                                if mgr.ResetDevice(dev, reset_token).is_ok() {
                                    let mgr_unk: windows::core::IUnknown = mgr.cast()?;
                                    if mft
                                        .ProcessMessage(
                                            MFT_MESSAGE_SET_D3D_MANAGER,
                                            mgr_unk.as_raw() as usize,
                                        )
                                        .is_ok()
                                    {
                                        is_dxva_gpu = true;
                                        dxgi_mgr = Some(mgr);
                                    }
                                }
                            }
                        }
                    }

                    // CRITICAL Microsoft H.264 Video Decoder MFT fix:
                    // msmpeg2vdec.dll IGNORES ICodecAPI VT_BOOL and buffers 8 frames (+133ms lag, 7.4fps)!
                    // It MUST receive CODECAPI_AVLowLatencyMode as UINT32(1) on IMFTransform::GetAttributes()!
                    if let Ok(attrs) = mft.GetAttributes() {
                        let _ = attrs.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
                        let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
                    }
                    if let Ok(api) = mft.cast::<ICodecAPI>() {
                        let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1u32));
                        let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                    }

                    let in_mt = MFCreateMediaType()?;
                    in_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                    in_mt.SetGUID(&MF_MT_SUBTYPE, &in_subtype)?;
                    in_mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
                    mft.SetInputType(0, &in_mt, 0)?;

                    // Select NV12 output media type
                    let (w, h, stride) = Self::select_nv12_output_type(&mft, width, height)?;

                    let out_info = mft.GetOutputStreamInfo(0)?;
                    let provides_samples = is_dxva_gpu
                        || (out_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
                    let output_buf_size =
                        out_info.cbSize.max(((stride * (h as usize) * 3) / 2) as u32);

                    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

                    let disp_w = (width & !1).max(2).min(w);
                    let disp_h = (height & !1).max(2).min(h);
                    let gpu_nv12_conv = match (&d3d_device, &d3d_context) {
                        (Some(dev), Some(ctx)) if is_dxva_gpu => {
                            GpuNv12ToRgba::new(dev, ctx, disp_w, disp_h).ok()
                        }
                        _ => None,
                    };

                    Ok(Self {
                        mft,
                        d3d_device: d3d_device.clone(),
                        d3d_context: d3d_context.clone(),
                        _dxgi_manager: dxgi_mgr,
                        gpu_nv12_conv,
                        decoder_name: dec_name.clone(),
                        is_dxva_gpu,
                        codec,
                        width: w,
                        height: h,
                        display_width: disp_w,
                        display_height: disp_h,
                        stride,
                        provides_samples,
                        output_buf_size,
                        frame_counter: 0,
                    })
                })()
            };

            match attempt {
                Ok(dec) => return Ok(dec),
                Err(e) => last_err = e,
            }
        }

        Err(last_err)
    }

    unsafe fn select_nv12_output_type(
        mft: &windows::Win32::Media::MediaFoundation::IMFTransform,
        fallback_w: u32,
        fallback_h: u32,
    ) -> Result<(u32, u32, usize)> {
        use windows::Win32::Media::MediaFoundation::{
            MFVideoFormat_NV12, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_SUBTYPE,
        };

        let mut idx = 0u32;
        while let Ok(mt) = mft.GetOutputAvailableType(0, idx) {
            if let Ok(sub) = mt.GetGUID(&MF_MT_SUBTYPE) {
                if sub == MFVideoFormat_NV12 {
                    mft.SetOutputType(0, &mt, 0)?;
                    let packed = mt
                        .GetUINT64(&MF_MT_FRAME_SIZE)
                        .unwrap_or_else(|_| pack_u32_pair(fallback_w, fallback_h));
                    let w = ((packed >> 32) as u32).max(2);
                    let h = ((packed & 0xFFFF_FFFF) as u32).max(2);
                    let stride = mt
                        .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                        .map(|s| (s as i32).unsigned_abs() as usize)
                        .unwrap_or(w as usize)
                        .max(w as usize);
                    return Ok((w, h, stride));
                }
            }
            idx += 1;
        }
        Err(anyhow!("decoder MFT does not expose NV12 output format"))
    }

    pub fn display_width(&self) -> u32 {
        self.display_width
    }

    pub fn display_height(&self) -> u32 {
        self.display_height
    }

    /// Feeds one Annex-B H.264/HEVC access unit and returns the decoded RGBA8 frame immediately.
    pub fn decode_frame(&mut self, annex_b_bytes: &[u8]) -> Result<Option<DecodedVideoFrame>> {
        self.decode_frame_ex(annex_b_bytes, false)
    }

    /// Low-latency decode that handles `MF_E_NOTACCEPTING` and returns ALL decoded output frames
    /// emitted for this access unit (NEVER discarding frames!).
    pub fn decode_frame_all(
        &mut self,
        annex_b_bytes: &[u8],
        skip_readback: bool,
    ) -> Result<Vec<DecodedVideoFrame>> {
        let mut none_buf = None;
        self.decode_frame_all_reusing(annex_b_bytes, skip_readback, &mut none_buf)
    }

    /// Low-latency decode that reuses a recycled `Vec<u8>` buffer to eliminate per-frame 8.3 MB heap allocs!
    pub fn decode_frame_all_reusing(
        &mut self,
        annex_b_bytes: &[u8],
        skip_readback: bool,
        spare_buf: &mut Option<Vec<u8>>,
    ) -> Result<Vec<DecodedVideoFrame>> {
        use windows::Win32::Media::MediaFoundation::{
            MFCreateMemoryBuffer, MFCreateSample, MF_E_NOTACCEPTING,
        };

        let start = Instant::now();
        self.frame_counter += 1;

        unsafe {
            let in_buf = MFCreateMemoryBuffer(annex_b_bytes.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            in_buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(annex_b_bytes.as_ptr(), ptr, annex_b_bytes.len());
            in_buf.Unlock()?;
            in_buf.SetCurrentLength(annex_b_bytes.len() as u32)?;

            let in_sample = MFCreateSample()?;
            in_sample.AddBuffer(&in_buf)?;
            in_sample.SetSampleTime((self.frame_counter as i64) * 166_667)?;

            let mut samples = Vec::new();

            match self.mft.ProcessInput(0, &in_sample, 0) {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    self.drain_available_outputs(&mut samples)?;
                    self.mft.ProcessInput(0, &in_sample, 0)?;
                }
                Err(e) => return Err(e.into()),
            }

            self.drain_available_outputs(&mut samples)?;

            if skip_readback || samples.is_empty() {
                return Ok(Vec::new());
            }

            let mut out = Vec::with_capacity(samples.len());
            for sample in &samples {
                let mut recycled = spare_buf.take().unwrap_or_default();
                if let Some(df) = self.readback_sample(sample, start, &mut recycled)? {
                    out.push(df);
                } else {
                    *spare_buf = Some(recycled);
                }
            }
            Ok(out)
        }
    }

    pub fn decode_frame_ex(
        &mut self,
        annex_b_bytes: &[u8],
        skip_readback: bool,
    ) -> Result<Option<DecodedVideoFrame>> {
        Ok(self.decode_frame_all(annex_b_bytes, skip_readback)?.pop())
    }

    unsafe fn drain_available_outputs(
        &mut self,
        out_samples: &mut Vec<windows::Win32::Media::MediaFoundation::IMFSample>,
    ) -> Result<()> {
        use windows::Win32::Media::MediaFoundation::{
            MFCreateMemoryBuffer, MFCreateSample, MFT_OUTPUT_DATA_BUFFER,
            MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_E_TRANSFORM_NEED_MORE_INPUT,
            MF_E_TRANSFORM_STREAM_CHANGE,
        };

        for _ in 0..16 {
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
            let _ev = std::mem::ManuallyDrop::take(&mut out_buf[0].pEvents);

            match res {
                Ok(()) => {
                    if let Some(s) = sample_opt {
                        out_samples.push(s);
                    }
                }
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let (w, h, stride) =
                        Self::select_nv12_output_type(&self.mft, self.width, self.height)?;
                    self.width = w;
                    self.height = h;
                    self.display_width = self.display_width.min(w);
                    self.display_height = self.display_height.min(h);
                    self.stride = stride;
                    let out_info = self.mft.GetOutputStreamInfo(0)?;
                    self.provides_samples = self.is_dxva_gpu
                        || (out_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
                    self.output_buf_size = out_info
                        .cbSize
                        .max(((stride * (h as usize) * 3) / 2) as u32);
                    if self.is_dxva_gpu {
                        if let (Some(dev), Some(ctx)) = (&self.d3d_device, &self.d3d_context) {
                            self.gpu_nv12_conv = GpuNv12ToRgba::new(
                                dev,
                                ctx,
                                self.display_width,
                                self.display_height,
                            )
                            .ok();
                        }
                    }
                    continue;
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    break;
                }
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    unsafe fn readback_sample(
        &self,
        out_sample: &windows::Win32::Media::MediaFoundation::IMFSample,
        start: Instant,
        buf: &mut Vec<u8>,
    ) -> Result<Option<DecodedVideoFrame>> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
        use windows::Win32::Media::MediaFoundation::IMFDXGIBuffer;

        // Fast GPU DXVA path: IMFDXGIBuffer in GPU VRAM -> cropped GpuNv12ToRgba (1920x1080 exact!)
        if let Ok(first_buf) = out_sample.GetBufferByIndex(0) {
            if let Ok(dxgi_buf) = first_buf.cast::<IMFDXGIBuffer>() {
                let mut raw_tex: *mut std::ffi::c_void = std::ptr::null_mut();
                if dxgi_buf
                    .GetResource(&ID3D11Texture2D::IID, &mut raw_tex)
                    .is_ok()
                    && !raw_tex.is_null()
                {
                    let tex = ID3D11Texture2D::from_raw(raw_tex);
                    let slice = dxgi_buf.GetSubresourceIndex().unwrap_or(0);
                    if let Some(conv) = &self.gpu_nv12_conv {
                        if conv.convert_into_rgba(&tex, slice, buf).is_ok() {
                            return Ok(Some(DecodedVideoFrame {
                                width: self.display_width,
                                height: self.display_height,
                                rgba: std::mem::take(buf),
                                decode_us: start.elapsed().as_micros() as u32,
                            }));
                        }
                    }
                }
            }
        }

        // Fallback CPU contiguous buffer path
        let contig = out_sample.ConvertToContiguousBuffer()?;
        let mut data_ptr = std::ptr::null_mut();
        let mut cur_len = 0u32;
        contig.Lock(&mut data_ptr, None, Some(&mut cur_len))?;
        let nv12 = if !data_ptr.is_null() && cur_len > 0 {
            std::slice::from_raw_parts(data_ptr, cur_len as usize)
        } else {
            &[]
        };
        let rgba = nv12_to_rgba(
            nv12,
            self.display_width as usize,
            self.display_height as usize,
            self.stride,
        );
        contig.Unlock()?;

        Ok(Some(DecodedVideoFrame {
            width: self.display_width,
            height: self.display_height,
            rgba,
            decode_us: start.elapsed().as_micros() as u32,
        }))
    }
}
