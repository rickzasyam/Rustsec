#[cfg(windows)]
use crate::gpu_convert::nv12_to_rgba;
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

/// Low-Latency Windows Media Foundation H.264 / HEVC Video Decoder.
/// Runs with `CODECAPI_AVLowLatencyMode = TRUE` (0 reorder latency) on any Windows GPU/laptop.
#[cfg(windows)]
pub struct HwVideoDecoder {
    mft: windows::Win32::Media::MediaFoundation::IMFTransform,
    pub decoder_name: String,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    stride: usize,
    provides_samples: bool,
    output_buf_size: u32,
    frame_counter: u64,
}

#[cfg(windows)]
impl HwVideoDecoder {
    pub fn new(codec: VideoCodec, width: u32, height: u32) -> Result<Self> {
        use windows::core::{Interface, VARIANT};
        use windows::Win32::Media::MediaFoundation::{
            ICodecAPI, IMFActivate, IMFTransform, MFCreateMediaType, MFMediaType_Video, MFTEnumEx,
            MFVideoFormat_H264, MFVideoFormat_HEVC,
            CODECAPI_AVLowLatencyMode, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_HARDWARE,
            MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute,
            MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
            MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
            MFT_REGISTER_TYPE_INFO, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
        };
        use windows::Win32::System::Com::CoTaskMemFree;

        ensure_mf_started();

        let in_subtype = match codec {
            VideoCodec::Hevc10Bit | VideoCodec::Hevc444 => MFVideoFormat_HEVC,
            VideoCodec::H264 => MFVideoFormat_H264,
            other => return Err(anyhow!("unsupported bitstream codec for MFT decoder: {other:?}")),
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

                    // Enable zero-reorder low-latency decoding!
                    if let Ok(api) = mft.cast::<ICodecAPI>() {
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
                    let provides_samples =
                        (out_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
                    let output_buf_size =
                        out_info.cbSize.max(((stride * (h as usize) * 3) / 2) as u32);

                    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                    mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

                    Ok(Self {
                        mft,
                        decoder_name: dec_name.clone(),
                        codec,
                        width: w,
                        height: h,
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

    /// Feeds one Annex-B H.264/HEVC access unit and returns the decoded RGBA8 frame immediately.
    pub fn decode_frame(&mut self, annex_b_bytes: &[u8]) -> Result<Option<DecodedVideoFrame>> {
        use windows::Win32::Media::MediaFoundation::{
            MFCreateMemoryBuffer, MFCreateSample, MFT_OUTPUT_DATA_BUFFER,
            MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_E_TRANSFORM_NEED_MORE_INPUT,
            MF_E_TRANSFORM_STREAM_CHANGE,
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

            self.mft.ProcessInput(0, &in_sample, 0)?;

            for _ in 0..3 {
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
                        if let Some(out_sample) = sample_opt {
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
                                self.width as usize,
                                self.height as usize,
                                self.stride,
                            );
                            contig.Unlock()?;

                            return Ok(Some(DecodedVideoFrame {
                                width: self.width,
                                height: self.height,
                                rgba,
                                decode_us: start.elapsed().as_micros() as u32,
                            }));
                        }
                        return Ok(None);
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let (w, h, stride) =
                            Self::select_nv12_output_type(&self.mft, self.width, self.height)?;
                        self.width = w;
                        self.height = h;
                        self.stride = stride;
                        let out_info = self.mft.GetOutputStreamInfo(0)?;
                        self.provides_samples = (out_info.dwFlags
                            & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32))
                            != 0;
                        self.output_buf_size = out_info
                            .cbSize
                            .max(((stride * (h as usize) * 3) / 2) as u32);
                        continue;
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        return Ok(None);
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        }

        Ok(None)
    }
}
