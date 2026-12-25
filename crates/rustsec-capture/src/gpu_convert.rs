//! Colour conversion on the graphics card: screens are BGRA, video is NV12.

use crate::gpu::Gpu;
use anyhow::{Context, Result};
use std::mem::ManuallyDrop;
use windows::core::Interface;
use windows::Win32::Foundation::{RECT, TRUE};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub struct Converter {
    gpu: Gpu,
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    results: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
}

impl Converter {
    pub fn to_nv12(gpu: &Gpu, size: (u32, u32)) -> Result<Self> {
        // The encoder may still read a picture while the next one is converted.
        Self::new(gpu, size, false, DXGI_FORMAT_NV12, 4)
    }

    pub fn to_bgra(gpu: &Gpu, size: (u32, u32)) -> Result<Self> {
        Self::new(gpu, size, true, DXGI_FORMAT_B8G8R8A8_UNORM, 1)
    }

    /// Video has an even number of rows and columns, so an odd last one is left out.
    fn new(gpu: &Gpu, (width, height): (u32, u32), from_video: bool, format: DXGI_FORMAT, slots: usize) -> Result<Self> {
        let (width, height) = (width & !1, height & !1);
        let rate = DXGI_RATIONAL { Numerator: 120, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: width,
            InputHeight: height,
            OutputFrameRate: rate,
            OutputWidth: width,
            OutputHeight: height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        unsafe {
            let device: ID3D11VideoDevice = gpu.device.cast()?;
            let context: ID3D11VideoContext = gpu.context.cast()?;
            let enumerator = device.CreateVideoProcessorEnumerator(&content)?;
            let processor = device.CreateVideoProcessor(&enumerator, 0)?;
            // Some drivers "improve" video on their own (contrast, noise): not on a desktop.
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            let all = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&all));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&all));
            set_colours(&context, &processor, from_video);

            let bind = if from_video { D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE } else { D3D11_BIND_RENDER_TARGET };
            let as_output = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() };
            let results = (0..slots)
                .map(|_| {
                    let texture = gpu.texture((width, height), format, bind, None)?;
                    let mut view = None;
                    device.CreateVideoProcessorOutputView(&texture, &enumerator, &as_output, Some(&mut view))?;
                    Ok((texture, view.context("no view")?))
                })
                .collect::<Result<_>>()?;
            Ok(Self { gpu: gpu.clone(), device, context, enumerator, processor, results, next: 0 })
        }
    }

    /// Where the results of [`Converter::convert`] appear.
    pub fn result(&self) -> &ID3D11Texture2D {
        &self.results[self.next].0
    }

    /// `slice` is the picture's place in the texture; decoders keep several in one.
    pub fn convert(&mut self, picture: &ID3D11Texture2D, slice: u32) -> Result<&ID3D11Texture2D> {
        self.next = (self.next + 1) % self.results.len();
        let mut as_input = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default() };
        as_input.Anonymous.Texture2D = D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: slice };
        unsafe {
            let mut input = None;
            self.device.CreateVideoProcessorInputView(picture, &self.enumerator, &as_input, Some(&mut input))?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: TRUE, pInputSurface: ManuallyDrop::new(input), ..Default::default() };
            let done = self.context.VideoProcessorBlt(&self.processor, &self.results[self.next].1, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            done?;
            self.gpu.context.Flush();
        }
        Ok(self.result())
    }
}

/// Full-range RGB on the screen side and BT.709 studio range on the video side, as decoders expect.
unsafe fn set_colours(context: &ID3D11VideoContext, processor: &ID3D11VideoProcessor, from_video: bool) {
    // Bits: 1 = RGB range (0 full), 2 = matrix (1 BT.709), 4-5 = nominal range (1 studio, 2 full).
    let screen = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 2 | 2 << 4 };
    let video = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 2 | 1 << 4 };
    let (from, to) = if from_video { (video, screen) } else { (screen, video) };
    context.VideoProcessorSetStreamColorSpace(processor, 0, &from);
    context.VideoProcessorSetOutputColorSpace(processor, &to);
    if let Ok(newer) = context.cast::<ID3D11VideoContext1>() {
        let (screen, video) = (DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
        let (from, to) = if from_video { (video, screen) } else { (screen, video) };
        newer.VideoProcessorSetStreamColorSpace1(processor, 0, from);
        newer.VideoProcessorSetOutputColorSpace1(processor, to);
    }
}
