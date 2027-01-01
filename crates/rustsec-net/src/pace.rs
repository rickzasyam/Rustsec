//! Keeps the line between the PCs just full enough: as much picture as fits, without a queue
//! building up in a router somewhere, because a queue is delay.

use rustsec_protocol::wire::Got;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cargo {
    Video,
    Tiles,
}

struct Sent {
    cargo: Cargo,
    id: u32,
    bytes: usize,
    at: Instant,
}

/// Pictures kept coming late: they wait in a queue of ours, or the way itself has become longer.
/// Nothing leaves until such a queue would be empty, and the next picture shows which it was.
struct Doubt {
    until: Instant,
    late: f64,
    /// What arrived meanwhile. With a queue the line is never empty, so that is all it can carry.
    speed: f64,
}

/// Learns from the client's receipts. All speeds are bytes per second, all times seconds.
pub struct Pace {
    max: f64,
    target: f64,
    /// Speed at which the line last proved too slow; growth is careful around it.
    ceiling: f64,
    /// Bytes we may send right now without exceeding `target`.
    credit: f64,
    counted: Instant,
    way: VecDeque<Sent>,
    /// Round trips of the last ten seconds; the shortest one is the line without any queue.
    trips: VecDeque<(Instant, f64)>,
    /// How much later than that the newest pictures were.
    /// The last one says whether the line was clearly faster than the target speed.
    extra: VecDeque<(Instant, f64, bool)>,
    /// What arrived in the last half second, and before that the newest one that is older.
    landed: VecDeque<(Instant, usize)>,
    doubt: Option<Doubt>,
    /// How often the line was full, and how often only the way became longer. For the log.
    pub doubts: (u32, u32),
    next_change: Instant,
    /// When a picture last had to wait for the line.
    refused: Option<Instant>,
    /// Whether a picture has arrived yet: the first one shows how fast the line is.
    tried: bool,
    /// The newest receipt.
    pub got: Got,
}

impl Pace {
    /// `trip` is the round trip measured while nothing else was on the line.
    pub fn new(max_kbps: u32, trip: Duration, now: Instant) -> Self {
        let max = max_kbps as f64 * 125.0;
        Self {
            max,
            target: max,
            ceiling: f64::MAX,
            credit: 0.0,
            counted: now,
            way: VecDeque::new(),
            trips: VecDeque::from([(now, trip.as_secs_f64())]),
            extra: VecDeque::new(),
            landed: VecDeque::new(),
            doubt: None,
            doubts: (0, 0),
            next_change: now,
            refused: None,
            tried: false,
            got: Got::default(),
        }
    }

    pub fn set_max_kbps(&mut self, max_kbps: u32) {
        let max = max_kbps as f64 * 125.0;
        if max != self.max {
            // Not limited so far: go straight to the new wish. Otherwise climb there.
            self.target = if self.target >= self.max { max } else { self.target.min(max) };
            self.max = max;
        }
    }

    fn base(&self) -> f64 {
        self.trips.iter().map(|t| t.1).fold(f64::MAX, f64::min)
    }

    fn count_credit(&mut self, now: Instant) {
        let earned = self.target * now.saturating_duration_since(self.counted).as_secs_f64();
        self.credit = (self.credit + earned).clamp(self.target * -0.25, self.target * 0.02);
        self.counted = now;
    }

    pub fn sent(&mut self, cargo: Cargo, id: u32, bytes: usize, now: Instant) {
        self.credit -= bytes as f64;
        self.way.push_back(Sent { cargo, id, bytes, at: now });
    }

    /// `way` is the shortest round trip of a single packet since the last call, if there was one.
    pub fn arrived(&mut self, got: Got, way: Option<Duration>, now: Instant) {
        self.got = got;
        let (mut newest, mut bytes) = (None, 0);
        self.way.retain(|s| {
            let here = s.id <= if s.cargo == Cargo::Video { got.video } else { got.tiles };
            if here {
                bytes += s.bytes;
                // Tiles wait behind pictures on purpose, so their trip says less about the line.
                if s.cargo == Cargo::Video || newest.is_none() {
                    newest = Some((s.at, s.bytes));
                }
            }
            !here
        });
        let Some((left, size)) = newest else { return };
        let trip = now.saturating_duration_since(left).as_secs_f64();
        if !self.tried {
            self.tried = true;
            let took = trip - self.base();
            if took > 0.05 {
                self.target = self.target.min(size as f64 / took);
            }
        }
        let way = way.map_or(trip, |w| trip.min(w.as_secs_f64()));
        self.trips.push_back((now, way));
        while self.trips.front().is_some_and(|t| now - t.0 > Duration::from_secs(10)) {
            self.trips.pop_front();
        }
        self.landed.push_back((now, bytes));
        while self.landed.len() > 2 && now - self.landed[1].0 > Duration::from_millis(500) {
            self.landed.pop_front();
        }
        // A big picture needs its own time on the line; that is not a queue.
        let own = size as f64 / self.target;
        let late = trip - self.base() - own;
        self.extra.push_back((now, late, late < own * -0.4));
        if self.way.is_empty() {
            // No need to wait any longer.
            self.doubt.iter_mut().for_each(|d| d.until = d.until.min(now));
        }
        if let Some(doubt) = self.doubt.take_if(|d| left >= d.until) {
            if late < doubt.late / 2.0 {
                self.doubts.0 += 1;
                self.ceiling = doubt.speed;
                self.target = self.target.min((doubt.speed * 0.85).max(self.target * 0.5)).max(self.max.min(60_000.0));
                self.credit = self.credit.min(0.0);
            } else {
                self.doubts.1 += 1;
                self.trips = VecDeque::from([(now, way)]);
            }
            self.extra.clear();
            self.next_change = now + Duration::from_secs_f64(0.2 + self.base());
        } else if self.doubt.is_none() && now >= self.next_change {
            self.adjust(now);
        }
    }

    fn adjust(&mut self, now: Instant) {
        // A lost packet makes pictures late for one round trip. Only a full line keeps them late.
        let long = Duration::from_secs_f64(self.base() + 0.15);
        while self.extra.len() > 4 && now - self.extra[1].0 >= long {
            self.extra.pop_front();
        }
        let late = self.extra.len() >= 4 && now - self.extra[0].0 >= long && self.extra.iter().all(|e| e.1 > 0.015);
        let landed: usize = self.landed.iter().skip(1).map(|l| l.1).sum();
        let speed = landed as f64 / (now - self.landed[0].0).as_secs_f64().max(0.1);
        // A quiet screen says nothing about what the line can carry.
        let refused = self.refused.is_some_and(|r| now - r < Duration::from_millis(500));
        if !refused && speed < self.target * 0.5 {
            return;
        }
        if late {
            let late = self.extra[self.extra.len() - 1].1;
            // On an empty line this much would be on its way anyway; the rest is waiting.
            let way: usize = self.way.iter().map(|s| s.bytes).sum();
            let queue = (way as f64 / speed - self.base()).max(0.0);
            self.doubt = Some(Doubt { until: now + Duration::from_secs_f64(queue), late, speed });
        } else {
            // Carefully where the line was full the last time, unless the pictures show that it has recovered.
            let near = self.target > self.ceiling * 0.8 && self.target < self.ceiling * 1.2;
            let quick = self.extra.iter().filter(|e| e.2).count() * 2 > self.extra.len();
            self.target = (self.target * if near && !quick { 1.005 } else { 1.05 }).min(self.max);
            self.next_change = now + Duration::from_millis(200);
        }
    }

    fn overdue(&self, now: Instant) -> bool {
        let Some(oldest) = self.way.iter().find(|s| s.cargo == Cargo::Video) else { return false };
        let age = now.saturating_duration_since(oldest.at).as_secs_f64();
        !self.tried || age > self.base() * 1.25 + oldest.bytes as f64 / self.target + 0.035
    }

    fn clearing(&self, now: Instant) -> bool {
        self.doubt.as_ref().is_some_and(|d| now < d.until)
    }

    /// False while the line is still busy: skip this picture, the next one will be fresher.
    pub fn picture_fits(&mut self, now: Instant) -> bool {
        self.count_credit(now);
        // Pictures that still wait for the viewer's decoder.
        if self.got.video.saturating_sub(self.got.shown) > 2 || self.clearing(now) {
            return false;
        }
        let fits = !self.overdue(now) && (!self.limited() || self.credit >= 0.0);
        if !fits {
            self.refused = Some(now);
        }
        fits
    }

    /// Bytes of exact tiles that may go out now without holding up the pictures.
    pub fn tile_room(&mut self, now: Instant) -> usize {
        self.count_credit(now);
        if self.overdue(now) || !self.tried || self.clearing(now) {
            return 0;
        }
        let waiting: usize = self.way.iter().filter(|s| s.cargo == Cargo::Tiles).map(|s| s.bytes).sum();
        let room = self.target * (self.base() + 0.05) - waiting as f64;
        self.credit.min(room).max(0.0) as usize
    }

    pub fn limited(&self) -> bool {
        self.target < self.max
    }

    /// What the line carries, as far as we know.
    pub fn target_kbps(&self) -> u32 {
        (self.target / 125.0).round() as u32
    }

    /// `least` is enough for good pictures at the full rate. A line with less than that gets fewer
    /// pictures, down to half of them, instead of bad ones.
    pub fn encoder_kbps(&self, least: u32) -> u32 {
        let good = (least as f64 * 125.0).min(self.target * 2.0).min(self.max);
        (self.target.max(good) / 125.0).round() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use rand::{rngs::StdRng, Rng, SeedableRng};

    const MS: Duration = Duration::from_millis(1);
    const ALWAYS_SHARP: u32 = u32::MAX;
    const ALWAYS_SMOOTH: u32 = 0;

    /// A line with a speed, a way, and an endless queue.
    struct Sim {
        now: Instant,
        free_at: Instant,
        kbps: f64,
        late_every: u32,
        /// How long a packet travels, each way.
        way: Duration,
        /// Up to this much longer, now and then: Wi-Fi.
        shaky: Duration,
        dice: StdRng,
        /// When it is there and the PC knows, what it is, and the round trip of its first packet.
        on_the_way: VecDeque<(Instant, Cargo, u32, Duration)>,
        have: (u32, u32),
        next: (u32, u32),
        delays: Vec<f64>,
        sizes: Vec<usize>,
        /// When the last picture came, and how often nothing new came for one and a half pictures.
        last: Instant,
        gaps: u32,
        /// Parts of the picture budget that the pictures really need, in turn.
        need: Vec<f64>,
    }

    impl Sim {
        fn new(kbps: f64) -> Self {
            let now = Instant::now();
            Sim { now, free_at: now, kbps, late_every: 0, way: 15 * MS, shaky: Duration::ZERO, dice: StdRng::seed_from_u64(5), on_the_way: VecDeque::new(), have: (0, 0), next: (0, 0), delays: vec![], sizes: vec![], last: now, gaps: 0, need: vec![1.0] }
        }

        fn send(&mut self, pace: &mut Pace, cargo: Cargo, bytes: usize) {
            let id = if cargo == Cargo::Video { &mut self.next.0 } else { &mut self.next.1 };
            *id += 1;
            pace.sent(cargo, *id, bytes, self.now);
            let needs = |bytes: usize| Duration::from_secs_f64(bytes as f64 * 8.0 / self.kbps / 1000.0);
            let begun = self.free_at.max(self.now);
            self.free_at = begun + needs(bytes);
            let lost = self.late_every > 0 && *id % self.late_every == 0;
            let shaky = self.shaky.mul_f64(self.dice.gen());
            let first = begun + needs(bytes.min(1200)) + 2 * self.way + shaky - self.now;
            let at = self.free_at + self.way + shaky + if lost { 40 * MS } else { Duration::ZERO };
            if cargo == Cargo::Video {
                self.delays.push((at - self.now).as_secs_f64() * 1000.0);
                self.sizes.push(bytes);
            }
            // One lane is in order: a late picture holds up the ones behind it.
            let at = self.on_the_way.iter().filter(|w| w.1 == cargo).map(|w| w.0).fold(at + self.way, Instant::max);
            self.on_the_way.push_back((at, cargo, *id, first));
            if cargo == Cargo::Video {
                self.gaps += u32::from(at - self.last > 25 * MS);
                self.last = at;
            }
        }

        fn run(&mut self, pace: &mut Pace, seconds: u32, least: u32, tiles: bool) {
            self.delays.clear();
            self.sizes.clear();
            self.gaps = 0;
            for _ in 0..seconds * 60 {
                let mut new = true;
                for _ in 0..8 {
                    self.now += Duration::from_nanos(2_083_333);
                    let now = self.now;
                    self.on_the_way.make_contiguous().sort_by_key(|w| w.0);
                    while let Some((at, cargo, id, first)) = self.on_the_way.pop_front_if(|w| w.0 <= now) {
                        *if cargo == Cargo::Video { &mut self.have.0 } else { &mut self.have.1 } = id;
                        pace.arrived(Got { video: self.have.0, tiles: self.have.1, shown: self.have.0 }, Some(first), at);
                    }
                    if new && pace.picture_fits(now) {
                        let need = self.need[self.sizes.len() % self.need.len()];
                        let bytes = pace.encoder_kbps(least) as f64 * 125.0 / 60.0 * need;
                        self.send(pace, Cargo::Video, bytes as usize);
                        new = false;
                    }
                    let room = pace.tile_room(now).min(100_000);
                    if tiles && room > 4000 {
                        self.send(pace, Cargo::Tiles, room);
                    }
                }
            }
        }

        fn p95(&self) -> f64 {
            let mut d = self.delays.clone();
            d.sort_by(f64::total_cmp);
            d[d.len() * 95 / 100]
        }

        fn kbps_used(&self, seconds: u32) -> f64 {
            self.sizes.iter().sum::<usize>() as f64 * 8.0 / 1000.0 / seconds as f64
        }
    }

    #[test]
    fn a_good_line_gets_every_picture_at_full_quality() {
        let mut sim = Sim::new(30_000.0);
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.run(&mut pace, 5, ALWAYS_SHARP, false);
        assert_eq!((sim.sizes.len(), pace.encoder_kbps(ALWAYS_SHARP)), (299, 10_000)); // one to try the line
    }

    #[test]
    fn a_way_that_gets_longer_is_not_mistaken_for_a_full_line() {
        let mut sim = Sim::new(60_000.0);
        sim.way = 6 * MS;
        let mut pace = Pace::new(30_000, 12 * MS, sim.now);
        sim.run(&mut pace, 3, ALWAYS_SHARP, false);
        for way in [16, 25, 9] {
            sim.way = way * MS;
            sim.run(&mut pace, 5, ALWAYS_SHARP, false);
            assert!(sim.sizes.len() >= 290, "only {} pictures in 5 seconds with {way} ms each way", sim.sizes.len());
            assert_eq!(pace.encoder_kbps(ALWAYS_SHARP), 30_000, "{way} ms each way");
        }
        assert_eq!(pace.doubts.0, 0, "the log would blame the line");
        assert!(pace.doubts.1 > 0);
    }

    #[test]
    fn shaky_wifi_is_not_mistaken_for_a_full_line() {
        for shaky in [20, 40] {
            let mut sim = Sim::new(60_000.0);
            sim.shaky = shaky * MS;
            let mut pace = Pace::new(30_000, 30 * MS, sim.now);
            sim.run(&mut pace, 20, ALWAYS_SHARP, false);
            assert!(sim.sizes.len() >= 1160, "only {} pictures in 20 seconds, up to {shaky} ms late", sim.sizes.len());
        }
    }

    #[test]
    fn a_slow_line_drops_pictures_not_quality_and_stays_quick() {
        let mut sim = Sim::new(6_000.0);
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.run(&mut pace, 3, ALWAYS_SHARP, false);
        sim.run(&mut pace, 10, ALWAYS_SHARP, false);
        assert_eq!(pace.encoder_kbps(ALWAYS_SHARP), 10_000, "detail per picture stays");
        assert!(sim.sizes.len() < 420, "{} pictures", sim.sizes.len());
        assert!(sim.kbps_used(10) > 4_200.0, "wasted the line: {}", sim.kbps_used(10));
        assert!(sim.p95() < 110.0, "a queue built up: {} ms", sim.p95()); // 15 ms + 28 ms for the picture itself
    }

    #[test]
    fn a_line_that_is_fast_enough_for_good_pictures_gets_all_of_them() {
        let mut sim = Sim::new(15_000.0);
        let mut pace = Pace::new(30_000, 30 * MS, sim.now);
        sim.run(&mut pace, 3, 10_000, false);
        sim.run(&mut pace, 10, 10_000, false);
        assert!(sim.sizes.len() > 560, "only {} pictures", sim.sizes.len());
        assert!(sim.kbps_used(10) > 11_000.0, "wasted the line: {}", sim.kbps_used(10));
        assert!(sim.p95() < 80.0, "a queue built up: {} ms", sim.p95());
        sim.kbps = 7_000.0;
        sim.run(&mut pace, 3, 10_000, false);
        sim.run(&mut pace, 10, 10_000, false);
        assert_eq!(pace.encoder_kbps(10_000), 10_000, "not even good any more");
        assert!(sim.sizes.len() > 350, "only {} pictures", sim.sizes.len());
    }

    #[test]
    fn a_line_that_goes_silent_is_used_again() {
        let mut sim = Sim::new(60_000.0);
        let mut pace = Pace::new(30_000, 30 * MS, sim.now);
        sim.run(&mut pace, 3, ALWAYS_SHARP, false);
        sim.kbps = 350.0; // over a relay for a second
        sim.run(&mut pace, 1, ALWAYS_SHARP, false);
        sim.kbps = 60_000.0;
        (0..12).for_each(|_| sim.run(&mut pace, 1, ALWAYS_SHARP, false));
        assert!(sim.sizes.len() >= 58, "only {} pictures in the last second", sim.sizes.len());
    }

    #[test]
    fn a_huge_first_picture_shows_the_speed_instead_of_clogging_the_line() {
        let mut sim = Sim::new(6_000.0);
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.send(&mut pace, Cargo::Video, 208_000);
        sim.run(&mut pace, 1, ALWAYS_SHARP, true);
        sim.run(&mut pace, 2, ALWAYS_SHARP, true);
        assert!((4_500..7_500).contains(&pace.target_kbps()), "{}", pace.target_kbps());
        assert!(sim.p95() < 110.0, "still clogged: {} ms", sim.p95());
    }

    #[test]
    fn smooth_first_keeps_the_picture_rate_instead() {
        let mut sim = Sim::new(6_000.0);
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.run(&mut pace, 3, ALWAYS_SMOOTH, false);
        sim.run(&mut pace, 10, ALWAYS_SMOOTH, false);
        assert!(sim.sizes.len() > 540, "only {} pictures", sim.sizes.len());
        assert!(pace.encoder_kbps(ALWAYS_SMOOTH) < 6_500);
        assert!(sim.kbps_used(10) > 4_200.0, "wasted the line: {}", sim.kbps_used(10));
        assert!(sim.p95() < 90.0, "a queue built up: {} ms", sim.p95());
    }

    #[test]
    fn the_time_for_the_pictures_themselves_is_not_part_of_the_way() {
        let mut sim = Sim::new(6_000.0);
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.run(&mut pace, 25, ALWAYS_SMOOTH, false);
        assert!(pace.base() < 0.034, "{} s", pace.base());
        assert!(sim.p95() < 65.0, "a queue was noticed late: {} ms", sim.p95());
        assert!(sim.kbps_used(25) > 4_800.0, "wasted the line: {}", sim.kbps_used(25));
    }

    #[test]
    fn a_line_that_recovers_is_used_again() {
        let mut sim = Sim::new(3_000.0);
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.run(&mut pace, 5, ALWAYS_SMOOTH, false);
        assert!(pace.target_kbps() < 3_500, "{}", pace.target_kbps());
        sim.kbps = 30_000.0;
        sim.run(&mut pace, 7, ALWAYS_SMOOTH, false);
        assert_eq!(pace.target_kbps(), 10_000);
    }

    #[test]
    fn packets_lost_on_wifi_are_not_mistaken_for_a_full_line() {
        let mut sim = Sim::new(30_000.0);
        sim.late_every = 8;
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.run(&mut pace, 10, ALWAYS_SHARP, false);
        assert_eq!(pace.target_kbps(), 10_000);
        assert!(sim.sizes.len() > 570, "only {} pictures", sim.sizes.len());
    }

    #[test]
    fn exact_tiles_fill_the_gaps_without_delaying_pictures() {
        let mut sim = Sim::new(12_000.0);
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.need = vec![0.3]; // a quiet desktop with a mountain of tiles waiting
        sim.run(&mut pace, 8, ALWAYS_SHARP, true);
        assert!(sim.next.1 > 200, "tiles hardly went out: {}", sim.next.1);
        assert!(sim.p95() < 80.0, "tiles held up the pictures: {} ms", sim.p95());
    }

    #[test]
    fn a_slow_decoder_gets_fewer_pictures_instead_of_a_backlog() {
        let now = Instant::now();
        let mut pace = Pace::new(10_000, 30 * MS, now);
        for id in 1..=6 {
            pace.sent(Cargo::Video, id, 20_000, now);
        }
        pace.arrived(Got { video: 6, tiles: 0, shown: 2 }, None, now + 30 * MS);
        assert!(!pace.picture_fits(now + 31 * MS));
        pace.arrived(Got { video: 6, tiles: 0, shown: 4 }, None, now + 40 * MS);
        assert!(pace.picture_fits(now + 41 * MS));
    }

    #[test]
    fn a_quiet_screen_on_shaky_wifi_does_not_cost_quality() {
        let mut sim = Sim::new(30_000.0);
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.need = vec![0.05];
        sim.run(&mut pace, 2, ALWAYS_SHARP, false);
        sim.free_at = sim.now + 60 * MS; // the radio is away for a moment, again and again
        for _ in 0..20 {
            sim.run(&mut pace, 1, ALWAYS_SHARP, false);
            sim.free_at = sim.now + 60 * MS;
        }
        assert_eq!(pace.target_kbps(), 10_000);
    }

    #[test]
    fn a_line_that_collapses_is_noticed_soon() {
        let mut sim = Sim::new(30_000.0);
        let mut pace = Pace::new(10_000, 30 * MS, sim.now);
        sim.run(&mut pace, 3, ALWAYS_SHARP, false);
        sim.kbps = 2_000.0;
        sim.run(&mut pace, 3, ALWAYS_SHARP, false);
        assert!(pace.target_kbps() < 2_500, "{}", pace.target_kbps());
        sim.run(&mut pace, 4, ALWAYS_SHARP, false);
        assert!(sim.p95() < 150.0, "a queue built up: {} ms", sim.p95());
    }

    #[test]
    fn a_lost_receipt_does_not_stop_the_picture() {
        let now = Instant::now();
        let mut pace = Pace::new(10_000, 30 * MS, now);
        pace.sent(Cargo::Video, 1, 20_000, now);
        pace.arrived(Got { video: 1, tiles: 0, shown: 1 }, None, now + 30 * MS);
        pace.sent(Cargo::Video, 2, 20_000, now + 30 * MS);
        assert!(!pace.picture_fits(now + 300 * MS), "the line is stuck");
        pace.arrived(Got { video: 2, tiles: 0, shown: 2 }, None, now + 310 * MS);
        assert!(pace.picture_fits(now + 311 * MS));
    }
}
