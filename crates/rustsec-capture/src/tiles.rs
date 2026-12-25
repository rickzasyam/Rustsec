//! Exact pixels: finds the parts of the screen that changed, on the graphics card, and packs
//! them without losing anything.

use crate::gpu::{compile, Gpu};
use crate::scene::{Grid, TILE};
use anyhow::{Context, Result};
use windows::core::{s, Interface};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const COMPARE: &str = r"
Texture2D<float4> now : register(t0);
Texture2D<float4> before : register(t1);
RWByteAddressBuffer changed : register(u0);
[numthreads(8, 8, 1)]
void main(uint3 at : SV_DispatchThreadID) {
    if (any(now[at.xy].rgb != before[at.xy].rgb)) {
        uint width, height;
        now.GetDimensions(width, height);
        changed.Store((at.y / 64 * ((width + 63) / 64) + at.x / 64) * 4, 1);
    }
}";

/// Tiles are collected on a square of this many by this many before the processor reads them.
const SHEET: u32 = 16;

pub struct Tiles {
    gpu: Gpu,
    grid: Grid,
    compare: ID3D11ComputeShader,
    /// One number per tile, not zero when it changed, and a copy the processor can read.
    flags: (ID3D11Buffer, ID3D11UnorderedAccessView, ID3D11Buffer),
    sheet: ID3D11Texture2D,
}

impl Tiles {
    pub fn new(gpu: &Gpu, grid: Grid) -> Result<Self> {
        let size = grid.count() as u32 * 4;
        let (mut compare, mut flags, mut view, mut copy) = (None, None, None, None);
        let raw = D3D11_BUFFER_DESC {
            ByteWidth: size,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            MiscFlags: D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS.0 as u32,
            ..Default::default()
        };
        let readable = D3D11_BUFFER_DESC {
            ByteWidth: size,
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let as_numbers = D3D11_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
            Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D11_BUFFER_UAV { FirstElement: 0, NumElements: size / 4, Flags: D3D11_BUFFER_UAV_FLAG_RAW.0 as u32 },
            },
        };
        unsafe {
            let device = &gpu.device;
            device.CreateComputeShader(&compile(COMPARE, s!("main"), s!("cs_5_0"))?, None, Some(&mut compare))?;
            device.CreateBuffer(&raw, None, Some(&mut flags))?;
            device.CreateBuffer(&readable, None, Some(&mut copy))?;
        }
        let missing = "the graphics card gave nothing";
        let flags = flags.context(missing)?;
        unsafe { gpu.device.CreateUnorderedAccessView(&flags, Some(&as_numbers), Some(&mut view))? };
        Ok(Self {
            gpu: gpu.clone(),
            grid,
            compare: compare.context(missing)?,
            flags: (flags, view.context(missing)?, copy.context(missing)?),
            sheet: gpu.readable((SHEET * TILE, SHEET * TILE), DXGI_FORMAT_B8G8R8A8_UNORM)?,
        })
    }

    /// Starts looking for tiles that differ between two pictures of the screen. The graphics card
    /// can do other work before [`Tiles::changed`] waits for the answer.
    pub fn compare(&self, now: &ID3D11Texture2D, before: &ID3D11Texture2D) -> Result<()> {
        let (flags, view, copy) = &self.flags;
        let pictures = [Some(self.gpu.view(now)?), Some(self.gpu.view(before)?)];
        unsafe {
            let c = &self.gpu.context;
            c.ClearUnorderedAccessViewUint(view, &[0; 4]);
            c.CSSetShader(&self.compare, None);
            c.CSSetShaderResources(0, Some(&pictures));
            c.CSSetUnorderedAccessViews(0, 1, Some(&Some(view.clone())), None);
            c.Dispatch(self.grid.width.div_ceil(8), self.grid.height.div_ceil(8), 1);
            // A picture still tied to the shader could not be drawn into again.
            c.CSSetShaderResources(0, Some(&[None, None]));
            c.CopyResource(copy, flags);
        }
        Ok(())
    }

    pub fn changed(&self) -> Result<Vec<usize>> {
        self.gpu.map(&self.flags.2.cast()?, |data, _| {
            let flags = unsafe { std::slice::from_raw_parts(data.cast::<u32>(), self.grid.count()) };
            (0..flags.len()).filter(|i| flags[*i] != 0).collect()
        })
    }

    /// The pixels of these tiles, as BGRA rows without gaps.
    pub fn read(&self, picture: &ID3D11Texture2D, tiles: &[usize]) -> Result<Vec<Vec<u8>>> {
        let mut all = Vec::with_capacity(tiles.len());
        let place = |i: usize| (i as u32 % SHEET * TILE, i as u32 / SHEET * TILE);
        for group in tiles.chunks((SHEET * SHEET) as usize) {
            for (i, tile) in group.iter().enumerate() {
                let ((x, y, w, h), (to_x, to_y)) = (self.grid.rect(*tile), place(i));
                let from = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
                unsafe { self.gpu.context.CopySubresourceRegion(&self.sheet, 0, to_x, to_y, 0, picture, 0, Some(&from)) };
            }
            self.gpu.map(&self.sheet.cast()?, |data, pitch| {
                for (i, tile) in group.iter().enumerate() {
                    let ((_, _, w, h), (x, y)) = (self.grid.rect(*tile), place(i));
                    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
                    for row in y..y + h {
                        let start = row as usize * pitch + x as usize * 4;
                        pixels.extend_from_slice(unsafe { std::slice::from_raw_parts(data.add(start), w as usize * 4) });
                    }
                    all.push(pixels);
                }
            })?;
        }
        Ok(all)
    }
}

/// How the pixels are laid out before compression; the first byte of every packed tile.
const PLAIN: u8 = 0;
/// The difference with the pixel before, one colour after the other: smaller for photos.
const DIFFERENCES: u8 = 1;

pub struct Packer(zstd::bulk::Compressor<'static>);

impl Packer {
    pub fn new() -> Result<Self> {
        Ok(Self(zstd::bulk::Compressor::new(1)?))
    }

    pub fn pack(&mut self, bgra: &[u8]) -> Result<Vec<u8>> {
        let pixels = bgra.len() / 4;
        let mut raw = Vec::with_capacity(pixels * 3);
        bgra.chunks_exact(4).for_each(|p| raw.extend_from_slice(&p[..3]));
        let mut packed = self.0.compress(&raw)?;
        let mut kind = PLAIN;
        if packed.len() > raw.len() / 4 {
            let mut last = [0; 3];
            for (i, p) in bgra.chunks_exact(4).enumerate() {
                // Colours mostly rise and fall together, so store them relative to green.
                let this = [p[1], p[0].wrapping_sub(p[1]), p[2].wrapping_sub(p[1])];
                (0..3).for_each(|c| raw[c * pixels + i] = this[c].wrapping_sub(last[c]));
                last = this;
            }
            let photo = self.0.compress(&raw)?;
            if photo.len() < packed.len() {
                (packed, kind) = (photo, DIFFERENCES);
            }
        }
        packed.insert(0, kind);
        Ok(packed)
    }
}

pub struct Unpacker(zstd::bulk::Decompressor<'static>);

impl Unpacker {
    pub fn new() -> Result<Self> {
        Ok(Self(zstd::bulk::Decompressor::new()?))
    }

    /// Undoes [`Packer::pack`]. `None` when the data is not a tile of this many pixels.
    pub fn unpack(&mut self, data: &[u8], pixels: usize) -> Option<Vec<u8>> {
        let (kind, packed) = data.split_first()?;
        let raw = self.0.decompress(packed, pixels * 3).ok().filter(|r| r.len() == pixels * 3)?;
        let mut bgra = Vec::with_capacity(pixels * 4);
        match *kind {
            PLAIN => raw.chunks_exact(3).for_each(|p| bgra.extend_from_slice(&[p[0], p[1], p[2], 255])),
            DIFFERENCES => {
                let mut last = [0u8; 3];
                for i in 0..pixels {
                    (0..3).for_each(|c| last[c] = last[c].wrapping_add(raw[c * pixels + i]));
                    let [green, blue, red] = last;
                    bgra.extend_from_slice(&[blue.wrapping_add(green), green, red.wrapping_add(green), 255]);
                }
            }
            _ => return None,
        }
        Some(bgra)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, RngCore, SeedableRng};
    use rand::rngs::StdRng;

    /// Black text on white, more or less.
    fn text(rng: &mut StdRng, pixels: usize) -> Vec<u8> {
        (0..pixels).flat_map(|_| if rng.gen_bool(0.1) { [0, 0, 0, 255] } else { [255, 255, 255, 255] }).collect()
    }

    fn photo(width: usize, height: usize) -> Vec<u8> {
        (0..width * height)
            .flat_map(|i| {
                let (x, y) = ((i % width) as f32, (i / width) as f32);
                let light = 90.0 + 60.0 * (x / 23.0).sin() + 40.0 * (y / 17.0).cos();
                [light as u8, (light * 1.2) as u8, (light * 1.4) as u8, 255]
            })
            .collect()
    }

    #[test]
    fn a_tile_comes_back_exactly() {
        let mut rng = StdRng::seed_from_u64(1);
        let mut noise = vec![0; 64 * 64 * 4];
        rng.fill_bytes(&mut noise);
        let (mut packer, mut unpacker) = (Packer::new().unwrap(), Unpacker::new().unwrap());
        for tile in [text(&mut rng, 64 * 64), photo(64, 64), text(&mut rng, 22 * 64), photo(64, 3), noise] {
            let packed = packer.pack(&tile).unwrap();
            let back = unpacker.unpack(&packed, tile.len() / 4).unwrap();
            assert!(tile.chunks(4).zip(back.chunks(4)).all(|(a, b)| a[..3] == b[..3] && b[3] == 255));
        }
    }

    #[test]
    fn a_photo_shrinks_too() {
        let tile = photo(64, 64);
        let packed = Packer::new().unwrap().pack(&tile).unwrap();
        assert!(!packed.is_empty() && packed.len() < 64 * 64 * 3 / 4, "{} bytes", packed.len());
    }

    #[test]
    fn broken_tiles_are_refused() {
        let mut rng = StdRng::seed_from_u64(2);
        let good = Packer::new().unwrap().pack(&text(&mut rng, 64 * 64)).unwrap();
        let mut unpacker = Unpacker::new().unwrap();
        let mut unpack = |data: &[u8], pixels| unpacker.unpack(data, pixels);
        assert!(unpack(&good, 64 * 64).is_some());
        assert_eq!(unpack(&good, 64 * 63), None);
        assert_eq!(unpack(&good[..good.len() / 2], 64 * 64), None);
        assert_eq!(unpack(&[], 64 * 64), None);
        for _ in 0..200 {
            let mut bad = good.clone();
            let at = rng.gen_range(0..bad.len());
            bad[at] ^= 1 << rng.gen_range(0..8);
            let _ = unpack(&bad, 64 * 64); // wrong pixels are fine here, a crash is not
        }
    }

    /// A screen whose last column and row of tiles are cut off, like most real ones.
    const GRID: Grid = Grid { width: 1366, height: 768 };

    fn picture(gpu: &Gpu, pixels: &[u8]) -> ID3D11Texture2D {
        gpu.texture((GRID.width, GRID.height), DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_SHADER_RESOURCE, Some(pixels)).unwrap()
    }

    fn noise(seed: u64) -> Vec<u8> {
        let mut pixels = vec![0; (GRID.width * GRID.height * 4) as usize];
        StdRng::seed_from_u64(seed).fill_bytes(&mut pixels);
        pixels
    }

    #[test]
    fn only_changed_tiles_are_found() {
        let Ok(gpu) = Gpu::new() else { return };
        let before = noise(3);
        let mut now = before.clone();
        let last = GRID.count() - 1;
        for (tile, colour) in [(0, 0), (21, 1), (100, 2), (last, 0)] {
            let (x, y, w, h) = GRID.rect(tile);
            now[(((y + h - 1) * GRID.width + x + w - 1) * 4 + colour) as usize] ^= 1;
        }
        now[(5 * 64 * 4) + 3] ^= 0xFF; // Windows leaves rubbish in the fourth byte
        let tiles = Tiles::new(&gpu, GRID).unwrap();
        let (now, before) = (picture(&gpu, &now), picture(&gpu, &before));
        for _ in 0..3 {
            tiles.compare(&now, &before).unwrap();
            assert_eq!(tiles.changed().unwrap(), vec![0, 21, 100, last]);
            tiles.compare(&now, &now).unwrap();
            assert_eq!(tiles.changed().unwrap(), vec![]);
        }
    }

    #[test]
    fn tiles_are_read_exactly() {
        let Ok(gpu) = Gpu::new() else { return };
        let pixels = noise(4);
        let tiles = Tiles::new(&gpu, GRID).unwrap();
        let all: Vec<usize> = (0..GRID.count()).rev().chain([5, 5]).collect();
        let read = tiles.read(&picture(&gpu, &pixels), &all).unwrap();
        assert_eq!(read.len(), all.len());
        for (tile, got) in all.iter().zip(read) {
            let (x, y, w, h) = GRID.rect(*tile);
            let want: Vec<u8> = (y..y + h)
                .flat_map(|row| &pixels[((row * GRID.width + x) * 4) as usize..][..(w * 4) as usize])
                .copied()
                .collect();
            assert!(got == want, "tile {tile}");
        }
    }
}
