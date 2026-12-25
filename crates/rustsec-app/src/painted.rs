//! A screen for tests that shows what they paint.

use anyhow::Result;
use rand::{rngs::StdRng, Rng, SeedableRng};
use rustsec_capture::dxgi::{News, Screen};
use rustsec_capture::gpu::Gpu;
use rustsec_capture::scene::Grid;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::{ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

/// A picture in memory, BGRA.
#[derive(Clone, PartialEq)]
pub struct Picture {
    pub grid: Grid,
    pub pixels: Vec<u8>,
}

impl Picture {
    /// A desktop with a wallpaper and lines of text on it.
    pub fn desktop(width: u32, height: u32) -> Self {
        let pixels = (0..width * height).flat_map(|i| {
            let (x, y) = ((i % width) as f32, (i / width) as f32);
            let light = 110.0 + 70.0 * (x / 97.0).sin() + 50.0 * (y / 61.0).cos();
            [light as u8, (light * 0.8) as u8, (light * 0.6) as u8, 255]
        });
        let mut new = Self { grid: Grid { width, height }, pixels: pixels.collect() };
        let mut rng = StdRng::seed_from_u64(1);
        (0..height / 40).for_each(|line| new.write(&mut rng, 80, line * 40, width / 2));
        new
    }

    /// Something like a line of text: black on white, 16 pixels high.
    pub fn write(&mut self, rng: &mut StdRng, x: u32, y: u32, width: u32) {
        for (y, x) in (y..(y + 16).min(self.grid.height)).flat_map(|y| (x..x + width).map(move |x| (y, x))) {
            let at = ((y * self.grid.width + x) * 4) as usize;
            self.pixels[at..at + 3].fill(if rng.gen_bool(0.2) { 0 } else { 255 });
        }
    }

    /// How different the other picture looks: the average difference per colour, squared.
    pub fn error(&self, other: &Self) -> f64 {
        let sum: u64 = self.pixels.iter().zip(&other.pixels).map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2)).sum();
        sum as f64 / self.pixels.len() as f64
    }
}

/// A screen that shows what the test paints.
pub struct Painted {
    gpu: Gpu,
    grid: Grid,
    pictures: [ID3D11Texture2D; 2],
    coming: Receiver<Picture>,
}

fn texture(gpu: &Gpu, picture: &Picture) -> ID3D11Texture2D {
    let (size, bind) = ((picture.grid.width, picture.grid.height), D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE);
    gpu.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, bind, Some(&picture.pixels)).unwrap()
}

impl Painted {
    /// Send it pictures and they appear; drop the sender and it is switched off.
    pub fn new(first: &Picture) -> (Self, Sender<Picture>) {
        let (show, coming) = channel();
        show.send(first.clone()).unwrap();
        let gpu = Gpu::new().unwrap();
        let black = Picture { grid: first.grid, pixels: vec![0; first.pixels.len()] };
        let pictures = [texture(&gpu, &black), texture(&gpu, &black)];
        (Self { gpu, grid: first.grid, pictures, coming }, show)
    }
}

impl Screen for Painted {
    fn gpu(&self) -> &Gpu {
        &self.gpu
    }
    fn grid(&self) -> Grid {
        self.grid
    }
    fn next(&mut self, timeout: Duration) -> Result<News> {
        match self.coming.recv_timeout(timeout) {
            Ok(picture) => {
                self.pictures.swap(0, 1);
                self.pictures[0] = texture(&self.gpu, &picture);
                Ok(News { picture: Some(Instant::now()), ..Default::default() })
            }
            Err(RecvTimeoutError::Timeout) => Ok(News::default()),
            Err(RecvTimeoutError::Disconnected) => anyhow::bail!("switched off"),
        }
    }
    fn now(&self) -> &ID3D11Texture2D {
        &self.pictures[0]
    }
    fn before(&self) -> &ID3D11Texture2D {
        &self.pictures[1]
    }
}
