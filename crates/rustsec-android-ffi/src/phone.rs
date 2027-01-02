//! A visit from the phone. The app brings the screen, the speakers and the fingers; everything
//! else works as on Windows.

use anyhow::Context;
use rustsec_net::find::{find, Listed};
use rustsec_net::link::{Client, LinkTx, Reach};
use rustsec_net::visit::{knock, watch as stay, Counts, Hands, News, View};
use rustsec_protocol::account::{Account, DeviceId};
use rustsec_protocol::audio::decode_stereo_adpcm;
use rustsec_protocol::wire::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender, WeakUnboundedSender};
use tokio::sync::{oneshot, watch, Notify};
use tokio::task::spawn_blocking;

/// What only the app can do. Nothing here may wait, except `video`.
pub trait App: Send + Sync + 'static {
    /// A picture for the decoder. False if it cannot go on without one that stands on its own.
    fn video(&self, id: u32, codec: Codec, key: bool, size: (u16, u16), data: &[u8]) -> bool;
    fn sound(&self, pcm: &[i16]);
    fn rumble(&self, large: u8, small: u8);
    /// Something to tell the user, or nothing any more.
    fn status(&self, text: &str);
    fn stats(&self, line: &str);
    fn ended(&self, why: &str);
}

/// Pictures on their way through the decoder.
#[derive(Default)]
struct Showing {
    /// Hears which picture is on the screen, or of no use.
    report: watch::Sender<u32>,
    waiting: VecDeque<(u32, Instant)>,
    /// The PC has heard already that the decoder gives back other numbers.
    odd: bool,
    counts: Counts,
}

/// Dropping it leaves the PC.
pub struct Visit {
    acts: UnboundedSender<ToHost>,
    motions: watch::Sender<Motion>,
    buttons: AtomicU8,
    showing: Arc<Mutex<Showing>>,
    network: Arc<Notify>,
    _here: oneshot::Sender<()>,
}

impl Visit {
    /// `account` may take a while.
    pub fn start(reach: Reach, account: impl FnOnce() -> Account + Send + 'static, pc: Listed, hello: Hello, app: Arc<dyn App>) -> Self {
        let ((acts, todo), (motions, moved)) = (unbounded_channel(), watch::channel(Motion::default()));
        let ((_here, gone), network, showing) = (oneshot::channel(), Arc::new(Notify::new()), Arc::<Mutex<Showing>>::default());
        let screen = Screen { app: app.clone(), hello, showing: showing.clone(), acts: acts.downgrade() };
        let (hands, news) = (Hands { acts: todo, motions: moved }, network.clone());
        tokio::spawn(async move {
            let visit = async {
                let client = Client::new(spawn_blocking(account).await?, reach).await?;
                let there = async {
                    let link = knock(&client, &pc).await?;
                    stay(&client, &pc, link, &screen, hands).await.with_context(|| format!("The connection to {} ended", pc.name))
                };
                let tell = async {
                    loop {
                        news.notified().await;
                        client.network_changed().await;
                    }
                };
                let end = tokio::select! {
                    end = there => end,
                    () = tell => Ok(()),
                    _ = gone => Ok(()),
                };
                client.close().await;
                end
            };
            if let Err(e) = visit.await {
                app.ended(&format!("{e:#}"));
            }
        });
        Self { acts, motions, buttons: AtomicU8::new(0), showing, network, _here }
    }

    /// 0 to 65535 across the screen, one bit for every button that is down, and 120 for a notch.
    pub fn mouse(&self, x: u16, y: u16, buttons: u8, wheel: i16) {
        self.motions.send_modify(|m| (m.seq, m.at) = (m.seq.wrapping_add(1), (x, y)));
        let motion = *self.motions.borrow();
        let before = self.buttons.swap(buttons, Relaxed);
        for button in 0..5 {
            let down = buttons >> button & 1 == 1;
            if down != (before >> button & 1 == 1) {
                self.act(ToHost::Button { button, down, motion });
            }
        }
        if wheel != 0 {
            self.act(ToHost::Wheel { x: 0, y: wheel, motion });
        }
    }

    pub fn act(&self, act: ToHost) {
        let _ = self.acts.send(act);
    }

    /// The decoder has put this picture on the screen.
    pub fn shown(&self, id: u32) {
        let mut showing = self.showing.lock().unwrap();
        // Not every decoder gives back the number that went in, but they come out in the same order.
        let place = showing.waiting.iter().position(|w| w.0 == id);
        if let (None, false, Some(&(first, _))) = (place, showing.odd, showing.waiting.front()) {
            showing.odd = true;
            self.act(ToHost::Report(format!("the decoder says picture {id} instead of {first}")));
        }
        let newest = (0..=place.unwrap_or(0)).map_while(|_| showing.waiting.pop_front()).last();
        if let Some((id, since)) = newest {
            showing.counts.add(since);
            showing.report.send_replace(id);
        }
    }

    pub fn network_changed(&self) {
        self.network.notify_one();
    }
}

struct Screen {
    app: Arc<dyn App>,
    hello: Hello,
    showing: Arc<Mutex<Showing>>,
    acts: WeakUnboundedSender<ToHost>,
}

impl View for Screen {
    fn hello(&self) -> Hello {
        self.hello.clone()
    }

    fn counts(&self) -> Counts {
        self.showing.lock().unwrap().counts.take()
    }

    fn begin<'a>(&'a self, _: &Arc<LinkTx>, report: watch::Sender<u32>) -> Box<dyn FnMut(News) + Send + 'a> {
        *self.showing.lock().unwrap() = Showing { report, ..Showing::default() };
        let (pictures, work) = channel();
        let (app, showing, acts, settings) = (self.app.clone(), self.showing.clone(), self.acts.clone(), self.hello.settings);
        std::thread::spawn(move || feed(work, &*app, &showing, &acts, settings));
        let (app, mut said) = (&self.app, None);
        Box::new(move |news| match news {
            News::Picture(_, message, since) => _ = pictures.send((message, since)),
            News::Sound(piece) => _ = decode_stereo_adpcm(&piece).map(|pcm| app.sound(&pcm)),
            News::Word(ToClient::Rumble { large, small }) => app.rumble(large, small),
            News::Status(text) if said.as_ref() == Some(&text) => {}
            News::Status(text) => {
                app.status(&text);
                said = Some(text);
            }
            News::Stats(line) => app.stats(&line),
            News::Copy(_) | News::Word(_) => {}
        })
    }
}

/// Hands the pictures of one connection to the decoder.
fn feed(work: Receiver<(Vec<u8>, Instant)>, app: &dyn App, showing: &Mutex<Showing>, acts: &WeakUnboundedSender<ToHost>, settings: Settings) {
    let say = |act| _ = acts.upgrade().map(|acts| acts.send(act));
    // The picture that should come out next, and since when. The last one that stood on its own.
    let (mut lost, mut next, mut start) = (false, (0, Instant::now()), 0);
    for (message, since) in work {
        let Some((Head { id, load: Load::Video { codec, key, width, height, .. }, .. }, data)) = split(&message) else { continue };
        showing.lock().unwrap().waiting.push_back((id, since));
        if key {
            start = id;
        }
        // After a loss the decoder can only go on with a picture that stands on its own.
        let taken = (key || !lost) && app.video(id, codec, key, (width, height), data);
        let mut showing = showing.lock().unwrap();
        let first = showing.waiting.front().map_or(0, |w| w.0);
        if first != next.0 {
            next = (first, Instant::now());
        }
        // No standard lets a decoder keep more than sixteen pictures.
        let hangs = showing.waiting.len() > 16 && next.1.elapsed() > Duration::from_secs(3);
        if taken && !hangs {
            showing.counts.codec = Some(codec);
            lost = false;
            continue;
        }
        // Nothing that is still inside will come out any more.
        showing.waiting.clear();
        showing.report.send_replace(id);
        if key || !lost {
            let what = format!("the decoder {} picture {id}", if hangs { "hangs at" } else { "could not use" });
            tracing::warn!("{what}");
            say(ToHost::Report(what));
            // Some phones stop right after the first picture in H.265.
            let other = codec == Codec::Hevc && id < start + 100;
            say(if other { ToHost::Settings(Settings { codec: Codec::H264, ..settings }) } else { ToHost::Refresh });
        }
        lost = true;
    }
}

/// Takes a moment the first time, because guessing passwords must be slow.
pub fn account(secret: &str) -> Account {
    static LAST: Mutex<Option<(String, Account)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    if !last.as_ref().is_some_and(|(known, _)| known == secret) {
        *last = None;
    }
    last.get_or_insert_with(|| (secret.into(), Account::from_secret(secret))).1.clone()
}

/// A PC as the app keeps it.
pub fn card(pc: &Listed) -> Value {
    json!({ "id": pc.id, "name": pc.name, "online": pc.online, "near": pc.near })
}

pub fn from_card(card: &Value) -> Option<Listed> {
    let pc: Listed = serde_json::from_value(card.clone()).ok()?;
    Some(Listed { online: card["online"] == true, near: serde_json::from_value(card["near"].clone()).ok()?, ..pc })
}

/// What the app's list shows. `known` is the list it had before.
pub async fn look(account: Account, reach: Reach, known: &str) -> Value {
    let known = serde_json::from_str::<Vec<Value>>(known).unwrap_or_default();
    let code = account.code();
    let (pcs, trouble) = match Client::new(account, reach).await {
        Ok(client) => {
            // A phone shares nothing, so it is not on the list itself.
            let found = find(&client, known.iter().filter_map(from_card).collect(), &DeviceId::default()).await;
            client.close().await;
            found
        }
        Err(e) => (vec![], format!("This phone cannot use its network: {e:#}")),
    };
    json!({ "code": code, "pcs": pcs.iter().map(card).collect::<Vec<_>>(), "trouble": trouble })
}

/// The newest lines of the log, for the app to show.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<VecDeque<String>>>);

impl Log {
    pub fn text(&self) -> String {
        self.0.lock().unwrap().iter().map(String::as_str).collect()
    }
}

impl io::Write for Log {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        let mut lines = self.0.lock().unwrap();
        lines.push_back(String::from_utf8_lossy(line).into_owned());
        if lines.len() > 200 {
            lines.pop_front();
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustsec_net::link::{Event, Host, Lane, Link};
    use rustsec_net::pace::{Cargo, Pace};
    use rustsec_protocol::account::sign_in;
    use rustsec_protocol::audio::encode_stereo_adpcm;
    use std::io::Write;
    use std::sync::atomic::AtomicBool;
    use tokio::time::{sleep, timeout};

    const MS: Duration = Duration::from_millis(1);

    /// An app that writes down what it is told.
    #[derive(Default)]
    struct Robot {
        heard: Mutex<Vec<String>>,
        /// Its decoder can only go on with a new start, or not even with that.
        lost: AtomicBool,
        broken: AtomicBool,
    }

    impl Robot {
        fn note(&self, text: String) {
            self.heard.lock().unwrap().push(text);
        }
        async fn until(&self, what: &str) {
            let start = Instant::now();
            while !self.heard.lock().unwrap().iter().any(|h| h.contains(what)) {
                assert!(start.elapsed() < 8000 * MS, "no \"{what}\" in {:?}", self.heard.lock().unwrap());
                sleep(2 * MS).await;
            }
            let mut heard = self.heard.lock().unwrap();
            let found = heard.iter().position(|h| h.contains(what)).unwrap();
            heard.drain(..=found);
        }
    }

    impl App for Robot {
        fn video(&self, id: u32, codec: Codec, key: bool, (w, h): (u16, u16), data: &[u8]) -> bool {
            if key {
                self.lost.store(false, Relaxed);
            }
            let taken = !self.lost.load(Relaxed) && !self.broken.load(Relaxed);
            self.note(format!("video {id} {codec:?} {key} {w}x{h} {data:?} {taken}"));
            taken
        }
        fn sound(&self, pcm: &[i16]) {
            self.note(format!("sound {}", pcm.len()));
        }
        fn rumble(&self, large: u8, small: u8) {
            self.note(format!("rumble {large} {small}"));
        }
        fn status(&self, text: &str) {
            self.note(format!("status {text}"));
        }
        fn stats(&self, line: &str) {
            self.note(format!("stats {line}"));
        }
        fn ended(&self, why: &str) {
            self.note(format!("ended {why}"));
        }
    }

    async fn home(port: u16) -> Host {
        Host::bind(Account::from_secret("mine"), &[1; 16], port, Reach::ThisNetwork).await.unwrap()
    }

    fn go(host: &Host) -> (Visit, Arc<Robot>) {
        let robot = Arc::new(Robot::default());
        let pc = Listed { id: [1; 16], name: "home".into(), online: true, near: Some(([127, 0, 0, 1], host.port()).into()) };
        let settings = Settings { codec: Codec::Hevc, max_kbps: 30_000, size: None, smooth_first: false, lock_bitrate: false, sound: true, clipboard: false };
        let hello = Hello { name: "phone".into(), hz: 120, tiles: false, settings };
        (Visit::start(Reach::ThisNetwork, || Account::from_secret("mine"), pc, hello, robot.clone()), robot)
    }

    async fn arrival(host: &mut Host) -> Link {
        timeout(5000 * MS, host.accept()).await.expect("nobody came").unwrap()
    }

    async fn show(pc: &Link, id: u32, key: bool) {
        show_as(Codec::Hevc, pc, id, key).await;
    }

    async fn show_as(codec: Codec, pc: &Link, id: u32, key: bool) {
        let load = Load::Video { codec, key, width: 1280, height: 720, changed: vec![] };
        pc.tx.send(Lane::Video, &[&encode(&Head { id, scene: id, sent: 0, age: 0, load }), &[7, 8, 9]]).await.unwrap();
    }

    /// Listens until something fits.
    async fn hear<T>(pc: &mut Link, what: &str, fits: impl FnMut(Option<ToHost>, Option<Quick>) -> Option<T>) -> T {
        hear_for(3000 * MS, pc, what, fits).await
    }

    async fn hear_for<T>(time: Duration, pc: &mut Link, what: &str, mut fits: impl FnMut(Option<ToHost>, Option<Quick>) -> Option<T>) -> T {
        let listen = async {
            loop {
                let found = match pc.recv().await.expect("the phone hung up") {
                    Event::Message(Lane::Control, message) => fits(decode(&message), None),
                    Event::Datagram(data) => fits(None, decode(&data)),
                    other => panic!("{other:?}"),
                };
                if let Some(found) = found {
                    return found;
                }
            }
        };
        timeout(time, listen).await.unwrap_or_else(|_| panic!("{what}"))
    }

    async fn receipt(pc: &mut Link, video: u32, shown: u32) {
        let what = format!("no receipt for {video}, {shown}");
        hear(pc, &what, |_, quick| matches!(quick, Some(Quick::Got(g)) if (g.video, g.shown) == (video, shown)).then_some(())).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_phone_shows_what_comes_and_sends_what_the_fingers_do() {
        let mut host = home(0).await;
        let (visit, robot) = go(&host);
        let mut pc = arrival(&mut host).await;
        let hello = hear(&mut pc, "no hello", |act, _| match act? {
            ToHost::Hello(hello) => Some(hello),
            _ => None,
        });
        let hello = hello.await;
        assert_eq!((hello.name.as_str(), hello.hz, hello.tiles), ("phone", 120, false));

        show(&pc, 1, true).await;
        robot.until("video 1 Hevc true 1280x720 [7, 8, 9]").await;
        receipt(&mut pc, 1, 0).await;
        visit.shown(1);
        receipt(&mut pc, 1, 1).await;
        robot.until("1 fps").await;

        let act = |act: Option<ToHost>, _: Option<Quick>| act.filter(|a| !matches!(a, ToHost::Report(_)));
        visit.mouse(100, 200, 1, 0);
        let down = hear(&mut pc, "no click", act).await;
        assert!(matches!(down, ToHost::Button { button: 0, down: true, motion } if motion.at == (100, 200)), "{down:?}");
        visit.mouse(300, 200, 1, 0);
        let motion = hear(&mut pc, "no movement", |_, quick| match quick? {
            Quick::Motion(motion) if motion.at == (300, 200) => Some(motion),
            _ => None,
        });
        assert!(motion.await.seq > 1);
        visit.mouse(300, 200, 2, -120);
        let mut rest = vec![];
        for _ in 0..3 {
            rest.push(hear(&mut pc, "something is missing", act).await);
        }
        let [ToHost::Button { button: 0, down: false, .. }, ToHost::Button { button: 1, down: true, .. }, ToHost::Wheel { x: 0, y: -120, .. }] = rest[..] else { panic!("{rest:?}") };
        visit.act(ToHost::SwitchMonitor);
        assert_eq!(hear(&mut pc, "no order", act).await, ToHost::SwitchMonitor);

        pc.tx.send_datagram(encode(&Quick::Sound(encode_stereo_adpcm(&[500; 960]))));
        robot.until("sound 960").await;
        pc.tx.send(Lane::Control, &[&encode(&ToClient::Rumble { large: 9, small: 3 })]).await.unwrap();
        robot.until("rumble 9 3").await;
        pc.tx.send(Lane::Control, &[&encode(&ToClient::Trouble("locked".into()))]).await.unwrap();
        robot.until("status The PC cannot show its screen: locked").await;
        pc.tx.send(Lane::Control, &[&encode(&ToClient::Ignored(true))]).await.unwrap();
        robot.until("status Windows ignores").await;
        show(&pc, 2, false).await;
        robot.until("stats").await;
        assert!(!robot.heard.lock().unwrap().iter().any(|h| h.starts_with("status")), "gone with the next picture");
        pc.tx.send(Lane::Control, &[&encode(&ToClient::Ignored(false))]).await.unwrap();
        robot.until("status ").await;

        drop(visit);
        let gone = async { while pc.recv().await.is_some() {} };
        timeout(2000 * MS, gone).await.expect("the PC still waits for the phone");
        assert!(!robot.heard.lock().unwrap().iter().any(|h| h.contains("ended")), "the user knows that already");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_decoder_that_lost_its_place_gets_a_new_start() {
        let mut host = home(0).await;
        let (_visit, robot) = go(&host);
        let mut pc = arrival(&mut host).await;
        show_as(Codec::H264, &pc, 1, true).await;
        robot.until("video 1").await;
        robot.lost.store(true, Relaxed);
        for id in 2..6 {
            show_as(Codec::H264, &pc, id, false).await;
        }
        let refresh = |act: Option<ToHost>, _: Option<Quick>| matches!(act?, ToHost::Refresh).then_some(());
        hear(&mut pc, "nobody asked for a new start", refresh).await;
        // Nor may the PC wait until these are shown.
        receipt(&mut pc, 5, 5).await;
        assert!(timeout(300 * MS, hear(&mut pc, "", refresh)).await.is_err(), "asked twice");
        robot.broken.store(true, Relaxed);
        show_as(Codec::H264, &pc, 6, true).await;
        hear(&mut pc, "the new start failed and nobody asked for another", refresh).await;
        robot.broken.store(false, Relaxed);
        show_as(Codec::H264, &pc, 7, true).await;
        robot.until("video 7 H264 true 1280x720 [7, 8, 9] true").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_pc_hears_of_every_picture_even_if_the_decoder_forgets_the_numbers() {
        let mut host = home(0).await;
        let (visit, robot) = go(&host);
        let mut pc = arrival(&mut host).await;
        for id in 1..=6 {
            show(&pc, id, id == 1).await;
        }
        robot.until("video 6").await;
        let odd = |act: Option<ToHost>, _: Option<Quick>| match act? {
            ToHost::Report(line) if line.contains("instead of") => Some(line),
            _ => None,
        };
        visit.shown(0);
        assert_eq!(hear(&mut pc, "no word about it in the log", odd).await, "the decoder says picture 0 instead of 1");
        for (said, shown) in [(0, 2), (4, 4), (77, 5), (5, 6), (6, 6)] {
            visit.shown(said);
            receipt(&mut pc, 6, shown).await;
        }
        assert!(timeout(300 * MS, hear(&mut pc, "", odd)).await.is_err(), "once is enough");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_decoder_that_stops_after_the_first_picture_gets_the_other_format() {
        let mut host = home(0).await;
        let (visit, robot) = go(&host);
        let mut pc = arrival(&mut host).await;
        show(&pc, 1, true).await;
        robot.until("video 1").await;
        visit.shown(1);
        let other = |act: Option<ToHost>, _: Option<Quick>| act.filter(|a| matches!(a, ToHost::Settings(_) | ToHost::Refresh));
        // It may keep a few for as long as the screen stands still.
        for id in 2..=16 {
            show(&pc, id, false).await;
        }
        sleep(3200 * MS).await;
        show(&pc, 17, false).await;
        assert!(timeout(500 * MS, hear(&mut pc, "", other)).await.is_err(), "gave up too soon");
        show(&pc, 18, false).await;
        let ToHost::Settings(settings) = hear(&mut pc, "the phone waits forever", other).await else { panic!("the same again") };
        assert_eq!((settings.codec, settings.max_kbps), (Codec::H264, 30_000));
        // Nor may the PC wait for these.
        receipt(&mut pc, 18, 18).await;
        show_as(Codec::H264, &pc, 19, true).await;
        robot.until("video 19 H264 true").await;
        visit.shown(19);
        receipt(&mut pc, 19, 19).await;
        assert!(timeout(500 * MS, hear(&mut pc, "", other)).await.is_err(), "it works now");
        // After a hundred pictures it is not the format.
        show(&pc, 20, true).await;
        robot.until("video 20 Hevc true").await;
        robot.lost.store(true, Relaxed);
        show(&pc, 120, false).await;
        assert_eq!(hear(&mut pc, "no complaint", other).await, ToHost::Refresh);
        robot.broken.store(true, Relaxed);
        show(&pc, 121, true).await;
        assert!(matches!(hear(&mut pc, "no complaint", other).await, ToHost::Settings(s) if s.codec == Codec::H264));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn after_a_break_the_phone_goes_on_by_itself() {
        let mut host = home(0).await;
        let (visit, robot) = go(&host);
        let mut pc = arrival(&mut host).await;
        for id in 1..=30 {
            show(&pc, id, id == 1).await;
        }
        robot.until("video 30").await;
        visit.shown(30);
        receipt(&mut pc, 30, 30).await;
        let port = host.port();
        drop(pc);
        host.close().await;
        robot.until("status Connection lost").await;
        let mut host = home(port).await;
        let mut pc = arrival(&mut host).await;
        show(&pc, 1, true).await;
        robot.until("status ").await;
        robot.until("video 1 ").await;
        receipt(&mut pc, 1, 0).await;
        visit.shown(1);
        receipt(&mut pc, 1, 1).await;
        pc.tx.close("another device took over");
        robot.until("ended The connection to home ended: another device took over").await;
    }

    /// Plays the app in an emulator what the encoder of a real PC recorded, and listens to its
    /// fingers. `android/try_app.py` starts it and does the rest.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "waits for the app"]
    async fn a_pc_for_the_app() {
        const PATIENCE: Duration = Duration::from_secs(90);
        let secret = sign_in("try", &std::env::var("TRY_PASSWORD").unwrap()).unwrap();
        let mut host = Host::bind(Account::from_secret(&secret), &[1; 16], 0, Reach::Internet).await.unwrap();
        host.announce("Test PC").unwrap();
        let mut pc = timeout(5 * PATIENCE, host.accept()).await.expect("nobody came").unwrap();
        println!("\nthe phone is here");
        pc.tx.send(Lane::Control, &[&encode(&ToClient::Rumble { large: 200, small: 0 })]).await.unwrap();
        let (start, mut id) = (Instant::now(), 0);
        let pace = Arc::new(Mutex::new(Pace::new(30_000, 30 * MS, start)));
        for (codec, film) in [(Codec::H264, &include_bytes!("../films/h264")[..]), (Codec::Hevc, include_bytes!("../films/hevc"))] {
            let film: Vec<Vec<u8>> = decode(film).unwrap();
            let (tx, line, first) = (pc.tx.clone(), pace.clone(), id + 1);
            id += film.len() as u32;
            tokio::spawn(async move {
                for (id, picture) in (first..).zip(film) {
                    // Like a real one it waits for what the phone has shown.
                    while !line.lock().unwrap().picture_fits(Instant::now()) {
                        sleep(2 * MS).await;
                    }
                    line.lock().unwrap().sent(Cargo::Video, id, picture.len(), Instant::now());
                    let load = Load::Video { codec, key: id == first, width: 1280, height: 720, changed: vec![] };
                    let head = Head { id, scene: id, sent: start.elapsed().as_micros() as u32, age: 0, load };
                    tx.send(Lane::Video, &[&encode(&head), &picture]).await.unwrap();
                    tx.send_datagram(encode(&Quick::Sound(encode_stereo_adpcm(&[500; 960]))));
                    sleep(16 * MS).await;
                }
            });
            hear_for(PATIENCE, &mut pc, "the film never ended", |act, quick| {
                match act {
                    Some(ToHost::Report(line)) => println!("\nit says: {line}"),
                    Some(ToHost::Refresh | ToHost::Settings(_)) => panic!("the decoder failed"),
                    _ => {}
                }
                let Some(Quick::Got(got)) = quick else { return None };
                pace.lock().unwrap().arrived(got, None, Instant::now());
                (got.shown == id).then_some(())
            })
            .await;
            println!("\n{codec:?} is on the screen");
            if codec == Codec::H264 {
                let click = |act: Option<ToHost>, _: Option<Quick>| match act? {
                    ToHost::Button { button, down, motion } => Some((button, down, motion.at)),
                    _ => None,
                };
                for down in [true, false] {
                    assert_eq!(hear_for(PATIENCE, &mut pc, "no tap", click).await, (0, down, (32768, 32768)));
                }
            }
        }
        let mut keys = vec![];
        let typed = |act: Option<ToHost>, _: Option<Quick>| match act? {
            ToHost::Key(key) => {
                keys.extend(key.pressed.then_some(key.vk_code));
                (key.vk_code == 0x53 && !key.pressed).then_some(())
            }
            _ => None,
        };
        hear_for(PATIENCE, &mut pc, "nothing typed", typed).await;
        assert_eq!(keys, [0x49, 0x54, 0xDE, 0x53], "it's");
        println!("\nthe text is here");
        pc.tx.send(Lane::Control, &[&encode(&ToClient::Ignored(true))]).await.unwrap();
        timeout(PATIENCE, async { while pc.recv().await.is_some() {} }).await.expect("the phone never left");
    }

    #[test]
    fn a_pc_survives_the_way_through_the_app() {
        for near in [None, Some(([192, 168, 2, 7], 47960).into())] {
            let pc = Listed { id: [200; 16], name: "PC \"rumah\"".into(), online: true, near };
            assert_eq!(from_card(&card(&pc)), Some(pc));
        }
        assert_eq!(from_card(&json!("nonsense")), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn without_internet_the_known_pcs_stay_on_the_list() {
        let pc = Listed { id: [200; 16], name: "home".into(), online: true, near: Some(([192, 168, 2, 7], 47960).into()) };
        let account = Account::from_secret("mine");
        let found = look(account.clone(), Reach::ThisNetwork, &json!([card(&pc)]).to_string()).await;
        assert_eq!(found["code"], account.code());
        assert_eq!(found["pcs"], json!([card(&Listed { online: false, near: None, ..pc })]));
        assert!(found["trouble"].as_str().unwrap().contains("online?"), "{found}");
    }

    #[test]
    fn another_login_is_another_account() {
        let codes = ["mine", "mine", "other", "mine"].map(|secret| account(secret).code());
        let real = ["mine", "other"].map(|secret| Account::from_secret(secret).code());
        assert_eq!(codes, [&real[0], &real[0], &real[1], &real[0]].map(String::clone));
    }

    #[test]
    fn the_log_keeps_the_newest_lines() {
        let mut log = Log::default();
        (0..300).for_each(|line| log.write_all(format!("line {line}\n").as_bytes()).unwrap());
        assert!(log.text().starts_with("line 100\n") && log.text().ends_with("line 299\n"));
    }
}
