//! What the viewer sees: the newest video picture with exact tiles laid over it.

use crate::gpu::{compile, Gpu};
use crate::gpu_convert::Converter;
use crate::hw_decoder::Decoded;
use crate::scene::{Grid, Shown};
use anyhow::{Context, Result};
use windows::core::s;
use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SHADERS: &str = r"
float4 everywhere(uint i : SV_VertexID) : SV_Position {
    return float4(i == 1 ? 3 : -1, i == 2 ? -3 : 1, 0, 1);
}

Texture2D<float4> film : register(t0);
Texture2D<float4> exact : register(t1);
Texture2D<uint> is_exact : register(t2);
float4 join(float4 at : SV_Position) : SV_Target {
    uint2 pixel = uint2(at.xy);
    return float4(is_exact[pixel / 64] ? exact[pixel].rgb : film[pixel].rgb, 1);
}

Texture2D<float4> picture : register(t0);
Texture2D<float4> label : register(t1);
cbuffer Place : register(b0) { float2 corner; float2 size; float2 label_corner; float2 unused; };
float weight(float x) { // Catmull-Rom: sharp enough for text
    x = abs(x);
    return x < 1 ? (1.5 * x - 2.5) * x * x + 1 : x < 2 ? ((-0.5 * x + 2.5) * x - 4) * x + 2 : 0;
}
float3 scaled(float2 at) {
    float2 full;
    picture.GetDimensions(full.x, full.y);
    float2 stride = full / size;
    float2 from = (at - corner) * stride;
    if (any(from < 0) || any(from >= full)) return 0; // the black bars
    if (all(stride == 1)) return picture[uint2(from)].rgb;
    float2 reach = max(stride, 1); // shrinking: every pixel stands for several
    int2 first = floor(from - 2 * reach), last = ceil(from + 2 * reach);
    float4 sum = 0;
    for (int y = first.y; y < last.y; y++) {
        for (int x = first.x; x < last.x; x++) {
            float2 away = (float2(x, y) + 0.5 - from) / reach;
            int2 pixel = clamp(int2(x, y), 0, int2(full) - 1);
            sum += float4(picture[pixel].rgb, 1) * weight(away.x) * weight(away.y);
        }
    }
    return sum.rgb / sum.a;
}
float4 show(float4 at : SV_Position) : SV_Target {
    // Reading outside a texture gives nothing, so the label only covers its own place.
    float4 over = label.Load(int3(floor(at.xy - label_corner), 0));
    return float4(lerp(scaled(at.xy), over.rgb, over.a), 1);
}";

struct Layer {
    texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
}

pub struct Canvas {
    gpu: Gpu,
    pub shown: Shown,
    to_bgra: Converter,
    film: ID3D11ShaderResourceView,
    exact: Layer,
    mask: Layer,
    picture: Layer,
    place: ID3D11Buffer,
    everywhere: ID3D11VertexShader,
    join: ID3D11PixelShader,
    show: ID3D11PixelShader,
}

impl Canvas {
    /// `scene` is the picture this canvas is made for; anything older is ignored.
    pub fn new(gpu: &Gpu, grid: Grid, scene: u32) -> Result<Self> {
        let size = (grid.width, grid.height);
        let layer = |size, format, bind| {
            let texture = gpu.texture(size, format, bind, None)?;
            anyhow::Ok(Layer { view: gpu.view(&texture)?, texture })
        };
        let seen = D3D11_BIND_SHADER_RESOURCE;
        let to_bgra = Converter::to_bgra(gpu, size)?;
        let (mut everywhere, mut join, mut show, mut place) = (None, None, None, None);
        let place_desc = D3D11_BUFFER_DESC { ByteWidth: 32, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
        unsafe {
            let device = &gpu.device;
            device.CreateVertexShader(&compile(SHADERS, s!("everywhere"), s!("vs_5_0"))?, None, Some(&mut everywhere))?;
            device.CreatePixelShader(&compile(SHADERS, s!("join"), s!("ps_5_0"))?, None, Some(&mut join))?;
            device.CreatePixelShader(&compile(SHADERS, s!("show"), s!("ps_5_0"))?, None, Some(&mut show))?;
            device.CreateBuffer(&place_desc, None, Some(&mut place))?;
        }
        let missing = "the graphics card gave nothing";
        Ok(Self {
            gpu: gpu.clone(),
            shown: Shown::new(grid, scene),
            film: gpu.view(to_bgra.result())?,
            to_bgra,
            exact: layer(size, DXGI_FORMAT_B8G8R8A8_UNORM, seen)?,
            mask: layer((grid.cols(), grid.rows()), DXGI_FORMAT_R8_UINT, seen)?,
            picture: layer(size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | seen)?,
            place: place.context(missing)?,
            everywhere: everywhere.context(missing)?,
            join: join.context(missing)?,
            show: show.context(missing)?,
        })
    }

    pub fn video(&mut self, picture: &Decoded, scene: u32, changed: &[u8]) -> Result<()> {
        self.to_bgra.convert(&picture.texture, picture.slice)?;
        self.shown.video(scene, changed);
        Ok(())
    }

    /// `pixels` are BGRA rows without gaps.
    pub fn tile(&mut self, scene: u32, tile: usize, pixels: &[u8]) {
        if !self.shown.exact(scene, tile) {
            return;
        }
        let (x, y, w, h) = self.shown.grid.rect(tile);
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        let to = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
        unsafe { self.gpu.context.UpdateSubresource(&self.exact.texture, 0, Some(&to), pixels.as_ptr().cast(), w * 4, 0) };
    }

    /// Puts video and exact tiles together, at the PC's own resolution.
    pub fn draw(&mut self) -> Result<&ID3D11Texture2D> {
        let grid = self.shown.grid;
        let mask = self.shown.mask().as_ptr().cast();
        unsafe { self.gpu.context.UpdateSubresource(&self.mask.texture, 0, None, mask, grid.cols(), 0) };
        let layers = [&self.film, &self.exact.view, &self.mask.view].map(|v| Some(v.clone()));
        self.paint(&self.picture.texture, &self.join, &layers, (grid.width, grid.height))?;
        Ok(&self.picture.texture)
    }

    /// Draws the result of [`Canvas::draw`] into a window: pixel by pixel when it fits exactly,
    /// otherwise scaled, with black bars where the shape is different. The label goes on top.
    pub fn show(&self, window: &ID3D11Texture2D, label: Option<(&ID3D11ShaderResourceView, (i32, i32))>) -> Result<()> {
        let (mut desc, grid) = (Default::default(), self.shown.grid);
        unsafe { window.GetDesc(&mut desc) };
        let place = fit((grid.width, grid.height), (desc.Width, desc.Height));
        let corner = label.map_or((0, 0), |l| l.1);
        let numbers = [place.0 as i32, place.1 as i32, place.2 as i32, place.3 as i32, corner.0, corner.1, 0, 0].map(|n| n as f32);
        unsafe {
            self.gpu.context.UpdateSubresource(&self.place, 0, None, numbers.as_ptr().cast(), 0, 0);
            self.gpu.context.PSSetConstantBuffers(0, Some(&[Some(self.place.clone())]));
        }
        let layers = [Some(self.picture.view.clone()), label.map(|l| l.0.clone())];
        self.paint(window, &self.show, &layers, (desc.Width, desc.Height))
    }

    fn paint(&self, on: &ID3D11Texture2D, shader: &ID3D11PixelShader, layers: &[Option<ID3D11ShaderResourceView>], size: (u32, u32)) -> Result<()> {
        let mut target = None;
        unsafe {
            self.gpu.device.CreateRenderTargetView(on, None, Some(&mut target))?;
            let c = &self.gpu.context;
            c.OMSetRenderTargets(Some(&[target]), None);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: size.0 as f32, Height: size.1 as f32, MaxDepth: 1.0, ..Default::default() }]));
            c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.everywhere, None);
            c.PSSetShader(shader, None);
            c.PSSetShaderResources(0, Some(layers));
            c.Draw(3, 0);
            // What is still tied as a target cannot be read by the next step.
            c.OMSetRenderTargets(None, None);
            c.PSSetShaderResources(0, Some(&vec![None; layers.len()]));
        }
        Ok(())
    }
}

/// Left, top, width and height of the picture inside a window of another shape.
pub fn fit(picture: (u32, u32), window: (u32, u32)) -> (u32, u32, u32, u32) {
    let [pw, ph, ww, wh] = [picture.0, picture.1, window.0, window.1].map(u64::from);
    let share = |a: u64, b: u64| (a + b / 2) / b.max(1);
    let (w, h) = if ww * ph <= wh * pw { (ww, share(ww * ph, pw)) } else { (share(wh * pw, ph), wh) };
    ((window.0 - w as u32) / 2, (window.1 - h as u32) / 2, w as u32, h as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw_decoder::HwVideoDecoder;
    use crate::hw_encoder::HwVideoEncoder;
    use rand::{rngs::StdRng, RngCore, SeedableRng};
    use rustsec_protocol::wire::Codec;

    const GRID: Grid = Grid { width: 1366, height: 768 };
    const SIZE: (u32, u32) = (GRID.width, GRID.height);

    fn texture(gpu: &Gpu, size: (u32, u32), pixels: Option<&[u8]>) -> ID3D11Texture2D {
        gpu.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE, pixels).unwrap()
    }

    fn painted(size: (u32, u32), colour: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        (0..size.1).flat_map(|y| (0..size.0).map(move |x| (x, y))).flat_map(|(x, y)| { let [b, g, r] = colour(x, y); [b, g, r, 255] }).collect()
    }

    fn cut(pixels: &[u8], tile: usize) -> Vec<u8> {
        let (x, y, w, h) = GRID.rect(tile);
        (y..y + h).flat_map(|row| &pixels[((row * GRID.width + x) * 4) as usize..][..(w * 4) as usize]).copied().collect()
    }

    /// The whole way of a picture, without the network.
    struct Pipeline {
        to_nv12: Converter,
        encoder: HwVideoEncoder,
        decoder: HwVideoDecoder,
        canvas: Canvas,
        gpu: Gpu,
        scene: u32,
    }

    impl Pipeline {
        fn new(codec: Codec) -> Option<Self> {
            let gpu = Gpu::new().ok()?;
            Some(Self {
                to_nv12: Converter::to_nv12(&gpu, SIZE).unwrap(),
                encoder: HwVideoEncoder::new(&gpu.device, SIZE.0, SIZE.1, 60, 20_000, codec == Codec::Hevc).unwrap(),
                decoder: HwVideoDecoder::new(&gpu, codec, SIZE).ok()?,
                canvas: Canvas::new(&gpu, GRID, 0).unwrap(),
                gpu,
                scene: 0,
            })
        }

        fn send(&mut self, pixels: &[u8]) -> Vec<u8> {
            self.scene += 1;
            let screen = texture(&self.gpu, SIZE, Some(pixels));
            let encoded = self.encoder.encode_nv12_texture(self.to_nv12.convert(&screen, 0).unwrap(), self.scene.into()).unwrap().unwrap();
            let decoded = self.decoder.decode(&encoded.data).unwrap().expect("the decoder held the picture back");
            self.canvas.video(&decoded, self.scene, &[0xFF; 64]).unwrap();
            self.seen()
        }

        fn seen(&mut self) -> Vec<u8> {
            self.gpu.pixels(self.canvas.draw().unwrap()).unwrap()
        }
    }

    #[test]
    fn video_shows_the_newest_picture_in_the_right_colours() {
        for codec in [Codec::H264, Codec::Hevc] {
            let Some(mut line) = Pipeline::new(codec) else { continue };
            let palette = [[0, 0, 255], [0, 255, 0], [255, 0, 0], [255, 255, 255], [0, 0, 0], [128, 128, 128], [40, 80, 200], [200, 160, 30]];
            for n in 0..10usize {
                let pixels = painted(SIZE, |x, _| palette[(x as usize / 171 + n) % 8]);
                let seen = line.send(&pixels);
                for block in 0..8 {
                    let at = (400 * GRID.width as usize + block * 171 + 85) * 4;
                    let off = (0..3).map(|c| seen[at + c].abs_diff(pixels[at + c])).max().unwrap();
                    assert!(off <= 4, "{codec:?} picture {n}: {:?} instead of {:?}", &seen[at..at + 3], &pixels[at..at + 3]);
                }
            }
        }
    }

    #[test]
    fn exact_tiles_make_the_picture_identical() {
        for codec in [Codec::H264, Codec::Hevc] {
            let Some(mut line) = Pipeline::new(codec) else { continue };
            let mut pixels = vec![0; (SIZE.0 * SIZE.1 * 4) as usize];
            StdRng::seed_from_u64(5).fill_bytes(&mut pixels);
            pixels.chunks_mut(4).for_each(|p| p[3] = 255);
            let seen = line.send(&pixels);
            assert!(seen != pixels, "noise cannot survive video");
            (0..GRID.count()).for_each(|t| line.canvas.tile(line.scene, t, &cut(&pixels, t)));
            assert!(line.seen() == pixels);

            // One tile moves on; the others must stay exact although the video changed everywhere.
            let (x, y, w, h) = GRID.rect(30);
            for at in (y..y + h).flat_map(|row| (x..x + w).map(move |x| ((row * GRID.width + x) * 4) as usize)) {
                pixels[at..at + 3].fill(200);
            }
            let screen = texture(&line.gpu, SIZE, Some(&pixels));
            let encoded = line.encoder.encode_nv12_texture(line.to_nv12.convert(&screen, 0).unwrap(), 9).unwrap().unwrap();
            let decoded = line.decoder.decode(&encoded.data).unwrap().unwrap();
            let mut changed = vec![0; GRID.count().div_ceil(8)];
            changed[30 / 8] = 1 << (30 % 8);
            line.canvas.video(&decoded, line.scene + 1, &changed).unwrap();
            let seen = line.seen();
            for t in (0..GRID.count()).filter(|t| *t != 30) {
                assert!(cut(&seen, t) == cut(&pixels, t), "tile {t}");
            }
            let middle = &cut(&seen, 30)[(32 * 64 + 32) * 4..][..3];
            assert!(middle.iter().all(|c| c.abs_diff(200) < 12), "{middle:?}");
        }
    }

    #[test]
    fn a_window_of_the_same_size_gets_every_pixel_unchanged() {
        let Ok(gpu) = Gpu::new() else { return };
        let mut canvas = Canvas::new(&gpu, GRID, 0).unwrap();
        let pixels = painted(SIZE, |x, y| [(x * 7) as u8, (y * 5) as u8, (x ^ y) as u8]);
        (0..GRID.count()).for_each(|t| canvas.tile(1, t, &cut(&pixels, t)));
        canvas.draw().unwrap();
        let window = texture(&gpu, SIZE, None);
        canvas.show(&window, None).unwrap();
        assert!(gpu.pixels(&window).unwrap() == pixels);
        // A higher window only gets black bars.
        let window = texture(&gpu, (SIZE.0, SIZE.1 + 100), None);
        canvas.show(&window, None).unwrap();
        let seen = gpu.pixels(&window).unwrap();
        let bar = (SIZE.0 * 50 * 4) as usize;
        assert!(seen[bar..bar + pixels.len()] == pixels && seen[..bar].chunks(4).all(|p| p == [0, 0, 0, 255]));
    }

    #[test]
    fn a_label_lies_over_the_picture_and_over_black_bars() {
        let Ok(gpu) = Gpu::new() else { return };
        let mut canvas = Canvas::new(&gpu, GRID, 0).unwrap();
        let pixels = painted(SIZE, |_, _| [100, 100, 100]);
        (0..GRID.count()).for_each(|t| canvas.tile(1, t, &cut(&pixels, t)));
        canvas.draw().unwrap();
        let window = texture(&gpu, (SIZE.0, SIZE.1 + 100), None);
        // 30 by 60 pixels, half see-through, half on the bar at the top.
        let label = texture(&gpu, (30, 60), Some(&[200, 0, 100, 128].repeat(30 * 60)));
        canvas.show(&window, Some((&gpu.view(&label).unwrap(), (12, 20)))).unwrap();
        let seen = gpu.pixels(&window).unwrap();
        for y in 0..200 {
            for x in 0..100 {
                let at = ((y * SIZE.0 + x) * 4) as usize;
                let labelled = (12..42).contains(&x) && (20..80).contains(&y);
                let expected = match (labelled, y < 50) {
                    (true, true) => [100, 0, 50],
                    (true, false) => [150, 50, 100],
                    (false, true) => [0; 3],
                    (false, false) => [100; 3],
                };
                assert!(seen[at..at + 3].iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1), "({x}, {y}) is {:?}", &seen[at..at + 3]);
            }
        }
    }

    #[test]
    fn scaling_keeps_colours_and_edges() {
        let Ok(gpu) = Gpu::new() else { return };
        let mut canvas = Canvas::new(&gpu, GRID, 0).unwrap();
        let half = |x| if x < SIZE.0 / 2 { [30, 60, 90] } else { [250, 240, 230] };
        let pixels = painted(SIZE, |x, _| half(x));
        (0..GRID.count()).for_each(|t| canvas.tile(1, t, &cut(&pixels, t)));
        canvas.draw().unwrap();
        for size in [(683, 384), (1000, 562), (2732, 1536)] {
            let window = texture(&gpu, size, None);
            canvas.show(&window, None).unwrap();
            let seen = gpu.pixels(&window).unwrap();
            for x in (0..size.0).filter(|x| x.abs_diff(size.0 / 2) > 5) {
                let at = ((size.1 / 2 * size.0 + x) * 4) as usize;
                assert_eq!(seen[at..at + 3], half(x * SIZE.0 / size.0), "{size:?} column {x}");
            }
        }
    }

    #[test]
    fn the_picture_keeps_its_shape() {
        assert_eq!(fit((1920, 1080), (1920, 1080)), (0, 0, 1920, 1080));
        assert_eq!(fit((2560, 1440), (1920, 1200)), (0, 60, 1920, 1080));
        assert_eq!(fit((1280, 1024), (1920, 1080)), (285, 0, 1350, 1080));
        assert_eq!(fit((1920, 1080), (0, 0)), (0, 0, 0, 0));
    }
}
