//! Video decoding on the graphics card (Media Foundation). The pictures never leave the card.

use crate::gpu::Gpu;
use crate::hw_encoder::ensure_mf_started;
use anyhow::{anyhow, bail, Context, Result};
use rustsec_protocol::wire::Codec;
use std::mem::ManuallyDrop;
use windows::core::{Interface, GUID, VARIANT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

/// A picture on the graphics card, still NV12.
pub struct Decoded {
    pub texture: ID3D11Texture2D,
    pub slice: u32,
    /// While this lives, the decoder does not draw over the picture.
    _sample: Option<IMFSample>,
}

pub struct HwVideoDecoder {
    gpu: Gpu,
    mft: IMFTransform,
    pub codec: Codec,
    size: (u32, u32),
    stride: u32,
    provides_samples: bool,
    output_size: u32,
    fed: i64,
}

fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
    }
}

fn candidates(codec: Codec) -> Result<Vec<IMFActivate>> {
    ensure_mf_started();
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let (mut found, mut count) = (std::ptr::null_mut(), 0);
    unsafe {
        let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input), None, &mut found, &mut count)?;
        if found.is_null() {
            return Ok(vec![]);
        }
        let list = std::slice::from_raw_parts_mut(found, count as usize).iter_mut().filter_map(Option::take).collect();
        CoTaskMemFree(Some(found.cast()));
        Ok(list)
    }
}

fn pair(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

impl HwVideoDecoder {
    pub fn new(gpu: &Gpu, codec: Codec, size: (u32, u32)) -> Result<Self> {
        let mut problem = anyhow!("Windows has no {codec:?} decoder");
        for candidate in candidates(codec)? {
            match unsafe { Self::open(gpu, &candidate, codec, size) } {
                Ok(decoder) => return Ok(decoder),
                Err(e) => problem = e,
            }
        }
        Err(problem)
    }

    unsafe fn open(gpu: &Gpu, candidate: &IMFActivate, codec: Codec, size: (u32, u32)) -> Result<Self> {
        let mft: IMFTransform = candidate.ActivateObject()?;
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.context("no device manager")?;
        manager.ResetDevice(&gpu.device, token)?;
        // Refused by decoders that only work on the processor; those give their pictures in memory.
        let on_card = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize).is_ok();

        // Without this the Microsoft H.264 decoder holds back eight pictures. It only listens
        // to a number here, not to the documented yes or no.
        if let Ok(attributes) = mft.GetAttributes() {
            let _ = attributes.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
        }
        if let Ok(api) = mft.cast::<ICodecAPI>() {
            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
        }

        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &subtype(codec))?;
        input.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0, size.1))?;
        mft.SetInputType(0, &input, 0)?;
        let mut new = Self { gpu: gpu.clone(), mft, codec, size, stride: 0, provides_samples: on_card, output_size: 0, fed: 0 };
        new.choose_output()?;
        new.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        new.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(new)
    }

    /// Again after the stream itself has told its real size.
    unsafe fn choose_output(&mut self) -> Result<()> {
        for i in 0.. {
            let output = self.mft.GetOutputAvailableType(0, i).context("the decoder cannot give NV12")?;
            if output.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                continue;
            }
            self.mft.SetOutputType(0, &output, 0)?;
            if let Ok(size) = output.GetUINT64(&MF_MT_FRAME_SIZE) {
                self.size = ((size >> 32) as u32, size as u32);
            }
            self.stride = output.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(self.size.0).max(self.size.0);
            let info = self.mft.GetOutputStreamInfo(0)?;
            self.provides_samples |= info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            self.output_size = info.cbSize.max(self.stride * self.size.1 * 3 / 2);
            return Ok(());
        }
        unreachable!("the list of types ends with an error")
    }

    /// Feeds one compressed picture and returns the picture that comes out.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Decoded>> {
        self.fed += 1;
        unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut memory = std::ptr::null_mut();
            buffer.Lock(&mut memory, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), memory, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.fed * 166_667)?;

            let mut newest = None;
            if let Err(e) = self.mft.ProcessInput(0, &sample, 0) {
                if e.code() != MF_E_NOTACCEPTING {
                    return Err(e.into());
                }
                newest = self.collect()?;
                self.mft.ProcessInput(0, &sample, 0)?;
            }
            let newest = self.collect()?.or(newest);
            newest.map(|s| self.picture(s)).transpose()
        }
    }

    /// The newest finished picture.
    unsafe fn collect(&mut self) -> Result<Option<IMFSample>> {
        let mut newest = None;
        for _ in 0..16 {
            let own = if self.provides_samples {
                None
            } else {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                Some(sample)
            };
            let mut output = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(own), ..Default::default() }];
            let result = self.mft.ProcessOutput(0, &mut output, &mut 0);
            let sample = ManuallyDrop::take(&mut output[0].pSample);
            drop(ManuallyDrop::take(&mut output[0].pEvents));
            match result {
                Ok(()) => newest = sample.or(newest),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose_output()?,
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(newest),
                Err(e) => return Err(e.into()),
            }
        }
        bail!("the decoder never finishes")
    }

    unsafe fn picture(&self, sample: IMFSample) -> Result<Decoded> {
        if let Ok(on_card) = sample.GetBufferByIndex(0)?.cast::<IMFDXGIBuffer>() {
            let mut texture = std::ptr::null_mut();
            on_card.GetResource(&ID3D11Texture2D::IID, &mut texture)?;
            let texture = ID3D11Texture2D::from_raw(texture);
            return Ok(Decoded { texture, slice: on_card.GetSubresourceIndex()?, _sample: Some(sample) });
        }
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut memory, mut len) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut memory, None, Some(&mut len))?;
        let bytes = std::slice::from_raw_parts(memory, len as usize);
        let texture = self.gpu.texture(self.size, DXGI_FORMAT_NV12, Default::default(), None);
        if let (Ok(texture), true) = (&texture, bytes.len() >= (self.stride * self.size.1 * 3 / 2) as usize) {
            self.gpu.context.UpdateSubresource(texture, 0, None, memory.cast(), self.stride, 0);
        }
        buffer.Unlock()?;
        Ok(Decoded { texture: texture?, slice: 0, _sample: None })
    }
}
