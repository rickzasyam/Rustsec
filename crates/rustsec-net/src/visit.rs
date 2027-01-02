//! A visit to another PC: keeps the connection and passes everything on, whatever the user sits at.

use crate::find::Listed;
use crate::link::{Client, Event, Lane, Link, LinkTx, PathInfo};
use anyhow::{bail, Context, Result};
use rustsec_protocol::wire::*;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{interval, interval_at, sleep, timeout, MissedTickBehavior};

/// What the user does.
pub struct Hands {
    /// Ends when the user leaves.
    pub acts: UnboundedReceiver<ToHost>,
    pub motions: watch::Receiver<Motion>,
}

/// What a connection brings.
pub enum News {
    /// A message for the video or the tiles, and when that picture was on the PC's screen.
    Picture(Lane, Vec<u8>, Instant),
    Sound(Vec<u8>),
    Copy(Vec<u8>),
    Word(ToClient),
    /// How the connection is doing; empty when there is nothing to say.
    Status(String),
    Stats(String),
}

/// What has been shown since somebody last looked.
#[derive(Debug, Default)]
pub struct Counts {
    pub pictures: u32,
    /// From the PC's screen to this one: all of them together, and the worst. Zero if not known.
    pub delay: Duration,
    pub worst: Duration,
    pub codec: Option<Codec>,
}

impl Counts {
    /// One more is on the screen, that appeared on the PC's own at `since`.
    pub fn add(&mut self, since: Instant) {
        let delay = since.elapsed();
        self.pictures += 1;
        self.delay += delay;
        self.worst = self.worst.max(delay);
    }

    /// Starts counting again.
    pub fn take(&mut self) -> Self {
        let codec = self.codec;
        std::mem::replace(self, Self { codec, ..Self::default() })
    }
}

/// What the user looks at.
pub trait View: Sync {
    fn hello(&self) -> Hello;
    fn counts(&self) -> Counts;
    /// A connection begins. The answer takes what it brings, without waiting, and is dropped at its
    /// end. `shown` hears which picture can be seen.
    fn begin<'a>(&'a self, tx: &Arc<LinkTx>, shown: watch::Sender<u32>) -> Box<dyn FnMut(News) + Send + 'a>;
}

/// Tries until the PC answers. It may be starting, or this device just changed to another network.
async fn reach(client: &Client, pc: &Listed) -> Link {
    loop {
        match timeout(Duration::from_secs(10), client.connect(&pc.id, pc.near.as_slice())).await {
            Ok(Ok(link)) => return link,
            Ok(Err(e)) => tracing::info!("no connection yet: {e:#}"),
            Err(_) => tracing::info!("no answer yet"),
        }
        sleep(Duration::from_millis(1400)).await;
    }
}

/// The first connection to a PC.
pub async fn knock(client: &Client, pc: &Listed) -> Result<Link> {
    let link = timeout(Duration::from_secs(20), reach(client, pc)).await.ok();
    link.with_context(|| format!("{} does not answer. Is it on, with Rustsec open and signed in?", pc.name))
}

/// Goes on until the user leaves. An error is something to tell the user.
pub async fn watch(client: &Client, pc: &Listed, mut link: Link, view: &impl View, mut hands: Hands) -> Result<()> {
    while session(&mut link, view, &mut hands).await {
        if let Some(why) = link.tx.goodbye() {
            bail!("{why}");
        }
        tracing::info!("the connection broke: {:?}", link.tx.end());
        let mut again = pin!(reach(client, pc));
        link = loop {
            tokio::select! {
                // What is typed now must not arrive all at once later.
                act = hands.acts.recv() => if act.is_none() { return Ok(()) },
                link = &mut again => break link,
            }
        };
    }
    Ok(())
}

const IGNORED: &str = "Windows ignores your clicks on this administrator window. Click anywhere else to go on. \
    To allow them: Rustsec on the PC, Settings > Host > Control administrator windows.";

/// Uses one connection until it ends. False if the user left.
async fn session(link: &mut Link, view: &impl View, hands: &mut Hands) -> bool {
    let tx = link.tx.clone();
    let _ = tx.send(Lane::Control, &[&encode(&ToHost::Hello(view.hello()))]).await;
    let (report, mut shown) = watch::channel(0);
    let mut news = view.begin(&tx, report);
    let mut mouse = JoinSet::new();
    let (mut motions, quick) = (hands.motions.clone(), tx.clone());
    mouse.spawn(async move {
        while motions.changed().await.is_ok() {
            let motion = *motions.borrow_and_update();
            quick.send_datagram(encode(&Quick::Motion(motion)));
            // Gaming mice report a thousand times a second.
            sleep(Duration::from_millis(2)).await;
        }
    });

    let start = Instant::now();
    let (mut got, mut clock, mut meter, mut silent) = (Got::default(), Clock::new(start), Meter::new(start), false);
    // To be seen besides the picture.
    let mut notice = "";
    let receipt = |got: Got| tx.send_datagram(encode(&Quick::Got(got)));
    let (mut often, mut seconds) = (interval(Duration::from_millis(50)), 0);
    // Numbers over less than a second would be nonsense.
    let mut second = interval_at((start + Duration::from_secs(1)).into(), Duration::from_secs(1));
    second.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            act = hands.acts.recv() => {
                let Some(act) = act else { return false };
                let _ = tx.send(Lane::Control, &[&encode(&act)]).await;
            }
            event = link.recv() => match event {
                None => {
                    news(News::Status("Connection lost. Reconnecting...".into()));
                    news(News::Word(ToClient::Rumble { large: 0, small: 0 }));
                    return true;
                }
                Some(Event::Message(lane @ (Lane::Video | Lane::Tiles), message)) => {
                    let now = Instant::now();
                    let Some((head, _)) = split::<Head>(&message) else { continue };
                    if lane == Lane::Video {
                        got.video = head.id;
                        news(News::Status(notice.into()));
                    } else {
                        got.tiles = head.id;
                    }
                    receipt(got);
                    let trip = clock.trip(head.sent, now, tx.path().map_or(Duration::ZERO, |p| p.rtt));
                    let since = now.checked_sub(trip + Duration::from_micros(100) * head.age.into()).unwrap_or(now);
                    news(News::Picture(lane, message, since));
                }
                Some(Event::Message(Lane::Control, message)) => match decode(&message) {
                    Some(ToClient::Trouble(why)) => news(News::Status(format!("The PC cannot show its screen: {why}"))),
                    Some(ToClient::Ignored(on)) => {
                        notice = if on { IGNORED } else { "" };
                        news(News::Status(notice.into()));
                    }
                    Some(word) => news(News::Word(word)),
                    None => {}
                },
                Some(Event::Message(Lane::Clipboard, copy)) => news(News::Copy(copy)),
                Some(Event::Datagram(data)) => if let Some(Quick::Sound(piece)) = decode(&data) {
                    news(News::Sound(piece));
                },
            },
            Ok(()) = shown.changed() => {
                got.shown = *shown.borrow_and_update();
                receipt(got);
            }
            // Both may have been lost, and the PC lets go of everything when it hears nothing.
            _ = often.tick() => {
                receipt(got);
                let motion = *hands.motions.borrow();
                if motion.seq != 0 {
                    tx.send_datagram(encode(&Quick::Motion(motion)));
                }
            }
            _ = second.tick() => {
                let Some(path) = tx.path() else { continue };
                let (line, quiet) = meter.read(&path, view.counts(), Instant::now());
                if std::mem::replace(&mut silent, quiet) != quiet {
                    news(News::Status(if quiet { "The connection is interrupted. Waiting..." } else { notice }.into()));
                }
                seconds += 1;
                if seconds % 10 == 0 {
                    let _ = tx.send(Lane::Control, &[&encode(&ToHost::Report(line.clone()))]).await;
                }
                news(News::Stats(line));
            }
        }
    }
}

/// Estimates how long a message was on its way, although the two clocks know nothing of each other.
struct Clock {
    start: Instant,
    turned: Instant,
    /// The fastest way in the last few seconds and before: how far the clocks seemed apart, in
    /// microseconds, and the round trip.
    best: Option<[(u32, Duration); 2]>,
}

impl Clock {
    fn new(start: Instant) -> Self {
        Self { start, turned: start, best: None }
    }

    fn trip(&mut self, sent: u32, now: Instant, rtt: Duration) -> Duration {
        // The way itself and what the clocks differ, which stays the same.
        let apart = (now.duration_since(self.start).as_micros() as u32).wrapping_sub(sent);
        let faster = |a: (u32, Duration), b: (u32, Duration)| (if (a.0.wrapping_sub(b.0) as i32) < 0 { a.0 } else { b.0 }, a.1.min(b.1));
        let this = (apart, rtt);
        let best = self.best.get_or_insert([this; 2]);
        let age = now.duration_since(self.turned);
        if age > Duration::from_secs(5) {
            // Clocks drift, and another way may be longer: forget the old one.
            *best = [if age > Duration::from_secs(10) { this } else { best[1] }, this];
            self.turned = now;
        }
        best[1] = faster(best[1], this);
        let (least, rtt) = faster(best[0], best[1]);
        rtt / 2 + Duration::from_micros(apart.wrapping_sub(least).into())
    }
}

/// Turns counters into numbers for the user.
struct Meter {
    since: Instant,
    received: u64,
    heard: Instant,
}

impl Meter {
    fn new(now: Instant) -> Self {
        Self { since: now, received: 0, heard: now }
    }

    /// The numbers since the last call, and whether the line has gone silent.
    fn read(&mut self, path: &PathInfo, counts: Counts, now: Instant) -> (String, bool) {
        let seconds = now.duration_since(std::mem::replace(&mut self.since, now)).as_secs_f32().max(0.001);
        let before = std::mem::replace(&mut self.received, path.received_bytes);
        // A new way has a counter of its own.
        let bytes = path.received_bytes.checked_sub(before).unwrap_or(path.received_bytes);
        if bytes > 0 {
            self.heard = now;
        }
        let mut line = format!("{} | Network {} ms", path.route, path.rtt.as_millis());
        if !counts.delay.is_zero() {
            line += &format!(" | Delay {} ms (max {})", (counts.delay / counts.pictures).as_millis(), counts.worst.as_millis());
        }
        line += &format!(" | {:.0} fps | {:.1} Mbps", counts.pictures as f32 / seconds, bytes as f32 * 8e-6 / seconds);
        line += match counts.codec {
            Some(Codec::Hevc) => " | H.265",
            Some(Codec::H264) => " | H.264",
            None => "",
        };
        (line, now.duration_since(self.heard) > Duration::from_millis(2500))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::line_in_a_box::{address, plug_in, Line, Plug};
    use crate::link::{Host, Reach, Route};
    use crate::pace::{Cargo, Pace};
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::{EndpointAddr, SecretKey, TransportAddr};
    use rustsec_protocol::account::{Account, DeviceId};
    use std::sync::Mutex;
    use tokio::sync::mpsc::unbounded_channel;

    const MS: Duration = Duration::from_millis(1);
    const PC: DeviceId = [7; 16];

    /// Notes how many milliseconds late each picture was, and when there were new numbers.
    struct Eyes {
        start: Instant,
        late: Mutex<Vec<f64>>,
        numbers: Mutex<Vec<Instant>>,
    }

    impl Eyes {
        fn new() -> Self {
            Self { start: Instant::now(), late: Mutex::default(), numbers: Mutex::default() }
        }
    }

    impl View for Eyes {
        fn hello(&self) -> Hello {
            let settings = Settings { codec: Codec::H264, max_kbps: 0, size: None, smooth_first: false, lock_bitrate: false, sound: false, clipboard: false };
            Hello { name: String::new(), hz: 60, tiles: true, settings }
        }

        fn counts(&self) -> Counts {
            Counts::default()
        }

        fn begin<'a>(&'a self, _: &Arc<LinkTx>, shown: watch::Sender<u32>) -> Box<dyn FnMut(News) + Send + 'a> {
            Box::new(move |news| match news {
                News::Picture(Lane::Video, message, _) => {
                    let (head, _) = split::<Head>(&message).unwrap();
                    self.late.lock().unwrap().push((self.start.elapsed().as_micros() as u32 - head.sent) as f64 / 1000.0);
                    shown.send_replace(head.id);
                }
                News::Stats(_) => self.numbers.lock().unwrap().push(Instant::now()),
                _ => {}
            })
        }
    }

    /// Both ends of a connection over a simulated line, and the plug of the PC.
    async fn in_a_box(line: Line) -> (Host, Client, Link, Link, Plug) {
        let (pc, laptop) = plug_in(line, Line { kbps: 10_000, ..line });
        let known = MemoryLookup::new();
        let id = SecretKey::from_bytes(&Account::from_secret("mine").host_key(&PC)).public();
        known.add_endpoint_info(EndpointAddr::new(id).with_addrs([TransportAddr::Custom(address("pc"))]));
        let mut host = Host::bind(Account::from_secret("mine"), &PC, 0, Reach::Box(pc.clone(), known.clone())).await.unwrap();
        let client = Client::new(Account::from_secret("mine"), Reach::Box(laptop, known)).await.unwrap();
        let (link, server) = tokio::join!(client.connect(&PC, &[]), host.accept());
        (host, client, link.unwrap(), server.unwrap(), pc)
    }

    /// Sends 60 pictures a second plus exact tiles over a simulated line, the way the host does.
    /// Returns how many milliseconds late the pictures were (sorted), how many arrived, and how late
    /// 95 % of the mouse movements were at most.
    async fn pictures(name: &str, line: Line, max_kbps: u32, seconds: u32) -> (Vec<f64>, usize, f64) {
        let (host, _client, mut link, mut server, _) = in_a_box(line).await;
        let eyes = Eyes::new();
        let (moves, motions) = watch::channel(Motion::default());
        let (mut mouse, mut newest) = (vec![], 0);

        let sending = async {
            let mut pace = Pace::new(max_kbps, server.tx.path().unwrap().rtt, Instant::now());
            let (mut tick, mut hand) = (interval(Duration::from_micros(16_667)), interval(8 * MS));
            let (mut id, mut batch, mut ticks) = (0u32, 0u32, 0);
            while ticks < 60 * seconds {
                tokio::select! {
                    event = server.recv() => if let Some(Event::Datagram(d)) = event {
                        match decode(&d) {
                            Some(Quick::Got(got)) => {
                                pace.arrived(got, host.packets(), Instant::now());
                                host.pace(&pace);
                            }
                            Some(Quick::Motion(m)) if m.seq > newest => {
                                newest = m.seq;
                                mouse.push((eyes.start.elapsed().as_micros() as u32 - m.seq) as f64 / 1000.0);
                            }
                            _ => {}
                        }
                    },
                    // The mouse rests for a second, then it moves for a second.
                    _ = hand.tick() => if eyes.start.elapsed().as_secs() % 2 == 1 {
                        moves.send_replace(Motion { seq: eyes.start.elapsed().as_micros() as u32, ..Motion::default() });
                    },
                    _ = tick.tick() => {
                        ticks += 1;
                        let now = Instant::now();
                        let head = |id, load| encode(&Head { id, scene: 0, sent: eyes.start.elapsed().as_micros() as u32, age: 0, load });
                        if pace.picture_fits(now) {
                            id += 1;
                            let size = pace.encoder_kbps(u32::MAX) as usize * 125 / 60 * if id == 1 { 10 } else { 1 };
                            pace.sent(Cargo::Video, id, size, now);
                            let head = head(id, Load::Video { codec: Codec::H264, key: false, width: 0, height: 0, changed: vec![] });
                            server.tx.send(Lane::Video, &[&head, &vec![7; size]]).await.unwrap();
                        }
                        let room = pace.tile_room(now);
                        if room > 4000 {
                            batch += 1;
                            pace.sent(Cargo::Tiles, batch, room, now);
                            server.tx.send(Lane::Tiles, &[&head(batch, Load::Tiles(vec![])), &vec![9; room]]).await.unwrap();
                        }
                    }
                }
            }
        };
        let (_acts, acts) = unbounded_channel();
        let mut hands = Hands { acts, motions };
        tokio::select! { _ = sending => {}, _ = session(&mut link, &eyes, &mut hands) => panic!("the line died") }
        mouse.sort_by(f64::total_cmp);
        let mouse = mouse[mouse.len() * 95 / 100];
        let mut late = eyes.late.into_inner().unwrap();
        let (got, first) = (late.len(), late[0]);
        let mut late = late.split_off(60.min(got / 4));
        late.sort_by(f64::total_cmp);
        let at = |p: usize| late[late.len() * p / 100];
        println!("{name:<30} {got:>4} pictures, ms late: median {:>5.1} p95 {:>5.1} p99 {:>5.1}, first {first:.0}, mouse p95 {mouse:.1}", at(50), at(95), at(99));
        (late, got, mouse)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 6)]
    async fn pictures_stay_fresh_on_good_and_bad_lines() {
        let home = Line { kbps: 30_000, one_way_ms: 15, queue_ms: 150, loss: 0.0 };
        // This measures real time, and something else may keep the computer busy.
        for _ in 0..3 {
            let (good, wifi, slow, fast, quiet) = tokio::join!(
                pictures("30 Mbps", home, 10_000, 6),
                pictures("30 Mbps, 3 % lost", Line { loss: 0.03, ..home }, 10_000, 6),
                pictures("6 Mbps, slow router, 1 % lost", Line { kbps: 6_000, queue_ms: 400, loss: 0.01, ..home }, 10_000, 6),
                pictures("100 Mbps, 40 Mbps wanted", Line { kbps: 100_000, one_way_ms: 5, ..home }, 40_000, 6),
                pictures("a quiet screen, 2 % lost", Line { one_way_ms: 5, loss: 0.02, ..home }, 100, 10),
            );
            // Little goes over the line, but what goes must not wait.
            let mouse = quiet.2 < 12.0;
            let fine = |(late, got, _): (Vec<f64>, usize, f64), p95: f64, least: usize| late[late.len() * 95 / 100] < p95 && got > least;
            if mouse && fine(good, 35.0, 340) && fine(wifi, 80.0, 320) && fine(slow, 140.0, 150) && fine(fast, 25.0, 340) {
                return;
            }
        }
        panic!("too late or too few, three times in a row");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_radio_that_sleeps_does_not_make_the_line_look_narrow() {
        let (host, _client, mut link, mut pc, plug) = in_a_box(Line { kbps: 30_000, one_way_ms: 5, queue_ms: 400, loss: 0.0 }).await;
        let eyes = Eyes::new();
        let ((_acts, acts), (_motions, motions)) = (unbounded_channel(), watch::channel(Motion::default()));
        let mut hands = Hands { acts, motions };
        let first_picture = async {
            let mut pace = Pace::new(30_000, pc.tx.path().unwrap().rtt, Instant::now());
            plug.sleep(300 * MS);
            pace.sent(Cargo::Video, 1, 70_000, Instant::now());
            let load = Load::Video { codec: Codec::H264, key: true, width: 0, height: 0, changed: vec![] };
            pc.tx.send(Lane::Video, &[&encode(&Head { id: 1, scene: 0, sent: 0, age: 0, load }), &vec![7; 70_000]]).await.unwrap();
            while pace.got.video == 0 {
                if let Some(Event::Datagram(d)) = pc.recv().await {
                    if let Some(Quick::Got(got)) = decode(&d) {
                        pace.arrived(got, host.packets(), Instant::now());
                    }
                }
            }
            pace.target_kbps()
        };
        tokio::select! {
            kbps = first_picture => assert!(kbps > 12_000, "taken for {kbps} kbps"),
            _ = session(&mut link, &eyes, &mut hands) => panic!("the line died"),
        }
    }

    /// Both ends of a connection. It lasts as long as the first two.
    async fn at_home() -> (Host, Client, Link, Link) {
        let mut host = Host::bind(Account::from_secret("mine"), &PC, 0, Reach::ThisNetwork).await.unwrap();
        let client = Client::new(Account::from_secret("mine"), Reach::ThisNetwork).await.unwrap();
        let near = [([127, 0, 0, 1], host.port()).into()];
        let (link, pc) = tokio::join!(client.connect(&PC, &near), host.accept());
        (host, client, link.unwrap(), pc.unwrap())
    }

    #[tokio::test]
    async fn the_numbers_always_cover_a_whole_second() {
        let (_host, _client, mut link, _pc) = at_home().await;
        let eyes = Eyes::new();
        let ((_acts, acts), (_motions, motions)) = (unbounded_channel(), watch::channel(Motion::default()));
        let mut hands = Hands { acts, motions };
        let busy = async {
            sleep(1100 * MS).await;
            // Something else needs the whole computer for a while.
            std::thread::sleep(1500 * MS);
            sleep(1100 * MS).await;
        };
        tokio::select! { _ = busy => {}, _ = session(&mut link, &eyes, &mut hands) => panic!("the line died") }
        let mut before = eyes.start;
        let gaps: Vec<_> = eyes.numbers.into_inner().unwrap().into_iter().map(|n| n - std::mem::replace(&mut before, n)).collect();
        assert!(gaps.len() == 3 && gaps.iter().all(|gap| *gap > 950 * MS), "{gaps:?}");
    }

    #[tokio::test]
    async fn receipts_are_repeated_because_the_pc_waits_for_lost_ones() {
        let (_host, _client, mut link, mut pc) = at_home().await;
        let eyes = Eyes::new();
        let ((_acts, acts), (_motions, motions)) = (unbounded_channel(), watch::channel(Motion::default()));
        let mut hands = Hands { acts, motions };
        let listening = async {
            let load = Load::Video { codec: Codec::H264, key: true, width: 0, height: 0, changed: vec![] };
            pc.tx.send(Lane::Video, &[&encode(&Head { id: 5, scene: 0, sent: 0, age: 0, load })]).await.unwrap();
            let mut receipts = 0;
            while receipts < 6 {
                if let Some(Event::Datagram(d)) = pc.recv().await {
                    receipts += matches!(decode(&d), Some(Quick::Got(Got { video: 5, shown: 5, .. }))) as u32;
                }
            }
        };
        tokio::select! {
            done = timeout(Duration::from_secs(1), listening) => done.expect("the PC waits forever"),
            _ = session(&mut link, &eyes, &mut hands) => panic!("the line died"),
        }
    }

    #[test]
    fn the_trip_is_known_although_the_clocks_differ() {
        let start = Instant::now();
        let mut clock = Clock::new(start);
        let mut check = |i: u32, way: Duration, rtt: Duration| {
            let left = i * 10 * MS;
            // The PC's clock wraps around after five seconds, and runs a little fast.
            let sent = (u32::MAX - 5_000_000).wrapping_add(left.as_micros() as u32 + i / 50);
            let trip = clock.trip(sent, start + 777 * MS + left + way, rtt);
            trip.abs_diff(way)
        };
        for i in 0..1500 {
            let late = if i % 7 == 0 { 25 * MS } else { i % 3 * MS };
            let off = check(i, 12 * MS + late, 24 * MS + late);
            assert!(i < 7 || off < 2 * MS, "{off:?} off after {i}");
        }
        // The way over the relay is longer than the direct one, and then it is short again.
        for (from, way) in [(1500, 40 * MS), (3500, 5 * MS)] {
            for i in from..from + 2000 {
                let off = check(i, way + i % 3 * MS, 2 * way);
                assert!(i < from + 1100 || off < 3 * MS, "{off:?} off after {i}");
            }
        }
    }

    #[test]
    fn the_numbers_are_per_second_and_silence_is_noticed() {
        let start = Instant::now();
        let mut meter = Meter::new(start);
        let path = |received_bytes| PathInfo {
            route: Route::Internet,
            remote: String::new(),
            rtt: 18 * MS,
            received_bytes,
            sent_packets: 0,
            lost_packets: 0,
        };
        let counts = || Counts { pictures: 120, delay: 120 * 27 * MS, worst: 61 * MS, codec: Some(Codec::Hevc) };
        let (line, silent) = meter.read(&path(3_000_000), counts(), start + 2000 * MS);
        for part in ["Direct over the internet", "Network 18 ms", "Delay 27 ms", "60 fps", "12.0 Mbps", "H.265"] {
            assert!(line.contains(part), "no {part} in {line}");
        }
        assert!(!silent);
        // Another way was found, with its own counter.
        let (line, _) = meter.read(&path(125_000), Counts::default(), start + 3000 * MS);
        assert!(line.contains("1.0 Mbps") && !line.contains("Delay"), "{line}");
        assert!(!meter.read(&path(125_000), Counts::default(), start + 5000 * MS).1, "the PC only says something every two seconds");
        assert!(meter.read(&path(125_000), Counts::default(), start + 6500 * MS).1);
        assert!(!meter.read(&path(125_100), Counts::default(), start + 7000 * MS).1);
    }
}
