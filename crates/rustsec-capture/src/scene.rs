//! Decides how each part of the screen travels: what moves goes as video, what stands still goes
//! as exact pixels. Both sides keep the same book, tile by tile.

use std::time::{Duration, Instant};

pub const TILE: u32 = 64;
/// A tile that has not changed for this long is worth sending exactly.
const STILL: Duration = Duration::from_millis(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    pub width: u32,
    pub height: u32,
}

impl Grid {
    pub fn cols(self) -> u32 {
        self.width.div_ceil(TILE)
    }
    pub fn rows(self) -> u32 {
        self.height.div_ceil(TILE)
    }
    pub fn count(self) -> usize {
        (self.cols() * self.rows()) as usize
    }
    /// Left, top, width and height in pixels.
    pub fn rect(self, tile: usize) -> (u32, u32, u32, u32) {
        let (x, y) = (tile as u32 % self.cols() * TILE, tile as u32 / self.cols() * TILE);
        (x, y, TILE.min(self.width - x), TILE.min(self.height - y))
    }
    /// This tile and the ones that touch it.
    fn around(self, tile: usize) -> impl Iterator<Item = usize> {
        let (cols, rows) = (self.cols() as usize, self.rows() as usize);
        let (x, y) = (tile % cols, tile / cols);
        let across = x.saturating_sub(1)..cols.min(x + 2);
        (y.saturating_sub(1)..rows.min(y + 2)).flat_map(move |y| across.clone().map(move |x| y * cols + x))
    }
}

#[derive(Clone, Copy)]
struct Tile {
    changed_at: Instant,
    /// Rises with every change and cools down in a tenth of a second or so.
    heat: f32,
    /// The viewer has not been sent what it looks like now.
    pending: bool,
    exact: bool,
    heavy: bool,
}

/// The PC's book: what the viewer already has.
pub struct Sender {
    pub scene: u32,
    grid: Grid,
    tiles: Vec<Tile>,
}

impl Sender {
    /// `scene` is where counting goes on, so a new screen size never looks older than the last.
    pub fn new(grid: Grid, scene: u32, now: Instant) -> Self {
        let unseen = Tile { changed_at: now, heat: 0.0, pending: true, exact: false, heavy: false };
        Self { scene, grid, tiles: vec![unseen; grid.count()] }
    }

    /// A new picture of the screen, with the tiles that differ from the one before.
    pub fn saw(&mut self, changed: impl IntoIterator<Item = usize>, now: Instant) {
        self.scene += 1;
        for i in changed {
            let t = &mut self.tiles[i];
            let cooled = (-(now - t.changed_at).as_secs_f32() / 0.1).exp();
            *t = Tile { changed_at: now, heat: t.heat * cooled + 1.0, pending: true, exact: false, heavy: false };
        }
    }

    fn which(&self, pick: impl Fn(&Tile) -> bool) -> Vec<usize> {
        (0..self.tiles.len()).filter(|i| pick(&self.tiles[*i])).collect()
    }

    /// Changes on parts of the screen that do not keep moving: typing, a menu, a tooltip.
    /// What touches a moving part belongs to it, or the edge of a window would arrive before the rest.
    pub fn fresh(&self) -> Vec<usize> {
        // Ten changes a second (a fast typist) reach 1.6, a film at 24 pictures a second 2.9.
        let mut moving = self.which(|t| t.pending && t.heat >= 2.5);
        let mut fresh: Vec<bool> = self.tiles.iter().map(|t| t.pending && t.heat < 2.5).collect();
        while let Some(tile) = moving.pop() {
            moving.extend(self.grid.around(tile).filter(|near| std::mem::take(&mut fresh[*near])));
        }
        (0..fresh.len()).filter(|i| fresh[*i]).collect()
    }

    /// Tiles that came to rest and that the viewer only has as video, cheapest first.
    pub fn resting(&self, now: Instant) -> Vec<usize> {
        let mut found = self.which(|t| !t.exact && now.saturating_duration_since(t.changed_at) >= STILL);
        found.sort_by_key(|i| self.tiles[*i].heavy);
        found
    }

    pub fn sent_exact(&mut self, tiles: &[usize]) {
        for i in tiles {
            self.tiles[*i].exact = true;
            self.tiles[*i].pending = false;
        }
    }

    /// Remember that a tile is expensive (a photo), so the text around it goes first.
    /// Returns whether that is news.
    pub fn heavy(&mut self, tile: usize) -> bool {
        !std::mem::replace(&mut self.tiles[tile].heavy, true)
    }

    pub fn needs_video(&self) -> bool {
        self.tiles.iter().any(|t| t.pending)
    }

    /// The whole picture goes out as video now; returns one bit per tile that is new in it.
    pub fn sent_video(&mut self) -> Vec<u8> {
        let mut changed = vec![0; self.tiles.len().div_ceil(8)];
        for (i, t) in self.tiles.iter_mut().enumerate() {
            changed[i / 8] |= u8::from(std::mem::take(&mut t.pending)) << (i % 8);
        }
        changed
    }
}

/// The viewer's book: which tiles it shows as exact pixels instead of video.
pub struct Shown {
    pub grid: Grid,
    /// The scene each tile is from. The lanes overtake each other, so older news is dropped.
    scenes: Vec<u32>,
    mask: Vec<u8>,
}

impl Shown {
    pub fn new(grid: Grid, scene: u32) -> Self {
        Self { grid, scenes: vec![scene; grid.count()], mask: vec![0; grid.count()] }
    }

    /// A video picture is on screen now.
    pub fn video(&mut self, scene: u32, changed: &[u8]) {
        for i in 0..self.mask.len() {
            let new = changed.get(i / 8).is_some_and(|b| b >> (i % 8) & 1 == 1);
            if new && self.scenes[i] < scene {
                self.scenes[i] = scene;
                self.mask[i] = 0;
            }
        }
    }

    /// Whether this exact tile is still news; if so it counts as shown.
    pub fn exact(&mut self, scene: u32, tile: usize) -> bool {
        let news = self.scenes.get(tile).is_some_and(|s| *s <= scene);
        if news {
            self.scenes[tile] = scene;
            self.mask[tile] = 1;
        }
        news
    }

    /// One byte per tile, 1 where the exact pixels are shown.
    pub fn mask(&self) -> &[u8] {
        &self.mask
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng};
    use std::collections::VecDeque;

    const MS: Duration = Duration::from_millis(1);
    const GRID: Grid = Grid { width: 640, height: 250 };

    #[test]
    fn the_grid_covers_every_pixel_once() {
        let grid = Grid { width: 1366, height: 768 };
        let area: u32 = (0..grid.count()).map(|t| grid.rect(t)).map(|(_, _, w, h)| w * h).sum();
        assert_eq!((area, grid.rect(0), grid.rect(grid.count() - 1)), (1366 * 768, (0, 0, 64, 64), (1344, 704, 22, 64)));
    }

    #[test]
    fn typing_goes_out_exactly_at_once_and_needs_no_video() {
        let mut now = Instant::now();
        let mut pc = Sender::new(GRID, 0, now);
        pc.sent_video();
        for _ in 0..30 {
            now += 100 * MS; // a fast typist
            pc.saw([7, 8], now);
            assert_eq!(pc.fresh(), vec![7, 8]);
            pc.sent_exact(&[7, 8]);
            assert!(!pc.needs_video());
        }
    }

    #[test]
    fn a_film_goes_as_video_and_becomes_exact_when_it_stops() {
        let mut now = Instant::now();
        let mut pc = Sender::new(GRID, 0, now);
        pc.sent_video();
        pc.sent_exact(&(0..GRID.count()).collect::<Vec<_>>());
        for i in 0..60 {
            now += Duration::from_micros(16_667);
            pc.saw([3, 4], now);
            assert!(i < 5 || pc.fresh().is_empty(), "still called typing after {i} pictures");
            assert!(pc.needs_video());
            assert_eq!(pc.sent_video(), vec![0b0001_1000, 0, 0, 0, 0]);
            assert!(!pc.needs_video());
        }
        assert_eq!(pc.resting(now + 50 * MS), vec![]);
        assert_eq!(pc.resting(now + 130 * MS), vec![3, 4]);
        assert!(pc.heavy(3) && !pc.heavy(3));
        assert_eq!(pc.resting(now + 130 * MS), vec![4, 3], "text before photos");
        pc.sent_exact(&[4]);
        assert_eq!(pc.resting(now + 130 * MS), vec![3]);
    }

    /// Otherwise the edge of a window would arrive before the rest of it.
    #[test]
    fn what_moves_together_travels_together() {
        let mut now = Instant::now();
        let mut pc = Sender::new(GRID, 0, now);
        pc.sent_video();
        for _ in 0..10 {
            now += 16 * MS;
            pc.saw([12, 19], now);
            pc.sent_video();
        }
        now += 16 * MS;
        // Tile 12 pushes into 13, and that one into 24 below. The others stand alone: 20 is in the
        // row below 19, but at the other end.
        pc.saw([12, 13, 19, 20, 24, 37], now);
        assert_eq!(pc.fresh(), vec![20, 37]);
    }

    /// Random changes, refusals and delays on both lanes. The numbers stand for pixels.
    #[test]
    fn the_viewer_never_goes_back_in_time_and_ends_up_exact() {
        enum Sent {
            Video(u32, Vec<u8>, Vec<u32>),
            Tiles(u32, Vec<(usize, u32)>),
        }
        for seed in 0..300 {
            let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
            let (mut now, count) = (Instant::now(), GRID.count());
            let mut screen = vec![1u32; count];
            let mut pc = Sender::new(GRID, 0, now);
            let (mut fast, mut slow) = (VecDeque::new(), VecDeque::new());
            let mut shown = Shown::new(GRID, 0);
            let (mut film, mut exact, mut last) = (vec![0u32; count], vec![0u32; count], vec![0u32; count]);
            for step in 0..600 {
                now += Duration::from_millis(rng.gen_range(1..30));
                if step < 400 && rng.gen_bool(0.6) {
                    let changed: Vec<usize> = (0..count).filter(|t| rng.gen_bool(if t % 7 == 0 { 0.8 } else { 0.03 })).collect();
                    changed.iter().for_each(|t| screen[*t] += 1);
                    pc.saw(changed, now);
                }
                let pixels = |tiles: &[usize]| tiles.iter().map(|t| (*t, screen[*t])).collect::<Vec<_>>();
                if rng.gen_bool(0.7) {
                    let fresh = pc.fresh();
                    if !fresh.is_empty() && fresh.len() < 6 {
                        fast.push_back(Sent::Tiles(pc.scene, pixels(&fresh)));
                        pc.sent_exact(&fresh);
                    }
                    if pc.needs_video() {
                        let changed = pc.sent_video();
                        fast.push_back(Sent::Video(pc.scene, changed, screen.clone()));
                    }
                }
                let resting: Vec<usize> = pc.resting(now).into_iter().take(rng.gen_range(0..4)).collect();
                if !resting.is_empty() {
                    slow.push_back(Sent::Tiles(pc.scene, pixels(&resting)));
                    pc.sent_exact(&resting);
                }
                for lane in [&mut fast, &mut slow] {
                    for _ in 0..rng.gen_range(0..3) {
                        match lane.pop_front() {
                            Some(Sent::Video(scene, changed, picture)) => {
                                film = picture;
                                shown.video(scene, &changed);
                            }
                            Some(Sent::Tiles(scene, tiles)) => {
                                for (t, pixel) in tiles {
                                    if shown.exact(scene, t) {
                                        exact[t] = pixel;
                                    }
                                }
                            }
                            None => {}
                        }
                    }
                }
                for t in 0..count {
                    let see = if shown.mask()[t] == 1 { exact[t] } else { film[t] };
                    assert!(see >= last[t], "seed {seed} step {step}: tile {t} went back from {} to {see}", last[t]);
                    last[t] = see;
                }
            }
            assert_eq!(last, screen, "seed {seed}");
            assert!(shown.mask().iter().all(|m| *m == 1), "seed {seed}: not all exact");
        }
    }
}
