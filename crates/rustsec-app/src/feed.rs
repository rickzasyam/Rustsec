//! The PC's side of the picture: exact pixels for what stands still, video for what moves.

use anyhow::Result;
use rustsec_capture::dxgi::Screen;
use rustsec_capture::gpu_convert::Converter;
use rustsec_capture::hw_encoder::HwVideoEncoder;
use rustsec_capture::scene::{Grid, Sender};
use rustsec_capture::tiles::{Packer, Tiles};
use rustsec_net::link::Lane;
use rustsec_net::pace::{Cargo, Pace};
use rustsec_protocol::wire::{encode, Codec, Head, Load, Settings, ToClient};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

/// A tile that packs worse than this is a photo.
const PHOTO: usize = 2048;

/// What the viewer wants to see.
#[derive(Debug, Clone, PartialEq)]
pub struct Wish {
    pub settings: Settings,
    /// Pictures per second the viewer can show.
    pub hz: u16,
    /// Whether the viewer can lay exact tiles over the video.
    pub tiles: bool,
    pub monitor: u32,
    /// Goes up when the viewer lost its place and everything has to be sent again.
    pub round: u32,
}

impl Wish {
    /// Changes in these need a new encoder or another screen.
    fn setup(&self) -> (Codec, Option<(u16, u16)>, u32, u32) {
        (self.settings.codec, self.settings.size, self.monitor, self.round)
    }
}

/// Shared with the thread that listens to the viewer.
pub struct Control {
    pub pace: Mutex<Pace>,
    /// `None` once the viewer is gone.
    pub wish: Mutex<Option<Wish>>,
}

/// Picks pictures for a viewer that shows fewer of them than the screen makes.
struct Beat {
    length: Duration,
    next: Instant,
}

impl Beat {
    fn new(hz: u16, now: Instant) -> Self {
        // One more: Windows calls 59.94 Hz 59, and no two clocks are the same.
        Self { length: Duration::from_secs_f64(1.0 / (f64::from(hz) + 1.0)), next: now }
    }

    /// How long the newest picture has to wait for its turn. A little too soon is fine: a screen
    /// that is exactly twice as fast would sometimes miss its turn by a hair, and that stutters.
    fn wait(&self, now: Instant) -> Duration {
        (self.next - self.length / 5).saturating_duration_since(now)
    }

    fn sent(&mut self, now: Instant) {
        self.next = self.next.max(now - self.length / 10) + self.length;
    }
}

/// Enough for good pictures: a twentieth of a bit per pixel. Above that, half the pictures at twice
/// the size each look no better (measured at 6 Mbps in 1080p: games 2 dB better, moving text 4 dB worse).
fn least_kbps(wish: &Wish, grid: Grid) -> u32 {
    if wish.settings.smooth_first { 0 } else { grid.width * grid.height / 1000 * u32::from(wish.hz) / 20 }
}

type Send = Box<dyn FnMut(Lane, &[&[u8]]) -> Result<()> + std::marker::Send>;

pub struct Feed {
    control: Arc<Control>,
    send: Send,
    clock: Instant,
    /// Counts on when the screen changes, so nothing new ever looks older than what was sent.
    scene: u32,
    videos: u32,
    tiles: u32,
}

impl Feed {
    pub fn new(control: Arc<Control>, send: Send) -> Self {
        Self { control, send, clock: Instant::now(), scene: 0, videos: 0, tiles: 0 }
    }

    /// `since` is when the picture appeared on the screen.
    fn send(&mut self, cargo: Cargo, load: Load, data: &[u8], since: Instant) -> Result<()> {
        let (lane, id) = match cargo {
            Cargo::Video => (Lane::Video, &mut self.videos),
            Cargo::Tiles => (Lane::Tiles, &mut self.tiles),
        };
        *id += 1;
        let id = *id;
        let age = since.elapsed().as_micros().div_ceil(100).min(u16::MAX.into()) as u16;
        let sent = self.clock.elapsed().as_micros() as u32;
        let head = encode(&Head { id, scene: self.scene, sent, age, load });
        self.control.pace.lock().unwrap().sent(cargo, id, head.len() + data.len(), Instant::now());
        (self.send)(lane, &[&head, data])
    }

    /// Shows this screen to the viewer until it has to be opened anew or nobody watches.
    pub fn share(&mut self, screen: &mut impl Screen) -> Result<()> {
        let control = self.control.clone();
        let Some(begun) = control.wish.lock().unwrap().clone() else { return Ok(()) };
        let (gpu, grid) = (screen.gpu().clone(), screen.grid());
        gpu.stay_awake();
        let (width, height) = (grid.width & !1, grid.height & !1);
        let tiles = Tiles::new(&gpu, grid)?;
        let mut to_nv12 = Converter::to_nv12(&gpu, (width, height))?;
        let kbps = control.pace.lock().unwrap().encoder_kbps(least_kbps(&begun, grid));
        let hevc = begun.settings.codec == Codec::Hevc;
        let mut encoder = HwVideoEncoder::new(&gpu.device, width, height, begun.hz.into(), kbps, hevc)?;
        let mut packer = Packer::new()?;
        let mut book = Sender::new(grid, self.scene, Instant::now());
        let mut beat = Beat::new(begun.hz, Instant::now());
        // The first picture as video, which tells the viewer the size of the screen.
        let mut first = None;
        let mut since = None;
        // Encoding a still picture again makes it sharper, for viewers that cannot show exact tiles.
        // The first pictures add nothing: the encoder still makes up for the size of the last big one.
        let mut polish = 0;
        let mut wait = beat.length;
        loop {
            let Some(wish) = control.wish.lock().unwrap().clone() else { return Ok(()) };
            if wish.setup() != begun.setup() {
                return Ok(());
            }
            let news = screen.next(wait)?;
            if let Some(shape) = news.pointer {
                (self.send)(Lane::Control, &[&encode(&ToClient::Shape(shape))])?;
            }
            if let Some(at) = news.picture {
                tiles.compare(screen.now(), screen.before())?;
                // Started now, because a busy graphics card makes everything that is asked later wait again.
                to_nv12.convert(screen.now(), 0)?;
                book.saw(tiles.changed()?, at);
                since = Some(at);
            }
            let Some(since) = since else { continue };
            self.scene = book.scene;

            let now = Instant::now();
            // When the screen is faster than the viewer, the next picture is fresher than this one held back.
            let turn = beat.wait(now);
            let due = turn.is_zero();
            let fresh = if wish.tiles && first.is_some() { book.fresh() } else { vec![] };
            let more = book.needs_video() || (polish > 0 && !wish.tiles && news.picture.is_none());
            // Nothing new to show: what is sent again is the screen of this moment, and not late.
            let since = if book.needs_video() { since } else { now };
            wait = if due { beat.length } else { turn };
            if more && (due || !fresh.is_empty()) {
                let (fits, kbps, room) = {
                    let mut pace = control.pace.lock().unwrap();
                    pace.set_max_kbps(wish.settings.max_kbps);
                    let kbps = if wish.settings.lock_bitrate { wish.settings.max_kbps } else { pace.encoder_kbps(least_kbps(&wish, grid)) };
                    // Ten milliseconds of the line: more than that is quicker as video.
                    (pace.picture_fits(now), kbps, pace.target_kbps() as usize * 125 / 100)
                };
                if !fits {
                    wait = Duration::from_millis(2);
                    continue;
                }
                if let Some((list, data)) = pack_all(&tiles, &mut packer, screen.now(), &fresh, room)? {
                    book.sent_exact(&fresh);
                    self.send(Cargo::Video, Load::Tiles(list), &data, since)?;
                }
                if due && (book.needs_video() || !wish.tiles) {
                    encoder.set_bitrate_kbps(kbps);
                    if let Some(video) = encoder.encode_nv12_texture(to_nv12.result(), self.videos.into())? {
                        beat.sent(now);
                        polish = if book.needs_video() { begun.hz } else { polish - 1 };
                        let changed = book.sent_video();
                        let (width, height) = (grid.width as u16, grid.height as u16);
                        let load = Load::Video { codec: video.codec, key: video.is_keyframe, width, height, changed };
                        self.send(Cargo::Video, load, &video.data, since)?;
                        first.get_or_insert(self.videos);
                    }
                }
            }
            // The lanes overtake each other, so exact tiles wait until the viewer knows the size.
            if wish.tiles && first.is_some_and(|id| control.pace.lock().unwrap().got.video >= id) {
                let room = control.pace.lock().unwrap().tile_room(now);
                let resting = book.resting(now);
                let (mut list, mut data) = (vec![], vec![]);
                'full: for group in resting.chunks(32) {
                    for (tile, pixels) in group.iter().zip(tiles.read(screen.now(), group)?) {
                        // A screen full of work must not keep the next picture waiting.
                        if data.len() >= room || now.elapsed() > Duration::from_millis(4) {
                            break 'full;
                        }
                        let packed = packer.pack(&pixels)?;
                        if packed.len() > PHOTO && book.heavy(*tile) {
                            continue;
                        }
                        list.push((*tile as u16, packed.len() as u32));
                        data.extend(packed);
                    }
                }
                if !resting.is_empty() {
                    wait = Duration::from_millis(2);
                }
                if !list.is_empty() {
                    book.sent_exact(&list.iter().map(|t| t.0.into()).collect::<Vec<_>>());
                    self.send(Cargo::Tiles, Load::Tiles(list), &data, since)?;
                }
            }
        }
    }
}

type Packed = (Vec<(u16, u32)>, Vec<u8>);

/// All of these tiles, or nothing when they need more room.
fn pack_all(tiles: &Tiles, packer: &mut Packer, picture: &ID3D11Texture2D, which: &[usize], room: usize) -> Result<Option<Packed>> {
    // Even an empty tile takes some bytes, so do not start on a screen full of them.
    if which.is_empty() || which.len() * 20 > room {
        return Ok(None);
    }
    let (mut list, mut data) = (vec![], vec![]);
    for group in which.chunks(32) {
        for (tile, pixels) in group.iter().zip(tiles.read(picture, group)?) {
            let packed = packer.pack(&pixels)?;
            list.push((*tile as u16, packed.len() as u32));
            data.extend(packed);
            if data.len() > room {
                return Ok(None);
            }
        }
    }
    Ok(Some((list, data)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::painted::{Painted, Picture};
    use crate::painter::Painter;
    use rand::{rngs::StdRng, Rng, SeedableRng};
    use rustsec_capture::gpu::Gpu;
    use rustsec_protocol::wire::{split, Codec, Got, Head, Load};
    use std::collections::VecDeque;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    const MS: Duration = Duration::from_millis(1);

    /// Which pictures of a screen with `from` per second go to a viewer with 60, as steps between them.
    fn steps(from: f64) -> Vec<usize> {
        let (start, mut dice) = (Instant::now(), StdRng::seed_from_u64(3));
        let mut beat = Beat::new(60, start);
        let mut due = |i: &usize| {
            let now = start + Duration::from_secs_f64(*i as f64 / from + dice.gen_range(0.0..0.001));
            let due = beat.wait(now).is_zero();
            if due {
                beat.sent(now);
            }
            due
        };
        let sent: Vec<_> = (0..1200).filter(&mut due).collect();
        sent.windows(2).map(|w| w[1] - w[0]).skip(2).collect()
    }

    #[test]
    fn a_screen_twice_as_fast_gives_every_second_picture() {
        for exactly in [119.88, 120.0, 120.1] {
            let steps = steps(exactly);
            assert!(steps.iter().all(|s| *s == 2), "{exactly} Hz: {steps:?}");
        }
        assert!(steps(60.0).iter().all(|s| *s == 1));
        let uneven = steps(164.8);
        let rate = 164.8 * uneven.len() as f64 / uneven.iter().sum::<usize>() as f64;
        assert!((57.0..61.5).contains(&rate), "{rate} pictures per second");
    }

    #[test]
    fn a_picture_that_comes_too_soon_waits_only_for_its_turn() {
        let start = Instant::now();
        let mut beat = Beat::new(60, start);
        beat.sent(start);
        // A film with 60 pictures per second on a screen with 165: some come after 12 ms.
        let wait = beat.wait(start + 12 * MS);
        assert!(wait <= 2 * MS, "{wait:?}");
        assert!(beat.wait(start + 6 * MS) >= 3 * MS);
    }

    #[test]
    fn pictures_are_given_up_only_when_they_would_look_bad() {
        let wish = |smooth_first, hz| {
            let settings = Settings { codec: Codec::Hevc, max_kbps: 30_000, size: None, smooth_first, lock_bitrate: false, sound: true, clipboard: true };
            Wish { settings, hz, tiles: true, monitor: 0, round: 0 }
        };
        let full_hd = Grid { width: 1920, height: 1080 };
        assert!((5_000..8_000).contains(&least_kbps(&wish(false, 60), full_hd)), "{}", least_kbps(&wish(false, 60), full_hd));
        assert!(least_kbps(&wish(false, 60), Grid { width: 2560, height: 1440 }) > 9_000);
        assert_eq!(least_kbps(&wish(true, 60), full_hd), 0, "all of them, whatever they look like");
    }

    /// PC and viewer without a network between them.
    struct Pair {
        control: Arc<Control>,
        screen: Option<Sender<Picture>>,
        feed: Option<JoinHandle<Feed>>,
        line: Receiver<(Lane, Vec<u8>)>,
        painter: Painter,
        gpu: Gpu,
        got: Got,
        rng: StdRng,
    }

    impl Pair {
        fn new(codec: Codec, tiles: bool, first: &Picture) -> Option<Self> {
            let gpu = Gpu::new().ok()?;
            // Without tiles the first picture has to be poor, or there is nothing to improve.
            let max_kbps = if tiles { 20_000 } else { 4_000 };
            let settings = Settings { codec, max_kbps, size: None, smooth_first: false, lock_bitrate: false, sound: true, clipboard: true };
            let control = Arc::new(Control {
                pace: Mutex::new(Pace::new(max_kbps, 10 * MS, Instant::now())),
                wish: Mutex::new(Some(Wish { settings, hz: 60, tiles, monitor: 0, round: 0 })),
            });
            let (to, line) = channel();
            let send = Box::new(move |lane, parts: &[&[u8]]| Ok(to.send((lane, parts.concat()))?));
            let mut new = Self {
                feed: None,
                screen: None,
                line,
                painter: Painter::new(&gpu).unwrap(),
                gpu,
                got: Got::default(),
                rng: StdRng::seed_from_u64(9),
                control: control.clone(),
            };
            new.switch_on(Feed::new(control, send), first);
            Some(new)
        }

        fn switch_on(&mut self, mut feed: Feed, first: &Picture) {
            let (mut screen, show) = Painted::new(first);
            self.screen = Some(show);
            self.feed = Some(std::thread::spawn(move || {
                let _ = feed.share(&mut screen);
                feed
            }));
        }

        /// The same viewer goes on with a new screen, as after a change of resolution.
        fn new_screen(&mut self, first: &Picture) {
            self.screen = None;
            let feed = self.feed.take().unwrap().join().unwrap();
            self.switch_on(feed, first);
        }

        fn show(&self, picture: &Picture) {
            self.screen.as_ref().unwrap().send(picture.clone()).unwrap();
        }

        fn deliver(&mut self, lane: Lane, message: &[u8]) -> Head {
            let head = split::<Head>(message).unwrap().0;
            if lane == Lane::Video { self.got.video = head.id } else { self.got.tiles = head.id }
            self.painter.take(message).unwrap();
            self.got.shown = self.got.video;
            self.control.pace.lock().unwrap().arrived(self.got, None, Instant::now());
            head
        }

        /// Delivers everything until the line has been silent for a while. The lanes overtake
        /// each other at random, as they do on a real line.
        fn settle(&mut self) -> Vec<(Lane, Head)> {
            let (mut lanes, mut all, mut last) = ([VecDeque::new(), VecDeque::new()], vec![], Instant::now());
            // On a busy test machine it takes a while to start an encoder.
            while last.elapsed() < if self.painter.canvas.is_some() { 400 * MS } else { 5000 * MS } {
                if let Ok((lane, message)) = self.line.recv_timeout(5 * MS) {
                    lanes[usize::from(lane == Lane::Tiles)].push_back((lane, message));
                }
                for queue in &mut lanes {
                    let some = self.rng.gen_range(0..=queue.len());
                    for (lane, message) in queue.drain(..some).collect::<Vec<_>>() {
                        all.push((lane, self.deliver(lane, &message)));
                        last = Instant::now();
                    }
                }
            }
            all
        }

        fn seen(&mut self) -> Picture {
            let canvas = self.painter.canvas.as_mut().expect("nothing was painted");
            let grid = canvas.shown.grid;
            let mut pixels = self.gpu.pixels(canvas.draw().unwrap()).unwrap();
            pixels.chunks_mut(4).for_each(|p| p[3] = 255);
            Picture { grid, pixels }
        }
    }

    fn videos(sent: &[(Lane, Head)]) -> usize {
        sent.iter().filter(|(_, h)| matches!(h.load, Load::Video { .. })).count()
    }

    #[test]
    fn a_still_screen_becomes_exact_and_typing_is_exact_at_once() {
        for codec in [Codec::H264, Codec::Hevc] {
            // The odd size checks the last row and column, which video leaves out.
            let mut screen = Picture::desktop(1367, 769);
            let Some(mut pair) = Pair::new(codec, true, &screen) else { return };
            pair.settle();
            assert!(pair.seen() == screen, "{codec:?}: not exact");
            let mut rng = StdRng::seed_from_u64(3);
            for letter in 0..5 {
                screen.write(&mut rng, 700 + letter * 12, 300, 10);
                pair.show(&screen);
                let (lane, message) = pair.line.recv_timeout(100 * MS).expect("the letter was not sent");
                let head = pair.deliver(lane, &message);
                assert!(lane == Lane::Video && matches!(head.load, Load::Tiles(_)), "{:?}", head.load);
                assert!(pair.seen() == screen, "{codec:?}: letter {letter} is not exact");
                std::thread::sleep(100 * MS);
            }
            assert_eq!(pair.settle().len(), 0, "everything was there already");
        }
    }

    #[test]
    fn a_moving_window_goes_as_video_and_ends_up_exact() {
        let desk = Picture::desktop(1366, 768);
        let Some(mut pair) = Pair::new(Codec::Hevc, true, &desk) else { return };
        pair.settle();
        let (mut screens, start) = (vec![], Instant::now());
        for step in 0..60u32 {
            let mut screen = desk.clone();
            let mut rng = StdRng::seed_from_u64(4);
            (0..20).for_each(|line| screen.write(&mut rng, 100 + step * 9, 100 + line * 24, 500));
            pair.show(&screen);
            screens.push(screen);
            while let Ok((lane, message)) = pair.line.recv_timeout((start + (step + 1) * 16 * MS).saturating_duration_since(Instant::now())) {
                pair.deliver(lane, &message);
            }
        }
        // On a busy test machine the last picture or two may still be on their way.
        let seen = pair.seen();
        let errors: Vec<_> = screens.iter().rev().take(4).map(|s| seen.error(s)).collect();
        assert!(errors.iter().any(|e| *e < 600.0), "the window was not followed: {errors:?}");
        let late = pair.settle();
        assert!(videos(&late) <= 4, "still {} videos after the window stopped", videos(&late));
        assert!(pair.seen() == screens[59]);
    }

    #[test]
    fn a_new_resolution_and_a_lost_decoder_end_up_exact_too() {
        let Some(mut pair) = Pair::new(Codec::Hevc, true, &Picture::desktop(1366, 768)) else { return };
        pair.settle();
        for (width, height) in [(1920, 1080), (1280, 720), (1280, 720)] {
            let screen = Picture::desktop(width, height);
            pair.new_screen(&screen);
            pair.settle();
            assert!(pair.seen() == screen, "{width}x{height}");
        }
        let screen = Picture::desktop(1280, 720);
        pair.painter = Painter::new(&pair.gpu).unwrap();
        pair.control.wish.lock().unwrap().as_mut().unwrap().round += 1;
        let deadline = Instant::now() + 2000 * MS;
        while !pair.feed.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline, "the PC does not start over");
        }
        pair.new_screen(&screen);
        pair.settle();
        assert!(pair.seen() == screen);
    }

    #[test]
    fn a_viewer_without_tiles_gets_a_sharp_still_picture_as_video() {
        let screen = Picture::desktop(1366, 768);
        let Some(mut pair) = Pair::new(Codec::H264, false, &screen) else { return };
        let (lane, message) = pair.line.recv_timeout(1000 * MS).unwrap();
        pair.deliver(lane, &message);
        let first = pair.seen().error(&screen);
        let rest = pair.settle();
        assert!(rest.len() == videos(&rest) && rest.len() <= 60, "{} more messages", rest.len());
        // Each one shows the screen as it was a moment ago, however long that has not changed.
        let oldest = rest.iter().map(|(_, head)| head.age).max().unwrap() / 10;
        assert!(oldest < 100, "the viewer would call it {oldest} ms late");
        let last = pair.seen().error(&screen);
        assert!(last < first * 0.9, "it did not get sharper: {first} then {last}");
    }

    #[test]
    fn a_fast_screen_is_shown_at_the_speed_of_the_viewer() {
        let desk = Picture::desktop(1366, 768);
        let Some(mut pair) = Pair::new(Codec::Hevc, true, &desk) else { return };
        pair.settle();
        let (mut rng, start) = (StdRng::seed_from_u64(6), Instant::now());
        let (mut screen, mut sent) = (desk, vec![]);
        for step in 0..200u32 {
            (0..18).for_each(|line| screen.write(&mut rng, 100, 100 + line * 24, 900));
            pair.show(&screen);
            while let Ok((lane, message)) = pair.line.recv_timeout((start + (step + 1) * 6 * MS).saturating_duration_since(Instant::now())) {
                sent.push((lane, pair.deliver(lane, &message)));
            }
        }
        let per_second = videos(&sent) as f64 / start.elapsed().as_secs_f64();
        assert!((40.0..66.0).contains(&per_second), "{per_second} pictures a second");
    }
}
