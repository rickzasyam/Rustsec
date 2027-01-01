//! The viewer's side of the picture: decodes video, unpacks exact tiles and puts them together.

use crate::gui::{gdi, DARK, LOGO, WHITE};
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
use windows::core::{w, Interface, HSTRING};
use windows::Win32::Foundation::{HWND, RECT, SIZE};
use windows::Win32::Graphics::Direct3D11::{ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE};
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Dxgi::{Common::*, *};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsWindow};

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

/// What lies over the picture: the button that opens the menu, and a line of text at the top.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bar {
    pub button: bool,
    /// Its parts are separated by " | ".
    pub text: String,
    pub dpi: u32,
    /// Of the window.
    pub width: i32,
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

/// Gives every picture a refresh of the screen for itself. Of two that come between the same two
/// refreshes one is never seen, and the next refresh has nothing new: that looks like stutter.
/// Remembers how long the last pictures had to wait, one after the other without a break.
#[derive(Default)]
struct Turns(Vec<Duration>);

impl Turns {
    /// Waits for the turn of a picture that takes `work` to paint. As long as the one before it is
    /// not on the screen, `next` tells how long it is until the next refresh.
    fn wait(&mut self, work: Duration, mut next: impl FnMut() -> Option<Duration>, mut sleep: impl FnMut(Duration)) {
        // Windows takes what is ready 4 ms before a refresh. All of them came so early that one
        // refresh sooner would have done as well.
        let early = self.0.len() >= 30 && self.0.drain(..).all(|w| w > work + Duration::from_millis(5));
        let mut waited = Duration::ZERO;
        // The one before may have missed a refresh, but not two. A hidden window never shows it.
        for _ in 0..if early { 0 } else { 2 } {
            let Some(next) = next() else { break };
            // Windows needs a moment to tell that it is on the screen.
            let time = next + Duration::from_micros(600);
            sleep(time);
            waited += time;
        }
        if waited.is_zero() {
            self.0.clear();
        } else {
            self.0.push(waited);
        }
    }
}

/// Whether the last picture is not on the screen yet.
fn waiting(swap: &IDXGISwapChain1) -> bool {
    let mut seen = DXGI_FRAME_STATISTICS::default();
    unsafe { swap.GetFrameStatistics(&mut seen).is_ok() && swap.GetLastPresentCount().is_ok_and(|last| seen.PresentCount < last) }
}

/// How long until the screen refreshes again.
fn next_refresh() -> Option<Duration> {
    let mut timing = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
    let (mut now, mut per_second) = (0, 0);
    unsafe {
        DwmGetCompositionTimingInfo(None, &mut timing).ok()?;
        QueryPerformanceCounter(&mut now).ok()?;
        QueryPerformanceFrequency(&mut per_second).ok()?;
    }
    let (last, every) = (timing.qpcVBlank as i64, timing.qpcRefreshPeriod as i64);
    let ticks = every - (now - last).checked_rem_euclid(every)?;
    Some(Duration::from_secs_f64(ticks as f64 / per_second as f64))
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
    turns: Turns,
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
            // One on screen and one waiting. With only 1, every picture would wait for the screen here.
            device.SetMaximumFrameLatency(2)?;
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
            turns: Turns::default(),
            blank: Canvas::new(gpu, Grid { width: 64, height: 64 }, 0)?,
            bar: Bar::default(),
            label: None,
        })
    }

    fn work(&mut self, work: &Receiver<Paint>, shown: &mut watch::Sender<u32>, acts: &WeakUnboundedSender<ToHost>, shared: &Shared) -> Result<()> {
        // Asked for a new start already.
        let mut lost = false;
        let mut took = Duration::ZERO;
        while let Ok(first) = work.recv() {
            let mut batch: Vec<_> = std::iter::once(first).chain(work.try_iter()).collect();
            if batch.iter().any(|paint| matches!(paint, Paint::Message(Lane::Video, ..))) {
                self.turns.wait(took, || waiting(&self.swap).then(next_refresh).flatten(), std::thread::sleep);
                batch.extend(work.try_iter());
            }
            let begun = Instant::now();
            // The PC waits for its pictures to be shown, or to be of no use.
            let (mut newest, mut done) = (None, None);
            // Everything has to be decoded, but only the last picture is worth showing.
            for paint in batch {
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
                took = begun.elapsed();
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
            canvas.show(&back, self.label.as_ref().map(|l| (l, (0, 0))))?;
            // Without waiting: this one replaces a picture that is not on screen yet.
            self.swap.Present(0, DXGI_PRESENT(0)).ok()?;
        }
        Ok(())
    }
}

/// The bar as a picture that is as wide as the window: its size and BGRA pixels, see-through where
/// there is nothing. Nothing at all if there is neither button nor text.
fn draw(bar: &Bar) -> Result<Option<((u32, u32), Vec<u8>)>> {
    if !bar.button && bar.text.is_empty() {
        return Ok(None);
    }
    let button = bar.button();
    let (width, height, round) = (bar.width.max(button[2]), button[3], bar.scale(7));
    let header = |width, height: i32| BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER { biSize: 40, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, ..Default::default() },
        ..Default::default()
    };
    unsafe {
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(dc, &header(width, height), DIB_RGB_COLORS, &mut bits, None, 0)?;
        SelectObject(dc, bitmap);
        let (ground, mut covered) = (CreateSolidBrush(gdi(DARK)), vec![]);
        if bar.button {
            let logo: Vec<u8> = LOGO.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], 0]).collect();
            let [left, top, right, bottom] = button;
            // Averages the pixels that fall together.
            SetStretchBltMode(dc, HALFTONE);
            StretchDIBits(dc, left, top, right - left, bottom - top, 0, 0, 128, 128, Some(logo.as_ptr().cast()), &header(128, 128), DIB_RGB_COLORS, SRCCOPY);
            covered.push(button);
        }
        let (edge, gap) = (bar.scale(18), bar.scale(22));
        let fonts = [FW_NORMAL, FW_SEMIBOLD].map(|weight| {
            CreateFontW(-bar.scale(13), 0, 0, 0, weight.0 as i32, 0, 0, 0, DEFAULT_CHARSET.0.into(), 0, 0, CLEARTYPE_QUALITY.0.into(), 0, w!("Segoe UI"))
        });
        if !bar.text.is_empty() {
            let mut size = SIZE::default();
            // Each piece with its font and its distance from the beginning. The numbers stand out.
            let (mut pieces, mut long) = (vec![], edge);
            for part in bar.text.split(" | ") {
                let number = part.char_indices().zip(std::iter::once(' ').chain(part.chars())).find(|((_, c), before)| *before == ' ' && c.is_ascii_digit());
                let (name, value) = part.split_at(number.map_or(part.len(), |((at, _), _)| at));
                for (text, font) in [(name, fonts[0]), (value, fonts[1])].into_iter().filter(|(text, _)| !text.is_empty()) {
                    let text = HSTRING::from(text);
                    SelectObject(dc, font);
                    let _ = GetTextExtentPoint32W(dc, text.as_wide(), &mut size);
                    pieces.push((text, font, long));
                    long += size.cx;
                }
                long += gap;
            }
            long += edge - gap;
            // In the middle, but never on the button.
            let left = ((width - long) / 2).max(if bar.button { button[2] + edge } else { 0 });
            let bottom = bar.scale(28);
            FillRect(dc, &RECT { left, top: 0, right: left + long, bottom }, ground);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, gdi(WHITE));
            for (text, font, at) in pieces {
                SelectObject(dc, font);
                let _ = TextOutW(dc, left + at, (bottom - size.cy) / 2, text.as_wide());
            }
            // Only the lower corners are round.
            covered.push([left, -round, left + long, bottom]);
        }
        let _ = GdiFlush();
        let mut pixels = std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize).to_vec();
        let _ = DeleteDC(dc);
        let _ = (DeleteObject(bitmap), DeleteObject(ground), fonts.map(|font| DeleteObject(font)));
        // Windows leaves the last byte empty. Here it says how much of the PC's picture is covered.
        for [left, top, right, bottom] in covered {
            // How far the middle of a pixel lies in a corner, along one side.
            let corner = |p: i32, from: i32, to: i32| ((from + round) as f32 - p as f32 - 0.5).max(p as f32 + 0.5 - (to - round) as f32).max(0.0);
            for y in top.max(0)..bottom {
                for x in left..right.min(width) {
                    let inside = (round as f32 + 0.5 - corner(x, left, right).hypot(corner(y, top, bottom))).clamp(0.0, 1.0);
                    pixels[((y * width + x) * 4 + 3) as usize] = (235.0 * inside) as u8;
                }
            }
        }
        Ok(Some(((width as u32, height as u32), pixels)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::Viewer;
    use rustsec_capture::gpu_convert::Converter;
    use rustsec_capture::hw_encoder::HwVideoEncoder;
    use rand::{rngs::StdRng, Rng, SeedableRng};
    use rustsec_protocol::wire::encode;
    use std::cell::Cell;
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

    /// Shows a film with 60 pictures per second on a screen with 59.95, each of them late by
    /// `late(number)` ms. A picture has to be painted `lead` ms before a refresh to be shown by it.
    /// Returns how many refreshes had nothing new, and how old the pictures were on the screen, in ms.
    fn play(count: usize, lead: f64, mut late: impl FnMut(usize) -> f64) -> (usize, Vec<f64>) {
        const REFRESH: f64 = 1000.0 / 59.95;
        const WORK: f64 = 1.0;
        let time = |ms: f64| Duration::from_secs_f64(ms / 1000.0);
        let mut came: Vec<f64> = (0..count).map(|i| i as f64 * 1000.0 / 60.0 + late(i)).collect();
        // They come in order.
        (1..count).for_each(|i| came[i] = came[i].max(came[i - 1]));
        let (mut turns, now, mut shown, mut i) = (Turns::default(), Cell::new(0.0f64), vec![(0, 0)], 0);
        while i < count {
            now.set(now.get().max(came[i]));
            let last = shown.last().unwrap().0 as f64 * REFRESH;
            let next = || (now.get() < last).then(|| time(REFRESH - now.get() % REFRESH));
            turns.wait(time(WORK), next, |t| now.set(now.get() + t.as_secs_f64() * 1000.0));
            // Everything that has come by now, but only the newest is shown.
            i += came[i..].iter().take_while(|c| **c <= now.get()).count();
            now.set(now.get() + WORK);
            shown.push((((now.get() + lead) / REFRESH) as usize + 1, i - 1));
        }
        let empty = shown.windows(2).map(|w| (w[1].0 - w[0].0).saturating_sub(1)).sum();
        (empty, shown.iter().map(|(refresh, i)| *refresh as f64 * REFRESH - *i as f64 * 1000.0 / 60.0).collect())
    }

    #[test]
    fn pictures_that_come_unevenly_are_shown_evenly() {
        let mut dice = StdRng::seed_from_u64(7);
        // The second is a slow graphics chip.
        for (lead, late, most) in [(4.0, 12.0, 5), (8.0, 8.0, 20)] {
            let (empty, _) = play(3600, lead, |_| dice.gen_range(0.0..late));
            assert!(empty <= most, "{empty} refreshes in a minute had nothing new");
        }
    }

    #[test]
    fn nobody_waits_longer_than_needed() {
        let mut dice = StdRng::seed_from_u64(7);
        // Half a second without the radio, then ten quiet seconds.
        let (_, ages) = play(660, 4.0, |i| if (30..60).contains(&i) { 500.0 - (i - 30) as f64 * 16.0 } else { 3.0 });
        assert!(ages[300..].iter().all(|a| *a < 26.0), "{:?}", &ages[300..]);
        let (_, mut ages) = play(3600, 4.0, |_| dice.gen_range(0.0..6.0));
        ages.sort_by(f64::total_cmp);
        assert!(ages[ages.len() / 2] < 25.0, "{}", ages[ages.len() / 2]);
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
        assert!(draw(&Bar { dpi: 96, width: 1600, ..Default::default() }).unwrap().is_none());
        // What can be seen of it at the height of the button and right at the top.
        let seen = |button, text: &str, width| {
            let ((w, h), pixels) = draw(&Bar { button, text: text.into(), dpi: 144, width }).unwrap().unwrap();
            assert!((w as i32, h) == (width, 69) && pixels.len() == (w * h * 4) as usize);
            let bright = pixels.chunks(4).filter(|p| p[..3].iter().all(|c| *c > 200) && p[3] > 200).count();
            let row = |y: u32| (0..w).filter(|x| pixels[((y * w + x) * 4 + 3) as usize] > 0).collect::<Vec<_>>();
            (row(45), row(4), bright)
        };
        let (button, strip, bright) = seen(true, "", 1600);
        assert!(button == (18..72).collect::<Vec<_>>() && strip.is_empty() && bright > 200);
        let (button, strip, bright) = seen(false, "Network 9 ms | 60 fps", 1600);
        let (first, last) = (strip[0], strip[strip.len() - 1]);
        assert!(button.is_empty() && first > 400 && first.abs_diff(1599 - last) < 2 && bright > 200, "from {first} to {last}");
        // The text is not cut off: above and below it is some room.
        let ((w, _), pixels) = draw(&Bar { button: false, text: "60 fps | H.265".into(), dpi: 144, width: 800 }).unwrap().unwrap();
        let text: Vec<usize> = pixels.chunks(4).enumerate().filter(|(_, p)| p[0] > 200 && p[3] > 200).map(|(i, _)| i / w as usize).collect();
        assert!(text[0] >= 8 && text[text.len() - 1] < 42 - 8, "from {} to {}", text[0], text[text.len() - 1]);
        // In a narrow window the button stays free.
        assert!(seen(true, "Direct over the internet | Network 9 ms | 60 fps", 500).1[0] > 72);
    }
}
