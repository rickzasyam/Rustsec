//! The viewer's side of the picture: decodes video, unpacks exact tiles and puts them together.

use crate::viewer::Shared;
use anyhow::{bail, Context, Result};
use rustsec_capture::canvas::Canvas;
use rustsec_capture::gpu::Gpu;
use rustsec_capture::hw_decoder::HwVideoDecoder;
use rustsec_capture::scene::Grid;
use rustsec_capture::tiles::Unpacker;
use rustsec_net::link::Lane;
use rustsec_protocol::wire::{split, Codec, Head, Load, ToHost};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc::WeakUnboundedSender, watch};
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, RECT, SIZE};
use windows::Win32::Graphics::Direct3D11::{ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE};
use windows::Win32::Graphics::Dxgi::{Common::*, *};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{DrawIconEx, GetClientRect, IsWindow, LoadImageW, DI_NORMAL, HICON, IMAGE_ICON, LR_SHARED};

pub struct Painter {
    gpu: Gpu,
    pub canvas: Option<Canvas>,
    decoder: Option<HwVideoDecoder>,
    unpacker: Unpacker,
}

impl Painter {
    pub fn new(gpu: &Gpu) -> Result<Self> {
        Ok(Self { gpu: gpu.clone(), canvas: None, decoder: None, unpacker: Unpacker::new()? })
    }

    /// Takes in one message from a picture lane. After an error the PC has to start over.
    pub fn take(&mut self, message: &[u8]) -> Result<Head> {
        let (head, mut data) = split::<Head>(message).context("not a picture")?;
        match &head.load {
            Load::Video { codec, key, width, height, changed } => {
                let grid = Grid { width: (*width).into(), height: (*height).into() };
                let same_size = self.canvas.as_ref().is_some_and(|c| c.shown.grid == grid);
                if !same_size || !self.decoder.as_ref().is_some_and(|d| d.codec == *codec) {
                    if !key {
                        bail!("this picture needs the ones before it");
                    }
                    self.decoder = Some(HwVideoDecoder::new(&self.gpu, *codec, (grid.width & !1, grid.height & !1))?);
                }
                if !same_size {
                    self.canvas = Some(Canvas::new(&self.gpu, grid, head.scene)?);
                }
                let (Some(decoder), Some(canvas)) = (&mut self.decoder, &mut self.canvas) else { bail!("no canvas") };
                match decoder.decode(data) {
                    Ok(Some(picture)) => canvas.video(&picture, head.scene, changed)?,
                    Ok(None) => {}
                    Err(e) => {
                        self.decoder = None;
                        return Err(e);
                    }
                }
            }
            Load::Tiles(tiles) => {
                let canvas = self.canvas.as_mut().context("tiles before the first picture")?;
                for (tile, size) in tiles {
                    let (packed, rest) = data.split_at_checked(*size as usize).context("a tile is cut off")?;
                    data = rest;
                    let tile = usize::from(*tile);
                    // Asked first: a late tile from another screen size would not even unpack.
                    if canvas.shown.exact(head.scene, tile) {
                        let (_, _, w, h) = canvas.shown.grid.rect(tile);
                        let pixels = self.unpacker.unpack(packed, (w * h) as usize).context("a broken tile")?;
                        canvas.tile(head.scene, tile, &pixels);
                    }
                }
            }
        }
        Ok(head)
    }
}

/// Work for the thread that paints the window.
pub enum Paint {
    /// Another connection starts from nothing. What is on screen stays until its first picture.
    /// The newest message of the video lane that is on screen is reported here.
    Fresh(watch::Sender<u32>),
    /// Something from a picture lane, and when it appeared on the PC's own screen.
    Message(Lane, Vec<u8>, Instant),
    Redraw,
}

/// The strip at the top left: the button that opens the menu, and a line of text.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bar {
    pub button: bool,
    pub text: String,
    pub dpi: u32,
}

impl Bar {
    pub fn scale(&self, length: i32) -> i32 {
        length * self.dpi as i32 / 96
    }

    /// Left, top, right and bottom of the button in the window.
    pub fn button(&self) -> [i32; 4] {
        [12, 10, 12 + 36, 10 + 36].map(|n| self.scale(n))
    }
}

/// Paints the window until nobody has work for it any more.
pub fn run(mut gpu: Gpu, window: isize, work: Receiver<Paint>, acts: WeakUnboundedSender<ToHost>, shared: &Shared) {
    let window = HWND(window as _);
    let mut shown = watch::channel(0).0;
    loop {
        let stage = Stage::new(&gpu, window);
        let Err(e) = stage.and_then(|mut stage| stage.work(&work, &mut shown, &acts, shared)) else { return };
        if !unsafe { IsWindow(window) }.as_bool() {
            return;
        }
        // The graphics card was reset, or got a new driver.
        tracing::warn!("painting starts over: {e:#}");
        gpu = loop {
            std::thread::sleep(Duration::from_millis(300));
            if let Ok(gpu) = Gpu::new() {
                break gpu;
            }
        };
        ask(&acts, ToHost::Refresh);
    }
}

fn ask(acts: &WeakUnboundedSender<ToHost>, what: ToHost) {
    if let Some(acts) = acts.upgrade() {
        let _ = acts.send(what);
    }
}

struct Stage {
    gpu: Gpu,
    window: HWND,
    swap: IDXGISwapChain1,
    size: (u32, u32),
    painter: Painter,
    /// Shown until there is a picture.
    blank: Canvas,
    bar: Bar,
    label: Option<ID3D11ShaderResourceView>,
}

impl Stage {
    fn new(gpu: &Gpu, window: HWND) -> Result<Self> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            // One on screen, one waiting, and one to paint on: a newer picture replaces the waiting one.
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Scaling: DXGI_SCALING_NONE,
            ..Default::default()
        };
        let swap = unsafe {
            let device: IDXGIDevice1 = gpu.device.cast()?;
            device.SetMaximumFrameLatency(1)?;
            let factory: IDXGIFactory2 = device.GetAdapter()?.GetParent()?;
            let swap = factory.CreateSwapChainForHwnd(&gpu.device, window, &desc, None, None)?;
            factory.MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES)?;
            swap
        };
        Ok(Self {
            gpu: gpu.clone(),
            window,
            swap,
            size: (0, 0),
            painter: Painter::new(gpu)?,
            blank: Canvas::new(gpu, Grid { width: 64, height: 64 }, 0)?,
            bar: Bar::default(),
            label: None,
        })
    }

    fn work(&mut self, work: &Receiver<Paint>, shown: &mut watch::Sender<u32>, acts: &WeakUnboundedSender<ToHost>, shared: &Shared) -> Result<()> {
        // Asked for a new start already.
        let mut lost = false;
        while let Ok(first) = work.recv() {
            // The PC waits for its pictures to be shown, or to be of no use.
            let (mut newest, mut done) = (None, None);
            // Everything has to be decoded, but only the last picture is worth showing.
            for paint in std::iter::once(first).chain(work.try_iter()) {
                match paint {
                    Paint::Redraw => {}
                    Paint::Fresh(report) => {
                        *shown = report;
                        self.painter = Painter::new(&self.gpu)?;
                        (newest, done, lost) = (None, None, false);
                    }
                    Paint::Message(lane, data, since) => match self.painter.take(&data) {
                        Ok(head) => {
                            if let Load::Video { codec, width, height, .. } = head.load {
                                lost = false;
                                *shared.picture.lock().unwrap() = (width.into(), height.into());
                                shared.counts.lock().unwrap().codec = Some(codec);
                            }
                            if lane == Lane::Video {
                                (newest, done) = (Some(since), Some(head.id));
                            }
                        }
                        Err(e) => {
                            let Some((head, _)) = split::<Head>(&data) else { continue };
                            if lane == Lane::Video {
                                done = Some(head.id);
                            }
                            // Later pictures are of no use either, until a new start arrives.
                            if !std::mem::replace(&mut lost, true) || matches!(head.load, Load::Video { key: true, .. }) {
                                tracing::warn!("a picture could not be used: {e:#}");
                                if matches!(head.load, Load::Video { codec: Codec::Hevc, .. }) && shared.counts.lock().unwrap().codec.is_none() {
                                    // Not even the first one worked, so this PC only claims to know H.265.
                                    shared.hevc.store(false, Ordering::Relaxed);
                                }
                                ask(acts, ToHost::Refresh);
                            }
                        }
                    },
                }
            }
            self.show(shared)?;
            if let Some(id) = done {
                shown.send_replace(id);
            }
            if let Some(since) = newest {
                shared.counts.lock().unwrap().add(since);
            }
        }
        Ok(())
    }

    fn show(&mut self, shared: &Shared) -> Result<()> {
        let bar = shared.bar.lock().unwrap().clone();
        if self.bar != bar {
            self.label = match draw(&bar)? {
                Some((size, pixels)) => {
                    let label = self.gpu.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_SHADER_RESOURCE, Some(&pixels))?;
                    Some(self.gpu.view(&label)?)
                }
                None => None,
            };
            self.bar = bar;
        }
        unsafe {
            let mut inside = RECT::default();
            GetClientRect(self.window, &mut inside)?;
            let size = (inside.right as u32, inside.bottom as u32);
            if size.0 == 0 || size.1 == 0 {
                return Ok(());
            }
            if size != self.size {
                self.swap.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
                self.size = size;
            }
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let canvas = self.painter.canvas.as_mut().unwrap_or(&mut self.blank);
            canvas.draw()?;
            let [left, top, ..] = self.bar.button();
            canvas.show(&back, self.label.as_ref().map(|l| (l, (left, top))))?;
            // Without waiting: this one replaces a picture that is not on screen yet.
            self.swap.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }
}

/// The strip as a picture: its size and BGRA pixels. Nothing if it is empty.
fn draw(bar: &Bar) -> Result<Option<((u32, u32), Vec<u8>)>> {
    if !bar.button && bar.text.is_empty() {
        return Ok(None);
    }
    let text = HSTRING::from(&bar.text);
    let [left, top, right, bottom] = bar.button();
    let (side, height, gap) = (if bar.button { right - left } else { 0 }, bottom - top, bar.scale(10));
    unsafe {
        let dc = CreateCompatibleDC(None);
        let (normal, clear) = (FW_SEMIBOLD.0 as i32, CLEARTYPE_QUALITY.0.into());
        let font = CreateFontW(-bar.scale(14), 0, 0, 0, normal, 0, 0, 0, DEFAULT_CHARSET.0.into(), 0, 0, clear, 0, w!("Segoe UI"));
        SelectObject(dc, font);
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, text.as_wide(), &mut size);
        let width = side + if text.is_empty() { 0 } else { size.cx + 2 * gap };
        let header = BITMAPINFOHEADER { biSize: 40, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        SelectObject(dc, bitmap);
        let ground = CreateSolidBrush(COLORREF(0x0022_1810));
        FillRect(dc, &RECT { left: 0, top: 0, right: width, bottom: height }, ground);
        if bar.button {
            let icon = LoadImageW(GetModuleHandleW(None)?, PCWSTR(1 as _), IMAGE_ICON, 0, 0, LR_SHARED).unwrap_or_default();
            let edge = bar.scale(5);
            let _ = DrawIconEx(dc, edge, edge, HICON(icon.0), side - 2 * edge, side - 2 * edge, 0, None, DI_NORMAL);
        }
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        let _ = TextOutW(dc, side + gap, (height - size.cy) / 2, text.as_wide());
        let _ = GdiFlush();
        let mut pixels = std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize).to_vec();
        // Windows leaves this byte empty when it draws text.
        pixels.chunks_exact_mut(4).for_each(|p| p[3] = 235);
        let _ = DeleteDC(dc);
        let _ = (DeleteObject(bitmap), DeleteObject(font), DeleteObject(ground));
        Ok(Some(((width as u32, height as u32), pixels)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::Viewer;
    use rustsec_capture::gpu_convert::Converter;
    use rustsec_capture::hw_encoder::HwVideoEncoder;
    use rustsec_protocol::wire::encode;
    use std::sync::{Arc, Mutex};
    use windows::Win32::Graphics::Direct3D11::D3D11_BIND_RENDER_TARGET;

    /// Video messages for pictures of one colour.
    fn film(codec: Codec, ids: std::ops::RangeInclusive<u32>) -> Vec<Vec<u8>> {
        let gpu = Gpu::new().unwrap();
        let (w, h) = (1280, 720);
        let mut to_nv12 = Converter::to_nv12(&gpu, (w, h)).unwrap();
        let mut encoder = HwVideoEncoder::new(&gpu.device, w, h, 60, 8_000, codec == Codec::Hevc).unwrap();
        let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        ids.map(|id| {
            let picture = gpu.texture((w, h), DXGI_FORMAT_B8G8R8A8_UNORM, bind, Some(&vec![(id * 40) as u8; (w * h * 4) as usize])).unwrap();
            let video = encoder.encode_nv12_texture(to_nv12.convert(&picture, 0).unwrap(), id.into()).unwrap().unwrap();
            let load = Load::Video { codec: video.codec, key: video.is_keyframe, width: 1280, height: 720, changed: vec![0xFF; 30] };
            [encode(&Head { id, scene: id, sent: 0, age: 0, load }), video.data].concat()
        })
        .collect()
    }

    fn wait<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(done) = ready() {
                return done;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn pictures_reach_the_window_and_broken_ones_are_reported_once() {
        let saved = serde_json::from_str(r#"{"username":"ana","secret":"abc"}"#).unwrap();
        let (viewer, mut hands) = Viewer::open("test", Arc::new(Shared::new(Arc::new(Mutex::new(saved))))).unwrap();
        let film = film(Codec::H264, 1..=4);
        let send = |n: usize| viewer.paint.send(Paint::Message(Lane::Video, film[n].clone(), Instant::now() - Duration::from_millis(20))).unwrap();
        let (report, shown) = watch::channel(0);
        viewer.paint.send(Paint::Fresh(report)).unwrap();
        (0..2).for_each(send);
        wait("the pictures were not shown", || (*shown.borrow() == 2).then_some(()));
        assert_eq!(*viewer.shared.picture.lock().unwrap(), (1280, 720));
        let counts = std::mem::take(&mut *viewer.shared.counts.lock().unwrap());
        assert!((1..=2).contains(&counts.pictures) && counts.codec == Some(Codec::H264) && counts.worst >= Duration::from_millis(20), "{counts:?}");

        // The next connection starts in the middle of a film: no decoder can use that.
        let (report, shown) = watch::channel(0);
        viewer.paint.send(Paint::Fresh(report)).unwrap();
        (2..4).for_each(send);
        assert_eq!(wait("nobody asked for a new start", || hands.acts.try_recv().ok()), ToHost::Refresh);
        wait("the PC still waits until these are shown", || (*shown.borrow() == 4).then_some(()));
        let load = Load::Video { codec: Codec::H264, key: true, width: 0, height: 0, changed: vec![] };
        let unusable = encode(&Head { id: 5, scene: 5, sent: 0, age: 0, load });
        viewer.paint.send(Paint::Message(Lane::Video, unusable, Instant::now())).unwrap();
        assert_eq!(wait("the new start failed and nobody asked for another", || hands.acts.try_recv().ok()), ToHost::Refresh);
        send(0);
        wait("no picture after the new start", || (*shown.borrow() == 1).then_some(()));
        assert!(hands.acts.try_recv().is_err(), "asked twice");
    }

    #[test]
    fn the_bar_has_a_button_and_text() {
        assert!(draw(&Bar { dpi: 96, ..Default::default() }).unwrap().is_none());
        let button = Bar { button: true, text: String::new(), dpi: 144 };
        assert_eq!(draw(&button).unwrap().unwrap().0, (54, 54));
        let ((w, h), pixels) = draw(&Bar { text: "60 fps".into(), ..button }).unwrap().unwrap();
        assert!(w > 100 && h == 54 && pixels.len() == (w * h * 4) as usize);
        assert!(pixels.chunks(4).filter(|p| p[0] > 200 && p[1] > 200 && p[2] > 200).count() > 50, "no text");
    }
}
