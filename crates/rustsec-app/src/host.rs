//! Shares this PC with the user's other devices, one at a time.

use crate::clip::{self, Board};
use crate::feed::{Control, Feed, Wish};
use crate::sound;
use anyhow::Result;
use rustsec_capture::display::Resized;
use rustsec_capture::dxgi::{Capturer, Screen};
use rustsec_capture::input::Injector;
use rustsec_capture::room::Room;
use rustsec_net::link::{Event, Host, Lane, Link, LinkTx};
use rustsec_net::pace::Pace;
use rustsec_protocol::wire::*;
use std::future::Future;
use std::pin::pin;
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::time::MissedTickBehavior;
use windows::Win32::Foundation::RECT;
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorInfo, GetSystemMetrics, CURSORINFO, SM_MOUSEPRESENT};

/// Opens a monitor, in the best size for the viewer's screen, and tells where it is.
type Open<S> = Box<dyn FnMut(&Wish) -> Result<(S, RECT)> + Send>;
/// Where the pointer is, if it can be seen.
type Pointer = Box<dyn Fn() -> Option<(i32, i32)> + Send>;

/// The PC that is being shared. Tests share a painted one.
pub struct Pc<S> {
    pub screen: Open<S>,
    pub injector: Injector,
    pub pointer: Pointer,
    pub board: Option<Box<dyn Board + Send>>,
    pub sound: bool,
    pub room: Option<Room>,
}

pub fn this_pc() -> Pc<Capturer> {
    let mut size = Resized::default();
    let mut injector = Injector::default();
    // Wakes a sleeping monitor.
    for x in [1, -1] {
        injector.mouse_move(Move::By(x, 0));
    }
    Pc {
        screen: Box::new(move |wish| {
            let screen = Capturer::new(wish.monitor, |name| size.resize(name, wish.settings.size, wish.hz))?;
            let place = screen.place;
            Ok((screen, place))
        }),
        injector,
        pointer: Box::new(|| unsafe {
            let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
            // Without a mouse Windows never shows a pointer, and that is no game's doing.
            let seen = GetCursorInfo(&mut info).is_err() || info.flags.0 != 0 || GetSystemMetrics(SM_MOUSEPRESENT) == 0;
            seen.then_some((info.ptScreenPos.x, info.ptScreenPos.y))
        }),
        board: Some(Box::new(clip::ThisPc)),
        sound: true,
        room: Some(Room::keep()),
    }
}

/// Lets one device after the other watch and use this PC, until `stop`. `say` hears what is going on.
pub async fn share<S: Screen + 'static>(mut host: Host, pc: impl Fn() -> Pc<S>, say: impl Fn(String), stop: impl Future) {
    let mut stop = pin!(stop);
    let idle = || say("Ready for your other devices".into());
    let mut session: Option<Session> = None;
    let turn = Arc::new(Mutex::new(()));
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    idle();
    loop {
        tokio::select! {
            _ = &mut stop => break,
            link = host.accept() => {
                let Some(link) = link else { break };
                // After a broken connection the old session may not know yet that it is over.
                if let Some(old) = session.replace(Session { link, on: None }) {
                    old.link.tx.close("another device took over");
                }
            }
            event = async { session.as_mut().expect("there is one").link.recv().await }, if session.is_some() => {
                let Some(now) = session.as_mut() else { continue };
                match (event, &mut now.on) {
                    (None, _) => {
                        tracing::info!("the viewer is gone: {:?}", now.link.tx.end());
                        session = None;
                        idle();
                    }
                    (Some(Event::Message(Lane::Control, m)), None) => if let Some(ToHost::Hello(hello)) = decode(&m) {
                        tracing::info!("watched over {:?} by {hello:?}", now.link.tx.path());
                        say(format!("{} is connected", hello.name));
                        now.on = Some(On::new(&now.link, hello, pc(), turn.clone()));
                    },
                    (Some(event), Some(on)) => on.take(event, &host),
                    _ => {}
                }
            }
            _ = tick.tick(), if session.is_some() => {
                let Some(Session { link, on: Some(on) }) = session.as_mut() else { continue };
                for news in on.look() {
                    let _ = link.tx.send(Lane::Control, &[&encode(&news)]).await;
                }
            }
        }
    }
    // Hangs up properly. Otherwise the viewer would wait ten seconds for a PC that is gone.
    drop(session);
    host.close().await;
    // Rustsec may quit after this, but not before the monitor has its own size back.
    let _ = tokio::task::spawn_blocking(move || drop(turn.lock())).await;
}

struct Session {
    link: Link,
    /// From the moment the viewer has introduced itself.
    on: Option<On>,
}

struct On {
    control: Arc<Control>,
    injector: Arc<Mutex<Injector>>,
    copies: mpsc::Sender<Vec<u8>>,
    /// The last sign of life. A viewer sends receipts all the time.
    heard: Instant,
    pointer: Pointer,
    room: Option<Room>,
    tracker: MotionTracker,
    /// Since when the viewer moves a mouse that cannot be seen here.
    unseen: Option<Instant>,
    /// The pointer was pushed, so it may not be exactly where the viewer thinks.
    pushed: bool,
    /// What the viewer was told last. At first it hears everything: it may still think of the last session.
    cursor: Option<Cursor>,
    rumble: (u8, u8),
    /// The viewer clicked or typed since the last look.
    pressed: bool,
    /// The viewer was told that Windows ignores that.
    ignored: bool,
}

impl Drop for On {
    fn drop(&mut self) {
        // Ends the threads. They take a moment, so the keys are let go of right here.
        *self.control.wish.lock().unwrap() = None;
        self.injector.lock().unwrap().release();
    }
}

impl On {
    fn new<S: Screen + 'static>(link: &Link, hello: Hello, pc: Pc<S>, turn: Arc<Mutex<()>>) -> Self {
        let Hello { settings, tiles, hz, .. } = hello;
        let trip = link.tx.path().map_or(Duration::from_millis(100), |p| p.rtt);
        let control = Arc::new(Control {
            pace: Mutex::new(Pace::new(settings.max_kbps, trip, Instant::now())),
            wish: Mutex::new(Some(Wish { settings, hz: hz.clamp(10, 360), tiles, monitor: 0, round: 0 })),
        });
        let injector = Arc::new(Mutex::new(pc.injector));
        let (copies, arrivals) = mpsc::channel();
        let (to, input, by) = (sender(&link.tx), injector.clone(), control.clone());
        spawn("screen", move || show(&turn, pc.screen, &by, &input, to));
        if pc.sound {
            let (tx, control) = (link.tx.clone(), control.clone());
            spawn("sound", move || {
                let wanted = || control.wish.lock().unwrap().as_ref().map(|w| w.settings.sound);
                sound::listen(wanted, |piece| tx.send_datagram(encode(&Quick::Sound(piece))));
            });
        }
        if let Some(board) = pc.board {
            let (to, control) = (sender(&link.tx), control.clone());
            spawn("clipboard", move || {
                let on = || control.wish.lock().unwrap().as_ref().is_some_and(|w| w.settings.clipboard);
                clip::share(board, false, arrivals, on, |copy| _ = to(Lane::Clipboard, &[copy]));
            });
        }
        Self { control, injector, copies, heard: Instant::now(), pointer: pc.pointer, room: pc.room, tracker: MotionTracker::default(), unseen: None, pushed: false, cursor: None, rumble: (0, 0), pressed: false, ignored: false }
    }

    fn take(&mut self, event: Event, host: &Host) {
        self.heard = Instant::now();
        match event {
            Event::Datagram(data) => match decode(&data) {
                Some(Quick::Motion(motion)) => self.moved(motion),
                Some(Quick::Got(got)) => {
                    let mut pace = self.control.pace.lock().unwrap();
                    pace.arrived(got, host.packets(), Instant::now());
                    host.pace(&pace);
                }
                _ => {}
            },
            Event::Message(Lane::Clipboard, copy) => _ = self.copies.send(copy),
            Event::Message(Lane::Control, message) => match decode(&message) {
                Some(ToHost::Settings(settings)) => self.wish(|w| w.settings = settings),
                Some(ToHost::SwitchMonitor) => self.wish(|w| w.monitor += 1),
                Some(ToHost::Refresh) => self.wish(|w| w.round += 1),
                Some(ToHost::Key(key)) => {
                    self.pressed = true;
                    self.injector.lock().unwrap().key(key);
                }
                Some(ToHost::Button { button, down, motion }) => self.click(motion, |pc| pc.button(button, down)),
                Some(ToHost::Wheel { x, y, motion }) => self.click(motion, |pc| pc.wheel(x, y)),
                Some(ToHost::Gamepad(state)) => {
                    let _ = self.injector.lock().unwrap().gamepad(&state).inspect_err(|e| tracing::warn!("no gamepad for the games here: {e:#}"));
                }
                Some(ToHost::Report(line)) => {
                    let line: String = line.chars().filter(|c| !c.is_control()).take(300).collect();
                    let pace = self.control.pace.lock().unwrap();
                    let (full, longer) = pace.doubts;
                    let wait = self.room.as_ref().map_or(0, Room::waiting);
                    let (kbps, keeps) = (pace.target_kbps(), pace.keeps);
                    tracing::info!("the viewer sees: {line} | line {kbps} kbps, {full}x full, {longer}x only a longer way, its decoder keeps {keeps}, {wait} heavy programs wait");
                }
                Some(ToHost::Hello(_)) | None => {}
            },
            Event::Message(..) => {}
        }
    }

    fn wish(&self, change: impl FnOnce(&mut Wish)) {
        self.control.wish.lock().unwrap().as_mut().map(change);
    }

    fn moved(&mut self, motion: Motion) {
        let Some(step) = self.tracker.moved(motion) else { return };
        let hidden = (self.pointer)().is_none();
        if hidden {
            self.unseen.get_or_insert_with(Instant::now);
        }
        let mut pc = self.injector.lock().unwrap();
        match step {
            Move::To(x, y) if hidden => {
                pc.push(x, y);
                self.pushed = true;
            }
            step => {
                pc.mouse_move(step);
                self.pushed = false;
            }
        }
    }

    fn click(&mut self, motion: Motion, act: impl FnOnce(&mut Injector)) {
        self.pressed = true;
        let (mut before, after) = self.tracker.clicked(motion);
        if !motion.grabbed && std::mem::take(&mut self.pushed) {
            before = Some(Move::To(motion.at.0, motion.at.1));
        }
        let mut pc = self.injector.lock().unwrap();
        before.into_iter().for_each(|step| pc.mouse_move(step));
        act(&mut pc);
        after.into_iter().for_each(|step| pc.mouse_move(step));
    }

    /// What the viewer has to know about the pointer, the gamepad and its clicks.
    fn look(&mut self) -> Vec<ToClient> {
        let mut news = vec![];
        let at = (self.pointer)();
        if at.is_some() {
            self.unseen = None;
        }
        // Films and text fields hide the pointer too, but show it again as soon as the mouse moves.
        let grabbed = self.unseen.is_some_and(|since| since.elapsed() > Duration::from_millis(50));
        let mut pc = self.injector.lock().unwrap();
        if self.heard.elapsed() > Duration::from_secs(1) {
            // The line is dead. If it comes back, a key that is still down repeats and is pressed again.
            pc.release();
        }
        let cursor = Cursor { visible: at.is_some(), grabbed, at: at.map_or((0, 0), |at| pc.at(at)) };
        if self.cursor.is_none_or(|c| (c.visible, c.grabbed) != (cursor.visible, cursor.grabbed)) {
            self.cursor = Some(cursor);
            news.push(ToClient::Cursor(cursor));
        }
        let (large, small) = pc.rumble();
        if std::mem::replace(&mut self.rumble, (large, small)) != (large, small) {
            news.push(ToClient::Rumble { large, small });
        }
        let ignored = (std::mem::take(&mut self.pressed) || self.ignored) && pc.ignored();
        if std::mem::replace(&mut self.ignored, ignored) != ignored {
            tracing::info!("Windows ignores what the viewer does: {ignored}");
            news.push(ToClient::Ignored(ignored));
        }
        news
    }
}

pub fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    thread::Builder::new().name(name.into()).spawn(work).expect("Windows has room for a thread");
}

/// Sends from a thread that may wait.
pub fn sender(tx: &Arc<LinkTx>) -> impl Fn(Lane, &[&[u8]]) -> Result<()> + Clone + Send + 'static {
    let (tx, runtime) = (tx.clone(), Handle::current());
    move |lane, parts| runtime.block_on(tx.send(lane, parts))
}

/// Keeps the picture coming until the viewer is gone.
fn show<S: Screen>(
    turn: &Mutex<()>,
    open: Open<S>,
    control: &Arc<Control>,
    injector: &Mutex<Injector>,
    send: impl Fn(Lane, &[&[u8]]) -> Result<()> + Clone + Send + 'static,
) {
    // The last session must have put its monitor back, or it would undo the size of this one.
    let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    // As a parameter it would end, and put the monitor back, only after the turn is over.
    let mut open = open;
    // Nobody may touch this PC for hours. This ends with the thread.
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) };
    let mut feed = Feed::new(control.clone(), Box::new(send.clone()));
    let mut dark: Option<Instant> = None;
    loop {
        let Some(wish) = control.wish.lock().unwrap().clone() else { return };
        let begun = Instant::now();
        let shown = open(&wish).and_then(|(mut screen, place)| {
            injector.lock().unwrap().set_screen(place);
            feed.share(&mut screen)
        });
        let Err(e) = shown else { continue };
        tracing::info!("the screen has to be opened again: {e:#}");
        if begun.elapsed() > Duration::from_secs(1) {
            dark = None;
        }
        // Changing the resolution or starting a game takes the screen away for a moment.
        if dark.get_or_insert(begun).elapsed() > Duration::from_millis(1500) {
            dark = None;
            let _ = send(Lane::Control, &[&encode(&ToClient::Trouble(format!("{e:#}")))]);
        }
        thread::sleep(Duration::from_millis(60));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::clip::tests::{text, Paper};
    use crate::clip::Copies;
    use crate::painted::{Painted, Picture};
    use rustsec_net::link::{Client, Reach};
    use rustsec_protocol::account::{Account, DeviceId};
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::oneshot;
    use tokio::time::timeout;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    pub const PC: DeviceId = [9; 16];

    /// A PC that nobody can see or touch. It writes down what happens to it.
    #[derive(Clone, Default)]
    pub struct Quiet {
        pub log: Arc<Mutex<Vec<String>>>,
        pub pointer: Arc<Mutex<Option<(i32, i32)>>>,
        pub dark: Arc<AtomicBool>,
        /// Whether the Task Manager is in front, if it is open. It leaves the right edge free.
        pub manager: Arc<Mutex<Option<bool>>>,
        pub board: Paper,
        pub status: Arc<Mutex<String>>,
        sharing: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    }

    struct Guard(Quiet);

    impl Drop for Guard {
        fn drop(&mut self) {
            // Monitors are slow.
            thread::sleep(Duration::from_millis(60));
            self.0.write("put back");
        }
    }

    pub fn describe(input: INPUT) -> String {
        unsafe {
            if input.r#type == INPUT_KEYBOARD {
                let key = input.Anonymous.ki;
                return format!("key {} {}", key.wScan, if key.dwFlags.contains(KEYEVENTF_KEYUP) { "up" } else { "down" });
            }
            let mouse = input.Anonymous.mi;
            match mouse.dwFlags {
                MOUSEEVENTF_MOVE => format!("by {},{}", mouse.dx, mouse.dy),
                MOUSEEVENTF_LEFTDOWN => "left down".into(),
                MOUSEEVENTF_LEFTUP => "left up".into(),
                MOUSEEVENTF_WHEEL => format!("wheel {}", mouse.mouseData as i32),
                f if f.contains(MOUSEEVENTF_ABSOLUTE) => {
                    let along = |at: i32, from, size| GetSystemMetrics(from) + (i64::from(at) * i64::from(GetSystemMetrics(size)) / 65536) as i32;
                    let x = along(mouse.dx, SM_XVIRTUALSCREEN, SM_CXVIRTUALSCREEN);
                    format!("to {x},{}", along(mouse.dy, SM_YVIRTUALSCREEN, SM_CYVIRTUALSCREEN))
                }
                other => format!("{other:?}"),
            }
        }
    }

    impl Quiet {
        fn write(&self, line: &str) {
            self.log.lock().unwrap().push(line.into());
        }

        pub fn pc(&self) -> Pc<Painted> {
            let mut injector = Injector::new({
                let pc = self.clone();
                Box::new(move |input| pc.write(&describe(input)))
            });
            let (manager, other) = (self.manager.clone(), self.manager.clone());
            injector.deaf = Box::new(move |place| manager.lock().unwrap().is_some_and(|front| place.map_or(front, |at| at.0 < 600)));
            injector.raise = Box::new(move |_| *other.lock().unwrap() = Some(false));
            let pointer = self.pointer.clone();
            let guard = Guard(self.clone());
            // Dropping the last one would switch the screen off.
            let mut _switch = None;
            Pc {
                screen: Box::new(move |wish| {
                    let pc = &guard.0;
                    pc.write(&format!("monitor {} for {:?}", wish.monitor, wish.settings.size));
                    anyhow::ensure!(!pc.dark.load(Ordering::Relaxed), "it is locked");
                    let (screen, show) = Painted::new(&Picture::desktop(640, 360));
                    _switch = Some(show);
                    Ok((screen, RECT { left: 0, top: 0, right: 640, bottom: 360 }))
                }),
                injector,
                pointer: Box::new(move || *pointer.lock().unwrap()),
                board: Some(Box::new(self.board.clone())),
                sound: false,
                room: None,
            }
        }

        pub async fn share_at(port: u16) -> (Self, SocketAddr) {
            let new = Self::default();
            *new.pointer.lock().unwrap() = Some((5, 5));
            let host = Host::bind(Account::from_secret("mine"), &PC, port, Reach::ThisNetwork).await.unwrap();
            let near = ([127, 0, 0, 1], host.port()).into();
            let (pc, status, (stop, stopped)) = (new.clone(), new.status.clone(), oneshot::channel());
            *new.sharing.lock().unwrap() = Some(stop);
            tokio::spawn(async move {
                share(host, || pc.pc(), move |text| *status.lock().unwrap() = text, stopped).await;
                pc.write("closed");
            });
            (new, near)
        }

        pub fn stop(&self) {
            self.sharing.lock().unwrap().take();
        }

        /// What happened since the last call, once this has happened.
        pub async fn until(&self, last: &str) -> Vec<String> {
            for _ in 0..500 {
                let mut log = self.log.lock().unwrap();
                if let Some(at) = log.iter().position(|l| l == last) {
                    return log.drain(..=at).collect();
                }
                drop(log);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("no \"{last}\" but {:?}", self.log.lock().unwrap());
        }
    }

    struct Laptop {
        link: Link,
        got: Got,
        seq: u32,
        _client: Client,
    }

    impl Laptop {
        async fn connect(near: SocketAddr, name: &str) -> Self {
            let client = Client::new(Account::from_secret("mine"), Reach::ThisNetwork).await.unwrap();
            let link = client.connect(&PC, &[near]).await.unwrap();
            let new = Self { link, got: Got::default(), seq: 0, _client: client };
            let size = Some((1366, 768));
            let settings = Settings { codec: Codec::H264, max_kbps: 20_000, size, smooth_first: false, lock_bitrate: false, sound: true, clipboard: true };
            new.say(&ToHost::Hello(Hello { name: name.into(), hz: 60, tiles: true, settings })).await;
            new
        }

        async fn say(&self, what: &ToHost) {
            self.link.tx.send(Lane::Control, &[&encode(what)]).await.unwrap();
        }

        fn motion(&mut self, grabbed: bool, at: (u16, u16), total: (i32, i32)) -> Motion {
            self.seq += 1;
            Motion { seq: self.seq, grabbed, at, total }
        }

        fn moves(&mut self, grabbed: bool, at: (u16, u16), total: (i32, i32)) {
            let motion = self.motion(grabbed, at, total);
            self.link.tx.send_datagram(encode(&Quick::Motion(motion)));
        }

        /// Watches, and confirms what arrives like a real viewer, until this one comes along.
        async fn until<T>(&mut self, what: &str, mut wanted: impl FnMut(Lane, &[u8]) -> Option<T>) -> T {
            let watching = async {
                loop {
                    let Event::Message(lane, message) = self.link.recv().await.expect("the PC hung up") else { continue };
                    if let Some((head, _)) = split::<Head>(&message).filter(|_| matches!(lane, Lane::Video | Lane::Tiles)) {
                        if lane == Lane::Video { self.got.video = head.id } else { self.got.tiles = head.id }
                        self.got.shown = self.got.video;
                        self.link.tx.send_datagram(encode(&Quick::Got(self.got)));
                    }
                    if let Some(found) = wanted(lane, &message) {
                        return found;
                    }
                }
            };
            timeout(Duration::from_secs(5), watching).await.expect(what)
        }

        async fn picture(&mut self) -> (u16, u16) {
            self.until("no picture", |_, m| match split::<Head>(m)?.0.load {
                Load::Video { width, height, .. } => Some((width, height)),
                _ => None,
            }).await
        }

        async fn told<T>(&mut self, what: &str, wanted: impl Fn(ToClient) -> Option<T>) -> T {
            self.until(what, |lane, m| (lane == Lane::Control).then(|| wanted(decode(m)?)).flatten()).await
        }
    }

    fn key(scan_code: u16, pressed: bool) -> ToHost {
        ToHost::Key(InputKeyEvent { vk_code: 65, scan_code, pressed, extended: false })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_screen_goes_out_and_mouse_and_keys_come_in() {
        let (pc, near) = Quiet::share_at(0).await;
        pc.board.write(&text("already there"));
        let mut laptop = Laptop::connect(near, "laptop").await;
        assert_eq!(laptop.picture().await, (640, 360));
        laptop.until("no exact tiles", |lane, _| (lane == Lane::Tiles).then_some(())).await;
        assert_eq!(pc.until("monitor 0 for Some((1366, 768))").await.len(), 1);
        assert!(pc.status.lock().unwrap().contains("laptop"));

        laptop.moves(false, (32768, 32768), (0, 0));
        pc.until("to 320,180").await;
        let motion = laptop.motion(false, (6554, 0), (0, 0));
        laptop.say(&ToHost::Button { button: 0, down: true, motion }).await;
        laptop.say(&ToHost::Wheel { x: 0, y: -120, motion }).await;
        laptop.say(&key(30, true)).await;
        assert_eq!(pc.until("key 30 down").await, ["to 64,0", "left down", "wheel -120", "key 30 down"]);

        let here = Paper::default();
        here.write(&text("from the laptop"));
        let copy = Copies::new(Box::new(here), true).copied().unwrap();
        laptop.link.tx.send(Lane::Clipboard, &[&copy]).await.unwrap();
        while pc.board.read() != Some(text("from the laptop")) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        pc.board.write(&text("from the PC"));
        let copy = laptop.until("no clipboard", |lane, m| (lane == Lane::Clipboard).then(|| m.to_vec())).await;
        let (there, now) = (Paper::default(), false);
        Copies::new(Box::new(there.clone()), now).arrived(&copy);
        assert_eq!(there.read(), Some(text("from the PC")), "the old clipboard must not be sent");

        // The laptop hangs up with a key and a button held down.
        let Laptop { link, _client, .. } = laptop;
        drop(link);
        let mut end = pc.until("put back").await;
        end.retain(|l| l != "put back");
        end.extend(std::mem::take(&mut *pc.log.lock().unwrap()));
        end.sort();
        assert_eq!(end, ["key 30 up", "left up"]);
        assert!(!pc.status.lock().unwrap().contains("laptop"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pc_that_stops_sharing_says_so() {
        let (pc, near) = Quiet::share_at(0).await;
        let mut laptop = Laptop::connect(near, "laptop").await;
        laptop.picture().await;
        pc.stop();
        let end = async { while laptop.link.recv().await.is_some() {} };
        timeout(Duration::from_secs(2), end).await.expect("the laptop was left waiting");
        assert_eq!(laptop.link.tx.goodbye(), None, "it may come back at any time");
        let last = pc.until("closed").await;
        assert!(last.contains(&"put back".into()), "Rustsec would quit before the monitor has its size back: {last:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_dead_line_leaves_no_key_pressed() {
        let (pc, near) = Quiet::share_at(0).await;
        let mut laptop = Laptop::connect(near, "laptop").await;
        laptop.picture().await;
        laptop.say(&key(17, true)).await;
        pc.until("key 17 down").await;
        // Nothing more comes from the laptop, but it has not hung up either.
        let silent = Instant::now();
        pc.until("key 17 up").await;
        assert!((900..2500).contains(&silent.elapsed().as_millis()), "{:?}", silent.elapsed());
        // The line is back, and the key was held all the time: keyboards repeat it.
        laptop.say(&key(17, true)).await;
        pc.until("key 17 down").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_newest_device_takes_over() {
        let (pc, near) = Quiet::share_at(0).await;
        let mut laptop = Laptop::connect(near, "laptop").await;
        laptop.picture().await;
        let mut phone = Laptop::connect(near, "phone").await;
        while laptop.link.recv().await.is_some() {}
        assert_eq!(laptop.link.tx.goodbye().as_deref(), Some("another device took over"));
        phone.picture().await;
        assert!(pc.status.lock().unwrap().contains("phone"));
        let first = pc.until("put back").await;
        assert_eq!(first.len(), 2, "the second opened the screen before the first put it back: {first:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_game_that_hides_the_pointer_gets_the_mouse() {
        let (pc, near) = Quiet::share_at(0).await;
        let mut laptop = Laptop::connect(near, "laptop").await;
        laptop.picture().await;
        laptop.moves(false, (32768, 32768), (0, 0));
        pc.until("to 320,180").await;
        *pc.pointer.lock().unwrap() = None;
        let cursor = |c| if let ToClient::Cursor(c) = c { Some(c) } else { None };
        let hidden = laptop.told("not hidden", cursor).await;
        assert!(!hidden.visible && !hidden.grabbed, "a film hides it too");
        // Until the laptop knows, positions become movement: a jump would spin the player around.
        laptop.moves(false, (32768 + 1024, 32768), (0, 0));
        pc.until("by 10,0").await;
        let grabbed = laptop.told("not grabbed", cursor).await;
        assert!(!grabbed.visible && grabbed.grabbed);
        laptop.moves(true, (0, 0), (0, 0));
        laptop.moves(true, (0, 0), (-7, 3));
        pc.until("by -7,3").await;
        // The game opens its menu.
        *pc.pointer.lock().unwrap() = Some((64, 36));
        let back = laptop.told("not released", cursor).await;
        assert!(back.visible && !back.grabbed && back.at.0.abs_diff(6554) < 60 && back.at.1.abs_diff(6554) < 100, "{back:?}");

        // Typing hides the pointer as well. A tap somewhere else still has to hit the right place.
        *pc.pointer.lock().unwrap() = None;
        laptop.moves(false, (0, 0), (-7, 3));
        let motion = laptop.motion(false, (32768, 0), (-7, 3));
        laptop.say(&ToHost::Button { button: 0, down: true, motion }).await;
        let tap = pc.until("left down").await;
        assert_eq!(tap[tap.len() - 2], "to 320,0", "{tap:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_viewer_learns_why_there_is_no_picture() {
        let (pc, near) = Quiet::share_at(0).await;
        pc.dark.store(true, Ordering::Relaxed);
        let mut laptop = Laptop::connect(near, "laptop").await;
        let why = laptop.told("nothing was said", |t| if let ToClient::Trouble(why) = t { Some(why) } else { None }).await;
        assert!(why.contains("locked"), "{why}");
        pc.dark.store(false, Ordering::Relaxed);
        laptop.picture().await;
        laptop.say(&ToHost::SwitchMonitor).await;
        laptop.picture().await;
        pc.until("monitor 1 for Some((1366, 768))").await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_viewer_learns_that_windows_ignores_its_clicks() {
        let (pc, near) = Quiet::share_at(0).await;
        let mut laptop = Laptop::connect(near, "laptop").await;
        laptop.picture().await;
        let ignored = |t| if let ToClient::Ignored(on) = t { Some(on) } else { None };
        let motion = laptop.motion(false, (0, 0), (0, 0));
        let click = ToHost::Button { button: 0, down: true, motion };
        for what in [click, key(30, true), ToHost::Wheel { x: 0, y: 120, motion }] {
            *pc.manager.lock().unwrap() = Some(true);
            let quiet = timeout(Duration::from_millis(200), laptop.told("", ignored)).await;
            assert!(quiet.is_err(), "it is no problem for somebody who only watches: {quiet:?}");
            laptop.say(&what).await;
            assert!(laptop.told("the viewer believes that everything hangs", ignored).await);
            *pc.manager.lock().unwrap() = None;
            assert!(!laptop.told("it stays on the screen", ignored).await);
        }
        // There is a way out, without anybody at the PC.
        *pc.manager.lock().unwrap() = Some(true);
        laptop.say(&key(30, true)).await;
        assert!(laptop.told("nothing was said", ignored).await);
        for (x, on_it) in [(65535, false), (0, true), (65535, false)] {
            let motion = laptop.motion(false, (x, 0), (0, 0));
            laptop.say(&ToHost::Button { button: 0, down: true, motion }).await;
            assert_eq!(laptop.told("nothing changed after this click", ignored).await, on_it);
        }
    }
}
