//! Looks at the screen (DXGI desktop duplication). Pictures stay on the graphics card.

use crate::gpu::Gpu;
use crate::scene::Grid;
use anyhow::{bail, ensure, Context, Result};
use rustsec_protocol::wire::CursorShape;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{E_ACCESSDENIED, RECT};
use windows::Win32::Graphics::Direct3D11::{ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Something with pictures to share: a real screen, or a painted one in tests.
pub trait Screen {
    fn gpu(&self) -> &Gpu;
    fn grid(&self) -> Grid;
    /// Waits until something changes. An error means that the screen has to be opened again.
    fn next(&mut self, timeout: Duration) -> Result<News>;
    fn now(&self) -> &ID3D11Texture2D;
    /// The picture before [`Screen::now`].
    fn before(&self) -> &ID3D11Texture2D;
}

#[derive(Debug, Default)]
pub struct News {
    /// There is a new picture, and this is when it appeared.
    pub picture: Option<Instant>,
    pub pointer: Option<CursorShape>,
}

pub struct Capturer {
    gpu: Gpu,
    grid: Grid,
    /// Where this screen sits on the whole desktop.
    pub place: RECT,
    duplication: IDXGIOutputDuplication,
    pictures: [ID3D11Texture2D; 2],
    newest: usize,
    /// Set until the first real picture is in.
    waiting_since: Option<Instant>,
}

impl Capturer {
    /// `screen` counts the monitors round and round, starting with the main one. `resize` gets the
    /// monitor's name and says whether it changed its size.
    pub fn new(screen: u32, mut resize: impl FnMut([u16; 32]) -> bool) -> Result<Self> {
        unsafe {
            let (gpu, output) = loop {
                let gpu = Gpu::new()?;
                let adapter = gpu.device.cast::<IDXGIDevice>()?.GetAdapter()?;
                let mut outputs: Vec<_> = (0..).map_while(|i| adapter.EnumOutputs(i).ok()).collect();
                outputs.sort_by_key(|o| o.GetDesc().is_ok_and(|d| (d.DesktopCoordinates.left, d.DesktopCoordinates.top) != (0, 0)));
                ensure!(!outputs.is_empty(), "no monitor is switched on");
                let output = outputs.swap_remove(screen as usize % outputs.len());
                if !resize(output.GetDesc()?.DeviceName) {
                    break (gpu, output);
                }
                // Changing takes a moment, and everything asked before that is out of date.
                std::thread::sleep(Duration::from_millis(220));
            };
            let place = output.GetDesc()?.DesktopCoordinates;
            let duplication = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&gpu.device);
            let duplication = match duplication {
                Err(e) if e.code() == E_ACCESSDENIED => bail!("it is locked, or Windows asks for permission there"),
                other => other?,
            };
            let mode = duplication.GetDesc().ModeDesc;
            let grid = Grid { width: mode.Width, height: mode.Height };
            let picture = || {
                let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
                gpu.texture((grid.width, grid.height), DXGI_FORMAT_B8G8R8A8_UNORM, bind, None)
            };
            let pictures = [picture()?, picture()?];
            Ok(Self { gpu, grid, place, duplication, pictures, newest: 0, waiting_since: Some(Instant::now()) })
        }
    }

    fn take(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, desktop: Option<IDXGIResource>) -> Result<News> {
        let mut news = News::default();
        if info.PointerShapeBufferSize > 0 {
            let mut data = vec![0; info.PointerShapeBufferSize as usize];
            let (mut used, mut shape) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
            unsafe { self.duplication.GetFramePointerShape(data.len() as u32, data.as_mut_ptr().cast(), &mut used, &mut shape)? };
            data.truncate(used as usize);
            news.pointer = Some(CursorShape {
                kind: shape.Type,
                width: shape.Width,
                height: shape.Height,
                pitch: shape.Pitch,
                hot: (shape.HotSpot.x, shape.HotSpot.y),
                data,
            });
        }
        // Without a time this is only about the pointer, or the empty picture Windows starts with.
        if info.LastPresentTime != 0 {
            let desktop: ID3D11Texture2D = desktop.context("no picture")?.cast()?;
            self.newest = 1 - self.newest;
            self.waiting_since = None;
            unsafe { self.gpu.context.CopyResource(self.now(), &desktop) };
            news.picture = Some(moment(info.LastPresentTime)?);
        }
        Ok(news)
    }
}

impl Screen for Capturer {
    fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    fn grid(&self) -> Grid {
        self.grid
    }

    fn now(&self) -> &ID3D11Texture2D {
        &self.pictures[self.newest]
    }

    fn before(&self) -> &ID3D11Texture2D {
        &self.pictures[1 - self.newest]
    }

    fn next(&mut self, timeout: Duration) -> Result<News> {
        let (mut info, mut desktop) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
        match unsafe { self.duplication.AcquireNextFrame(timeout.as_micros().div_ceil(1000) as u32, &mut info, &mut desktop) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if self.waiting_since.is_some_and(|t| t.elapsed() > Duration::from_millis(100)) {
                    // A screen where nothing moves sends no picture, so ask all windows to draw again.
                    self.waiting_since = Some(Instant::now());
                    let _ = unsafe { RedrawWindow(None, None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_FRAME) };
                }
                return Ok(News::default());
            }
            other => other?,
        }
        let news = self.take(&info, desktop);
        unsafe { self.duplication.ReleaseFrame()? };
        news
    }
}

/// Windows counts time in its own ticks.
fn moment(ticks: i64) -> Result<Instant> {
    let (mut now, mut per_second) = (0, 0);
    unsafe {
        QueryPerformanceCounter(&mut now)?;
        QueryPerformanceFrequency(&mut per_second)?;
    }
    let ago = Duration::from_secs_f64((now - ticks).max(0) as f64 / per_second as f64);
    Ok(Instant::now().checked_sub(ago).unwrap_or_else(Instant::now))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows hands out an empty picture first; a viewer would start with a black flash.
    /// Uses the real screen, but keeps nothing of it.
    #[test]
    fn the_first_picture_is_the_real_screen() {
        for round in 0..5 {
            let Ok(mut screen) = Capturer::new(0, |_| false) else { return };
            let start = Instant::now();
            while screen.next(Duration::from_millis(50)).unwrap().picture.is_none() {
                assert!(start.elapsed() < Duration::from_secs(3), "round {round}: no picture");
            }
            let pixels = screen.gpu.pixels(screen.now()).unwrap();
            assert!(pixels.chunks(4).any(|p| p[..3] != pixels[..3]), "round {round}: an empty picture");
        }
    }
}
