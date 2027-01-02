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
    /// Answered packets that left since the oldest on the way did: when, and their round trips.
    packets: Vec<(Instant, Duration)>,
    /// How much later than that the newest pictures were, how long each should have needed, and how
    /// long it took from its first packet to its last.
    extra: VecDeque<(Instant, f64, f64, f64)>,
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
    /// The newest receipt, and when it last said something new.
    pub got: Got,
    stirred: Instant,
    /// So many pictures the viewer's decoder keeps to itself until more come. For the log too.
    pub keeps: u32,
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
            packets: Vec::new(),
            extra: VecDeque::new(),
            landed: VecDeque::new(),
            doubt: None,
            doubts: (0, 0),
            next_change: now,
            refused: None,
            tried: false,
            got: Got::default(),
            stirred: now,
            keeps: 0,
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

    /// `packets`: when each one left that was answered since the last call, and its round trip.
    pub fn arrived(&mut self, got: Got, packets: impl IntoIterator<Item = (Instant, Duration)>, now: Instant) {
        if got != self.got {
            self.stirred = now;
        }
        if got.shown > 0 && self.got.shown == 0 {
            // It may only have been slow to start.
            self.keeps = 0;
        }
        // What has come out was not kept.
        self.keeps = self.keeps.min(got.video.saturating_sub(got.shown));
        self.got = got;
        self.packets.extend(packets);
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
        let first = newest.and_then(|(left, _)| self.packets.iter().filter(|p| p.0 >= left).min()).map(|p| p.1);
        let oldest = self.way.front().map_or(now, |s| s.at);
        self.packets.retain(|p| p.0 >= oldest);
        let Some((left, size)) = newest else { return };
        let trip = now.saturating_duration_since(left).as_secs_f64();
        let way = first.map_or(trip, |w| trip.min(w.as_secs_f64()));
        self.trips.push_back((now, way));
        while self.trips.front().is_some_and(|t| now - t.0 > Duration::from_secs(10)) {
            self.trips.pop_front();
        }
        // A radio that slept holds up the first packet. The ones behind it show how wide the line is.
        let took = trip - if first.is_some() { way } else { self.base() };
        if !self.tried {
            self.tried = true;
            if took > 0.01 {
                self.ceiling = size as f64 / took;
                self.target = self.target.min(self.ceiling * 0.85);
            }
        }
        self.landed.push_back((now, bytes));
        while self.landed.len() > 2 && now - self.landed[1].0 > Duration::from_millis(500) {
            self.landed.pop_front();
        }
        // A big picture needs its own time on the line; that is not a queue.
        let own = size as f64 / self.target;
        let late = trip - self.base() - own;
        self.extra.push_back((now, late, own, took));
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
        } else if self.doubt.is_none() {
            self.adjust(now);
        }
    }

    fn adjust(&mut self, now: Instant) {
        // A lost packet makes pictures late for one round trip. Only a full line keeps them late.
        let long = Duration::from_secs_f64(self.base() + 0.15);
        while self.extra.len() > 4 && now - self.extra[1].0 >= long {
            self.extra.pop_front();
        }
        let landed: usize = self.landed.iter().skip(1).map(|l| l.1).sum();
        let speed = landed as f64 / (now - self.landed[0].0).as_secs_f64().max(0.1);
        // Small pictures say nothing about the line: it was not their size that made them late.
        let pictures = self.extra.len() as f64;
        let (waited, needed, took) = self.extra.iter().fold((0.0, 0.0, 0.0), |sum, e| (sum.0 + e.1, sum.1 + e.2, sum.2 + e.3));
        let big = needed > pictures * 0.005;
        // Once their first packet was there, the rest came much faster than the line should allow. So
        // it is wide, and what makes them late is a radio that sleeps, unless they are very late.
        // One packet less, though it is the second one that is answered first: two would be exact, but
        // then a speed that was guessed far too low stays low for much longer.
        let rest = needed - pictures * 1200.0 / self.target;
        let wide = big && took < rest * 0.65;
        let most = if wide { 0.05 } else { 0.015 };
        let late = self.extra.len() >= 4 && now - self.extra[0].0 >= long && self.extra.iter().all(|e| e.1 > most);
        // They needed far less time than they should have: the line carries much more. Of smaller
        // ones, the first packet is too large a part to tell. Where the line was full, being wide is
        // not enough: what gathers while a radio sleeps comes out at once.
        let unknown = self.doubts.0 == 0 || self.target < self.ceiling * 0.5;
        let quick = self.extra.len() >= 4 && (needed > pictures * 0.008 && waited < needed * -0.4 || wide && unknown);
        let speed = if late && took > rest {
            // They filled the line, but the half second may have begun when it was idle.
            let since = self.extra[0].0;
            let busy: usize = self.landed.iter().filter(|l| l.0 > since).map(|l| l.1).sum();
            speed.max(busy as f64 / (now - since).as_secs_f64())
        } else {
            speed
        };
        // A quiet screen says nothing either, unless a picture had to wait.
        let refused = self.refused.is_some_and(|r| now - r < Duration::from_millis(500));
        if !quick && !(refused && big) && speed < self.target * 0.5 {
            return;
        }
        if late {
            let late = self.extra[self.extra.len() - 1].1;
            // On an empty line this much would be on its way anyway; the rest is waiting.
            let way: usize = self.way.iter().map(|s| s.bytes).sum();
            let queue = (way as f64 / speed - self.base()).max(0.0);
            self.doubt = Some(Doubt { until: now + Duration::from_secs_f64(queue), late, speed });
        } else if now >= self.next_change {
            // Carefully where the line was full the last time.
            let near = self.target > self.ceiling * 0.8 && self.target < self.ceiling * 1.2;
            self.target = (self.target * if quick { 1.5 } else if near { 1.005 } else { 1.05 }).min(self.max);
            if quick {
                self.extra.clear(); // they say nothing about the new speed
            }
            self.next_change = now + Duration::from_millis(200);
        }
    }

    fn overdue(&self, now: Instant) -> bool {
        let Some(oldest) = self.way.iter().find(|s| s.cargo == Cargo::Video) else { return false };
        let age = now.saturating_duration_since(oldest.at).as_secs_f64();
        // With less than ten milliseconds of the line on the way, it is the receipt that is late.
        let much = self.way.iter().map(|s| s.bytes).sum::<usize>() as f64 > self.target * 0.01;
        !self.tried || (much && age > self.base() * 1.25 + oldest.bytes as f64 / self.target + 0.07)
    }

    fn clearing(&self, now: Instant) -> bool {
        self.doubt.as_ref().is_some_and(|d| now < d.until)
    }

    /// False while the line is still busy: skip this picture, the next one will be fresher.
    pub fn picture_fits(&mut self, now: Instant) -> bool {
        self.count_credit(now);
        let inside = self.got.video.saturating_sub(self.got.shown);
        let on_the_way = self.way.iter().any(|s| s.cargo == Cargo::Video);
        if !on_the_way && now.saturating_duration_since(self.stirred) > Duration::from_millis(200) {
            // All are there and still nothing happens: these only come out when more go in. Without
            // a limit, because a viewer that says it wrong must not wait forever either.
            self.keeps = inside;
        }
        // The others still wait for the viewer's decoder.
        if inside > self.keeps + 2 || self.clearing(now) {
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
        /// Up to this much longer, now and then: Wi-Fi. What comes behind cannot overtake.
        shaky: Duration,
        through: Instant,
        dice: StdRng,
        /// When it is there and the PC knows, what it is, and its first packet.
        on_the_way: VecDeque<(Instant, Cargo, u32, (Instant, Duration))>,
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
            Sim { now, free_at: now, kbps, late_every: 0, way: 15 * MS, shaky: Duration::ZERO, through: now, dice: StdRng::seed_from_u64(5), on_the_way: VecDeque::new(), have: (0, 0), next: (0, 0), delays: vec![], sizes: vec![], last: now, gaps: 0, need: vec![1.0] }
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
            let first = (begun + needs(bytes.min(2400)) + self.way + shaky).max(self.through) + self.way - self.now; // every second packet is answered
            self.through = self.through.max(self.free_at + self.way + shaky);
            let at = self.through + if lost { 40 * MS } else { Duration::ZERO };
            if cargo == Cargo::Video {
                self.delays.push((at - self.now).as_secs_f64() * 1000.0);
                self.sizes.push(bytes);
            }
            // One lane is in order: a late picture holds up the ones behind it.
            let at = self.on_the_way.iter().filter(|w| w.1 == cargo).map(|w| w.0).fold(at + self.way, Instant::max);
            self.on_the_way.push_back((at, cargo, *id, (self.now, first)));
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
        for (way, least) in [(16, 290), (25, 290), (9, 290), (80, 270)] {
            sim.way = way * MS;
            sim.run(&mut pace, 5, ALWAYS_SHARP, false);
            assert!(sim.sizes.len() >= least, "only {} pictures in 5 seconds with {way} ms each way", sim.sizes.len());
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
    fn shaky_wifi_hardly_costs_quality_or_pictures() {
        for shaky in [60, 80] {
            let mut sim = Sim::new(25_000.0);
            sim.way = 5 * MS;
            sim.shaky = shaky * MS;
            let mut pace = Pace::new(30_000, 10 * MS, sim.now);
            sim.run(&mut pace, 20, 6_000, false);
            assert!(sim.sizes.len() >= 1150, "only {} pictures in 20 seconds, up to {shaky} ms late", sim.sizes.len());
            assert!(sim.kbps_used(20) > 12_000.0, "wasted the line: {}, up to {shaky} ms late", sim.kbps_used(20));
        }
    }

    #[test]
    fn a_speed_that_was_guessed_far_too_low_is_made_good_on_shaky_wifi() {
        for shaky in [0, 40, 60] {
            let mut sim = Sim::new(1_900.0);
            sim.way = 5 * MS;
            let mut pace = Pace::new(30_000, 10 * MS, sim.now);
            sim.send(&mut pace, Cargo::Video, 70_000);
            sim.need = vec![0.02];
            sim.run(&mut pace, 1, 6_000, false);
            assert!(pace.target_kbps() < 2_000, "{} after a slow first picture", pace.target_kbps());
            (sim.kbps, sim.shaky) = (25_000.0, shaky * MS);
            sim.need = [vec![0.1; 110], vec![1.5; 10]].concat(); // every two seconds a window pops up
            sim.run(&mut pace, 10, 6_000, false);
            assert!(pace.target_kbps() > 10_000, "still {}, up to {shaky} ms late", pace.target_kbps());
        }
    }

    #[test]
    fn a_speed_that_was_guessed_too_high_makes_no_lasting_queue() {
        let mut sim = Sim::new(8_000.0);
        sim.way = 5 * MS;
        let mut pace = Pace::new(30_000, 10 * MS, sim.now);
        pace.tried = true;
        sim.need = vec![0.4];
        sim.run(&mut pace, 5, 6_000, false);
        sim.run(&mut pace, 10, 6_000, false);
        assert!(sim.sizes.len() >= 570, "only {} pictures in 10 seconds", sim.sizes.len());
        assert!(sim.p95() < 60.0, "a queue stayed: {} ms", sim.p95());
    }

    #[test]
    fn a_first_picture_shows_the_speed_of_a_fast_line_too() {
        for kbps in [12_000, 25_000] {
            let mut sim = Sim::new(kbps as f64);
            sim.way = 5 * MS;
            let mut pace = Pace::new(30_000, 10 * MS, sim.now);
            sim.send(&mut pace, Cargo::Video, 70_000);
            sim.need = vec![0.02];
            sim.run(&mut pace, 1, 6_000, false);
            // A little less, or the first window would already have to wait.
            assert!((kbps * 3 / 4..kbps).contains(&pace.target_kbps()), "{} on a line of {kbps}", pace.target_kbps());
        }
    }

    #[test]
    fn what_the_first_picture_showed_is_not_forgotten() {
        for kbps in [8_000, 20_000] {
            let mut sim = Sim::new(kbps as f64);
            sim.way = 5 * MS;
            let mut pace = Pace::new(30_000, 10 * MS, sim.now);
            sim.send(&mut pace, Cargo::Video, 70_000);
            sim.run(&mut pace, 5, 1_000, false);
            assert_eq!(pace.doubts, (0, 0), "{} on a line of {kbps}", pace.target_kbps());
        }
    }

    #[test]
    fn a_line_that_was_idle_just_before_is_not_taken_for_a_slow_one() {
        for kbps in [14_000.0, 20_000.0] {
            let mut sim = Sim::new(kbps);
            sim.way = 5 * MS;
            let mut pace = Pace::new(30_000, 10 * MS, sim.now);
            for _ in 0..5 {
                sim.need = vec![0.02];
                sim.run(&mut pace, 3, 6_000, false);
                sim.need = vec![1.0];
                sim.run(&mut pace, 1, 6_000, false);
                let measured = pace.ceiling / 125.0 / kbps;
                assert!((0.85..1.1).contains(&measured), "{measured} of {kbps} kbps");
            }
        }
    }

    #[test]
    fn a_window_after_a_still_screen_shows_that_the_line_is_full() {
        let mut sim = Sim::new(20_000.0);
        sim.way = 5 * MS;
        let mut pace = Pace::new(30_000, 10 * MS, sim.now);
        pace.tried = true;
        pace.target = 22_000.0 * 125.0; // a little more than it carries
        sim.need = vec![0.02];
        sim.run(&mut pace, 1, 6_000, false);
        sim.now += Duration::from_secs(2); // a viewer with exact tiles gets nothing then
        sim.need = [vec![1.0; 26], vec![0.02; 34]].concat();
        sim.run(&mut pace, 1, 6_000, false);
        assert!(pace.target_kbps() < 20_000, "{}", pace.target_kbps());
    }

    #[test]
    fn a_window_on_shaky_wifi_does_not_cost_quality() {
        let mut sim = Sim::new(25_000.0);
        sim.way = 5 * MS;
        sim.shaky = 80 * MS;
        let mut pace = Pace::new(20_000, 10 * MS, sim.now); // never more than the line carries
        sim.need = vec![0.02];
        sim.run(&mut pace, 1, 6_000, false);
        sim.need = [vec![1.0; 13], vec![0.02; 47]].concat();
        for _ in 0..40 {
            sim.now += Duration::from_secs(2); // a viewer with exact tiles gets nothing then
            sim.run(&mut pace, 1, 6_000, false);
        }
        assert_eq!(pace.doubts.0, 0, "times full; {} kbps are left", pace.target_kbps());
    }

    #[test]
    fn small_messages_do_not_make_a_line_look_wider_than_it_is() {
        for need in [0.3, 0.35, 0.4, 0.5] {
            let mut sim = Sim::new(14_000.0);
            sim.way = 5 * MS;
            sim.need = vec![need];
            let mut pace = Pace::new(30_000, 12 * MS, sim.now); // with the time for two packets
            pace.tried = true;
            (pace.target, pace.ceiling) = (11_500.0 * 125.0, 13_500.0 * 125.0); // it was full just now
            sim.run(&mut pace, 2, 6_000, false);
            assert!(pace.target_kbps() < 14_000, "{} after pictures of {need}", pace.target_kbps());
        }
    }

    #[test]
    fn a_picture_is_timed_from_its_own_first_packet() {
        // 50 KB that leave after 100 ms and are there `all` ms later. `packets`: when each left, and its round trip.
        let first = |packets: &[(u32, u32)], all: u32| {
            let begun = Instant::now();
            let mut pace = Pace::new(30_000, 10 * MS, begun);
            pace.sent(Cargo::Video, 1, 50_000, begun + 100 * MS);
            for (left, trip) in packets {
                let (left, trip) = (begun + *left * MS, *trip * MS);
                pace.arrived(Got::default(), Some((left, trip)), left + trip); // a receipt without news
            }
            pace.arrived(Got { video: 1, ..Got::default() }, None, begun + (100 + all) * MS);
            pace.target_kbps()
        };
        assert_eq!(first(&[(100, 10), (110, 30)], 50), 8_500);
        assert_eq!(first(&[(100, 250)], 290), 8_500, "the radio slept before it");
        assert_eq!(first(&[(95, 10), (100, 250)], 290), 8_500, "the last packet of something else came through in time");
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
        sim.run(&mut pace, 2, ALWAYS_SMOOTH, false);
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

    /// Sixty pictures a second for a decoder that needs `start` ms to get going and `work` ms for each, and
    /// gives one out only when `keeps` more have come. Returns how many came out in each second, and how
    /// many were in there at most during the last one.
    fn decode(start: u32, work: u32, keeps: u32, seconds: u32) -> (Vec<u32>, u32) {
        const WAY: u32 = 10;
        let begun = Instant::now();
        let mut pace = Pace::new(30_000, 2 * WAY * MS, begun);
        let (mut line, mut receipts, mut got) = (VecDeque::new(), VecDeque::new(), Got::default());
        let (mut id, mut next, mut done, mut free_at, mut most) = (0, 0.0, 0, start, 0);
        let mut out = vec![0; seconds as usize];
        for ms in 0..seconds * 1000 {
            let now = begun + ms * MS;
            while let Some((_, got)) = receipts.pop_front_if(|r: &mut (u32, Got)| r.0 <= ms) {
                pace.arrived(got, None, now);
            }
            if f64::from(ms) >= next && pace.picture_fits(now) {
                id += 1;
                pace.sent(Cargo::Video, id, 5_000, now);
                line.push_back((ms + WAY, id));
                next = f64::max(next + 1000.0 / 60.0, f64::from(ms));
            }
            let before = got;
            if let Some((_, id)) = line.pop_front_if(|l: &mut (u32, u32)| l.0 <= ms) {
                got.video = id;
            }
            if done < got.video && ms >= free_at {
                done += 1;
                free_at = ms + work;
                got.shown = done.saturating_sub(keeps);
            }
            if got != before {
                out[ms as usize / 1000] += got.shown - before.shown;
                receipts.push_back((ms + WAY, got));
            }
            if ms >= (seconds - 1) * 1000 {
                most = most.max(got.video - got.shown);
            }
        }
        (out, most)
    }

    #[test]
    fn a_decoder_that_keeps_pictures_back_gets_enough_to_go_on() {
        for keeps in [0, 1, 2, 3, 5, 9] {
            let (out, _) = decode(30, 5, keeps, 4);
            assert!(out[3] >= 58, "it keeps {keeps}: {out:?} came out");
        }
        let (out, most) = decode(1500, 25, 0, 5);
        assert!(out[4] >= 38 && most <= 4, "a slow one needs fewer, not more: {out:?}, {most} were waiting");
    }

    #[test]
    fn a_viewer_that_never_says_what_it_shows_still_gets_pictures() {
        let (_, arrived) = decode(30, 5, u32::MAX, 10);
        assert!(arrived >= 100, "only {arrived} pictures in 10 seconds");
    }

    #[test]
    fn a_viewer_that_only_paused_keeps_nothing() {
        let now = Instant::now();
        let mut pace = Pace::new(30_000, 20 * MS, now);
        let got = |video, shown| Got { video, shown, ..Got::default() };
        pace.arrived(got(4, 1), None, now);
        assert!(pace.picture_fits(now + 300 * MS));
        assert_eq!(pace.keeps, 3);
        pace.arrived(got(5, 4), None, now + 400 * MS);
        assert_eq!(pace.keeps, 1);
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

    #[test]
    fn a_quiet_screen_on_bad_wifi_leaves_the_line_open_for_the_next_window() {
        for (shaky, least) in [(60, 58), (120, 58), (250, 45)] {
            let mut sim = Sim::new(25_000.0);
            sim.way = 5 * MS;
            sim.need = vec![0.05];
            let mut pace = Pace::new(10_000, 10 * MS, sim.now);
            sim.run(&mut pace, 2, ALWAYS_SHARP, false);
            for second in 0..30 {
                sim.shaky = shaky * MS - sim.shaky; // every other second
                sim.run(&mut pace, 1, ALWAYS_SHARP, false);
                assert_eq!(pace.target_kbps(), 10_000, "up to {shaky} ms late, second {second}");
                assert!(sim.sizes.len() >= least, "only {} pictures, up to {shaky} ms late", sim.sizes.len());
            }
        }
    }

    #[test]
    fn a_limit_above_what_the_line_carries_hardly_costs_pictures() {
        for kbps in [14_000, 17_000, 20_000, 23_000] {
            let mut sim = Sim::new(kbps as f64);
            sim.way = 5 * MS;
            let mut pace = Pace::new(30_000, 10 * MS, sim.now);
            sim.need = vec![0.02];
            sim.run(&mut pace, 3, 6_000, false);
            sim.need = vec![1.0];
            sim.run(&mut pace, 1, 6_000, false);
            sim.run(&mut pace, 4, 6_000, false);
            assert!(sim.sizes.len() >= 230, "only {} pictures in 4 seconds at {kbps} kbps", sim.sizes.len());
            assert!(sim.p95() < 60.0, "a queue built up at {kbps} kbps: {} ms", sim.p95());
        }
    }

    #[test]
    fn a_short_pause_of_the_radio_costs_no_picture() {
        let mut sim = Sim::new(20_000.0);
        sim.way = 5 * MS;
        let mut pace = Pace::new(10_000, 10 * MS, sim.now);
        sim.run(&mut pace, 1, ALWAYS_SHARP, false);
        for _ in 0..10 {
            sim.free_at = sim.now + 80 * MS;
            sim.run(&mut pace, 1, ALWAYS_SHARP, false);
            assert_eq!(sim.sizes.len(), 60);
        }
    }
}
