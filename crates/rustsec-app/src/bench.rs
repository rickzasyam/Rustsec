//! Measurements and trials on this PC, one at a time and only when asked for:
//! `cargo test --release -p rustsec-app the_real_screen -- --ignored --nocapture`

use crate::client::watch;
use crate::clip::tests::Paper;
use crate::host::tests::describe;
use crate::host::{share, this_pc, Pc};
use crate::painted::{Painted, Picture};
use crate::saved::{Prefs, Size};
use crate::viewer::tests::Hidden;
use crate::viewer::{Order, Shared};
use anyhow::Result;
use rustsec_capture::dxgi::{Capturer, News, Screen};
use rustsec_capture::gpu::{compile, Gpu};
use rustsec_capture::input::Injector;
use rustsec_capture::scene::Grid;
use rustsec_capture::tiles::Tiles;
use rustsec_net::find::Listed;
use rustsec_net::link::{Client, Host, Reach};
use rustsec_protocol::account::Account;
use rustsec_protocol::wire::{InputKeyEvent, Move};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio::time::sleep;
use windows::core::{s, w, Interface};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{Common::*, *};
use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F24};
use windows::Win32::UI::WindowsAndMessaging::*;

fn setting(name: &str, usual: u32) -> u32 {
    std::env::var(name).map_or(usual, |s| s.parse().unwrap())
}

fn time() -> Duration {
    Duration::from_secs(setting("BENCH_SECONDS", 10).into())
}

/// Shares a PC and visits it from this one. The window stays hidden unless it is `seen`.
async fn visit<S: Screen + 'static>(pc: impl Fn() -> Pc<S> + Send + 'static, seen: bool, prefs: Prefs) -> (isize, Arc<Shared>, JoinHandle<Result<()>>) {
    rustsec_capture::be_quick();
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).unwrap() };
    let (id, login) = ([9; 16], || Account::from_secret("mine"));
    let host = Host::bind(login(), &id, 0, Reach::ThisNetwork).await.unwrap();
    let near = Some(([127, 0, 0, 1], host.port()).into());
    tokio::spawn(share(host, pc, |text| println!("{text}"), std::future::pending::<()>()));
    let Hidden { viewer, hands } = Hidden::new();
    viewer.shared.saved.lock().unwrap().prefs = prefs;
    let (window, shared) = (viewer.window, viewer.shared.clone());
    // As in the app it outlives the visit, or it could not say goodbye.
    let client: &Client = Box::leak(Box::new(Client::new(login(), Reach::ThisNetwork).await.unwrap()));
    let watching = tokio::spawn(async move {
        let pc = Listed { id, name: "here".into(), online: true, near };
        let link = client.connect(&pc.id, pc.near.as_slice()).await?;
        if seen {
            viewer.tell(Order::Show);
        }
        watch(client, &pc, link, &viewer, hands, || Box::new(Paper::default())).await
    });
    (window, shared, watching)
}

async fn until(what: &str, ready: impl Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(5), "{what}");
        sleep(Duration::from_millis(5)).await;
    }
}

/// Puts the window in front of all others, once it covers the screen: doing that costs it its place.
async fn in_front(window: isize) {
    let window = HWND(window as _);
    let covers = || unsafe {
        let mut at = RECT::default();
        GetWindowRect(window, &mut at).unwrap();
        IsWindowVisible(window).as_bool() && (at.right, at.bottom) == (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
    };
    until("the window does not cover the screen", covers).await;
    unsafe { SetWindowPos(window, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap() };
}

/// Host and viewer are both real, only the window is hidden. Nothing is touched or played.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "looks at the real screen"]
async fn the_real_screen_from_end_to_end() {
    let pc = || Pc {
        screen: Box::new(|wish| {
            let screen = Capturer::new(wish.monitor, |_| false)?;
            let place = screen.place;
            Ok((screen, place))
        }),
        injector: Injector::new(Box::new(|_| {})),
        pointer: Box::new(|| Some((0, 0))),
        board: None,
        sound: false,
        room: None,
    };
    let (_, shared, _watching) = visit(pc, false, Prefs::default()).await;
    for _ in 0..time().as_secs() {
        sleep(Duration::from_secs(1)).await;
        println!("{:?} {} {}", shared.picture.lock().unwrap(), shared.stats.lock().unwrap(), shared.status.lock().unwrap());
    }
}

fn pointer() -> (i32, i32) {
    let mut at = POINT::default();
    unsafe { GetCursorPos(&mut at).unwrap() };
    (at.x, at.y)
}

/// The PC's side as at home: its monitor takes the size of a laptop, the mouse moves and a key goes down.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "changes the size of the desktop and moves the mouse for a moment"]
async fn this_pc_in_use() {
    let mode = || unsafe {
        let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut mode).unwrap();
        (mode.dmPelsWidth, mode.dmPelsHeight, mode.dmDisplayFrequency)
    };
    let (before, start) = (mode(), Instant::now());
    // Without sound, or the speakers would hear themselves.
    let prefs = Prefs { size: Size::Fixed(1920, 1080), sound: false, ..Default::default() };
    let (window, shared, watching) = visit(this_pc, false, prefs).await;
    until("no picture", || *shared.picture.lock().unwrap() == (1920, 1080)).await;
    println!("from {before:?} to {:?}, first picture after {:?}", mode(), start.elapsed());
    assert_eq!((mode().0, mode().1), (1920, 1080));

    let send = |message, w, l| unsafe { PostMessageW(HWND(window as _), message, WPARAM(w), LPARAM(l)).unwrap() };
    let was = pointer();
    for (l, there) in [(5000 | 5000 << 16, (1919, 1079)), (0, (0, 0))] {
        send(WM_MOUSEMOVE, 0, l);
        until("the mouse did not move", || pointer() == there).await;
    }
    // No program does anything with this key.
    let down = || unsafe { GetAsyncKeyState(VK_F24.0.into()) } < 0;
    send(WM_KEYDOWN, VK_F24.0.into(), 1 | 0x76 << 16);
    until("the key did not go down", down).await;
    sleep(Duration::from_secs(2)).await;
    println!("{}", shared.stats.lock().unwrap());
    send(WM_CLOSE, 0, 0);
    watching.await.unwrap().unwrap();
    until("the monitor kept the size of the laptop", || mode() == before).await;
    until("the key stayed down", || !down()).await;
    unsafe { SetCursorPos(was.0, was.1).unwrap() };
}

/// Shares a painted PC over the internet under a login made up for this, so that the phone app can be
/// tried from another network without showing this screen or touching the mouse.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "waits for the phone app"]
async fn a_painted_pc_for_the_phone() {
    rustsec_capture::be_quick();
    let _ = tracing_subscriber::fmt().with_env_filter("warn,rustsec=info,rustsec_net=info").with_ansi(false).try_init();
    let secret = rustsec_protocol::account::sign_in("try", &std::env::var("TRY_PASSWORD").unwrap()).unwrap();
    // The port that the firewall and the router know.
    let mut host = Host::bind(Account::from_secret(&secret), &[2; 16], 47960, Reach::Internet).await.unwrap();
    host.announce("Test PC").unwrap();
    let pc = || Pc {
        screen: Box::new(|_| {
            let h = setting("TRY_HEIGHT", 1440);
            let w = h * 16 / 9;
            let mut picture = Picture { grid: Grid { width: w, height: h }, pixels: vec![255; (w * h * 4) as usize] };
            for (i, pixel) in picture.pixels.chunks_mut(4).enumerate() {
                let (x, y) = (i as u32 % w, i as u32 / w);
                pixel[..3].copy_from_slice(&match (y < h / 2, x < w / 2) {
                    (true, true) => [0, 0, 255],
                    (true, false) => [0, 255, 0],
                    (false, true) => [255, 0, 0],
                    (false, false) => [255, 255, 255],
                });
            }
            let (screen, show) = Painted::new(&picture);
            // Ten seconds of movement, ten seconds of rest.
            std::thread::spawn(move || {
                let mut random: rand::rngs::StdRng = rand::SeedableRng::seed_from_u64(1);
                for i in 0u32.. {
                    if i / 600 % 2 == 0 {
                        picture.write(&mut random, (i * 14) % (w - 800), h / 2 - 8, 800);
                        if show.send(picture.clone()).is_err() {
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_micros(16_600));
                }
            });
            Ok((screen, RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }))
        }),
        injector: Injector::new(Box::new(|input| println!("{}", describe(input)))),
        pointer: Box::new(|| Some((0, 0))),
        board: None,
        sound: false,
        room: None,
    };
    share(host, pc, |text| println!("{text}"), sleep(time())).await;
}

/// The viewer's side as on the laptop: the window covers the screen, and mouse and keys go through
/// Windows. The PC is a painted one that writes down what reaches it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "covers the screen and uses mouse and keyboard for a moment"]
async fn the_window_in_use() {
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let theirs = Arc::new(Mutex::new(Some((5, 5))));
    let (played, at) = (log.clone(), theirs.clone());
    let pc = move || {
        let (played, at) = (played.clone(), at.clone());
        // Dropping it would switch the screen off.
        let mut _switch = None;
        Pc {
            screen: Box::new(move |wish| {
                let (w, h) = wish.settings.size.unwrap();
                let (screen, show) = Painted::new(&Picture::desktop(w.into(), h.into()));
                _switch = Some(show);
                Ok((screen, RECT { left: 0, top: 0, right: w.into(), bottom: h.into() }))
            }),
            injector: Injector::new(Box::new(move |input| played.lock().unwrap().push(describe(input)))),
            pointer: Box::new(move || *at.lock().unwrap()),
            board: None,
            sound: false,
            room: None,
        }
    };
    let was = pointer();
    let (window, shared, watching) = visit(pc, true, Prefs { sound: false, ..Default::default() }).await;
    in_front(window).await;
    let window = HWND(window as _);
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    until("no picture", || *shared.picture.lock().unwrap() == (w as u32, h as u32)).await;
    let heard = |line: &str| log.lock().unwrap().iter().any(|l| l == line);

    // Windows lets only a program in use have the keyboard, so click on it like a user.
    let mut me = Injector::default();
    me.set_screen(RECT { left: 0, top: 0, right: w, bottom: h });
    let to = |me: &mut Injector, x, y| {
        let at = me.at((x, y));
        me.mouse_move(Move::To(at.0, at.1));
    };
    to(&mut me, w / 2, h / 2);
    me.button(0, true);
    me.button(0, false);
    until("the click did not arrive", || heard("left up")).await;
    assert_eq!(unsafe { GetForegroundWindow() }, window, "the window is not in use");

    // Pixel by pixel what the PC shows, apart from the strip at the top.
    let want = Picture::desktop(w as u32, h as u32);
    let photo = || {
        let mut screen = Capturer::new(0, |_| false).unwrap();
        while screen.next(Duration::from_millis(50)).unwrap().picture.is_none() {}
        screen.gpu().pixels(screen.now()).unwrap()
    };
    let wrong = || {
        let pixels = photo();
        let strip = |i: usize| i / (w as usize) < 80;
        pixels.chunks(4).zip(want.pixels.chunks(4)).enumerate().filter(|(i, (a, b))| a[..3] != b[..3] && !strip(*i)).count()
    };
    let start = Instant::now();
    until("the picture is not exact", || wrong() == 0).await;
    println!("every pixel is right, seen after {:?}", start.elapsed());

    for (x, y) in [(0, 0), (w - 1, h - 1), (1234, 567), (w / 2 + 1, 99)] {
        to(&mut me, x, y);
        until(&format!("the mouse is not at {x},{y}"), || heard(&format!("to {x},{y}"))).await;
    }

    let press = |me: &mut Injector, keys: &[(u16, bool)]| {
        let key = |(scan_code, extended): (u16, bool), pressed| InputKeyEvent { vk_code: 0, scan_code, pressed, extended };
        keys.iter().for_each(|k| me.key(key(*k, true)));
        keys.iter().rev().for_each(|k| me.key(key(*k, false)));
    };
    let (ctrl, alt, shift) = ((0x1D, false), (0x38, false), (0x2A, false));
    // The letter A, then what Windows would take for itself: Windows, Print, Alt+Tab and Ctrl+Esc.
    for keys in [&[(0x1E, false)][..], &[(0x5B, true)], &[(0x37, true)], &[alt, (0x0F, false)], &[ctrl, (0x01, false)]] {
        log.lock().unwrap().clear();
        press(&mut me, keys);
        let line = |k: &(u16, bool), way| format!("key {} {way}", k.0);
        let wanted: Vec<_> = keys.iter().map(|k| line(k, "down")).chain(keys.iter().rev().map(|k| line(k, "up"))).collect();
        until(&format!("not {wanted:?}"), || *log.lock().unwrap() == wanted).await;
        assert_eq!(unsafe { GetForegroundWindow() }, window, "{wanted:?} did something here");
    }

    // A game hides the pointer and wants movement instead of positions.
    *theirs.lock().unwrap() = None;
    to(&mut me, w / 2, h / 2);
    sleep(Duration::from_millis(200)).await;
    let hidden = || unsafe {
        let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        GetCursorInfo(&mut info).unwrap();
        info.flags.0 == 0
    };
    assert!(hidden(), "the pointer is still there");
    log.lock().unwrap().clear();
    // Further than the screen is wide, where positions would stop.
    (0..100).for_each(|_| me.mouse_move(Move::By(50, -1)));
    let way = || {
        let log = log.lock().unwrap();
        let steps = log.iter().filter_map(|l| l.strip_prefix("by ")?.split_once(','));
        steps.fold((0, 0), |sum, (x, y)| (sum.0 + x.parse::<i32>().unwrap(), sum.1 + y.parse::<i32>().unwrap()))
    };
    until("the game did not get all of the movement", || way() == (5000, -100)).await;
    *theirs.lock().unwrap() = Some((w / 2 + 100, h / 2));
    until("the pointer did not come back", || pointer() == (w / 2 + 100, h / 2)).await;

    press(&mut me, &[ctrl, shift, (0x32, false)]);
    let menu = || unsafe { FindWindowW(w!("#32768"), None) }.is_ok_and(|menu| unsafe { IsWindowVisible(menu) }.as_bool());
    until("no menu", menu).await;
    press(&mut me, &[(0x01, false)]);
    until("the menu stays", || !menu()).await;

    press(&mut me, &[ctrl, alt, (0x29, false)]);
    watching.await.unwrap().unwrap();
    until("the window stays", || !unsafe { IsWindow(window) }.as_bool()).await;
    unsafe { SetCursorPos(was.0, was.1).unwrap() };
}

/// A screen that shows another number `hz` times a second, as eight black or white tiles, and a
/// moving picture below.
struct Ticking {
    gpu: Gpu,
    grid: Grid,
    pictures: [ID3D11Texture2D; 2],
    motif: Arc<Picture>,
    hz: u32,
    start: Instant,
    /// When each number appeared.
    shown: Arc<Mutex<Vec<Instant>>>,
}

impl Ticking {
    /// The tiles with the number.
    fn number(grid: Grid) -> Vec<usize> {
        (0..8).map(|i| (3 * grid.cols() + 3 + i) as usize).collect()
    }
}

impl Screen for Ticking {
    fn gpu(&self) -> &Gpu {
        &self.gpu
    }
    fn grid(&self) -> Grid {
        self.grid
    }
    fn next(&mut self, timeout: Duration) -> Result<News> {
        let mut shown = self.shown.lock().unwrap().len() as u32;
        let wait = (self.start + Duration::from_secs(1) * shown / self.hz).saturating_duration_since(Instant::now());
        std::thread::sleep(wait.min(timeout));
        if wait > timeout {
            return Ok(News::default());
        }
        self.pictures.swap(0, 1);
        let [now, before] = &self.pictures;
        let paint = |(left, top, width, height): (u32, u32, u32, u32), pixels: &[u8], row: u32| unsafe {
            let area = D3D11_BOX { left, top, right: left + width, bottom: top + height, front: 0, back: 1 };
            self.gpu.context.UpdateSubresource(now, 0, Some(&area), pixels.as_ptr().cast(), row, 0);
        };
        unsafe { self.gpu.context.CopyResource(now, before) };
        // Back and forth: a jump would be another scene, which the encoder needs much more data for.
        let sway = |speed: u32, room: u32| room - (shown * speed % (2 * room)).abs_diff(room);
        let from = (sway(7, self.grid.height - 720) * self.grid.width + sway(11, self.grid.width - 1280)) as usize * 4;
        paint((200, 300, 1280, 720), &self.motif.pixels[from..], self.grid.width * 4);
        for tile in Self::number(self.grid) {
            let colour = if shown & 1 == 1 { 255 } else { 0 };
            paint(self.grid.rect(tile), &[colour; 64 * 64 * 4], 64 * 4);
            shown >>= 1;
        }
        let at = Instant::now();
        self.shown.lock().unwrap().push(at);
        Ok(News { picture: Some(at), ..Default::default() })
    }
    fn now(&self) -> &ID3D11Texture2D {
        &self.pictures[0]
    }
    fn before(&self) -> &ID3D11Texture2D {
        &self.pictures[1]
    }
}

/// From the PC's screen to the light of this one: the window covers the screen and is watched there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "covers the screen"]
async fn the_way_to_the_eyes() {
    let shown = Arc::new(Mutex::new(vec![]));
    let (hz, seen) = (setting("BENCH_HZ", 60), shown.clone());
    let pc = move || {
        let shown = shown.clone();
        Pc {
            screen: Box::new(move |wish| {
                let (width, height) = wish.settings.size.map(|(w, h)| (w.into(), h.into())).unwrap();
                let motif = Arc::new(Picture::desktop(width, height));
                let gpu = Gpu::new()?;
                let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
                let picture = || gpu.texture((width, height), DXGI_FORMAT_B8G8R8A8_UNORM, bind, Some(&motif.pixels));
                let pictures = [picture()?, picture()?];
                let (grid, start) = (motif.grid, Instant::now());
                shown.lock().unwrap().clear();
                let place = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
                Ok((Ticking { gpu, grid, pictures, motif, hz, start, shown: shown.clone() }, place))
            }),
            injector: Injector::new(Box::new(|_| {})),
            pointer: Box::new(|| Some((0, 0))),
            board: None,
            sound: false,
            room: None,
        }
    };
    let (window, shared, _watching) = visit(pc, true, Prefs { sound: false, ..Default::default() }).await;
    in_front(window).await;
    until("no picture", || shared.picture.lock().unwrap().0 > 0).await;
    sleep(Duration::from_secs(2)).await;

    let mut screen = Capturer::new(0, |_| false).unwrap();
    let tiles = Tiles::new(screen.gpu(), screen.grid()).unwrap();
    let (start, first) = (Instant::now(), seen.lock().unwrap().len());
    let (mut late, mut last, mut mixed) = (vec![], 0, 0);
    while start.elapsed() < time() {
        let Some(at) = screen.next(Duration::from_millis(50)).unwrap().picture else { continue };
        let number = tiles.read(screen.now(), &Ticking::number(screen.grid())).unwrap();
        let number = number.iter().enumerate().map(|(i, tile)| usize::from(tile[64 * 32 * 4 + 32 * 4] > 127) << i).sum::<usize>();
        let seen = seen.lock().unwrap();
        // The newest one that ends on these eight bits. Tiles of two pictures give a number that is long gone.
        let newest = seen.len() - 1;
        let Some(number) = newest.checked_sub(newest.wrapping_sub(number) & 0xFF).filter(|n| *n >= last) else {
            mixed += 1;
            continue;
        };
        if number > last {
            late.push(at.saturating_duration_since(seen[number]).as_secs_f64() * 1e3);
            last = number;
        }
    }
    let sent = seen.lock().unwrap().len() - first;
    late.sort_by(f64::total_cmp);
    let at = |p: usize| late[late.len() * p / 100];
    println!("{sent} pictures, {} seen, {mixed} times a mixture of two", late.len());
    println!("the stats say: {} {}", shared.stats.lock().unwrap(), shared.status.lock().unwrap());
    println!("late by {:.1} ms, 95 % within {:.1}, 99 % within {:.1}", at(50), at(95), at(99));
}

/// A game in a small window, to run next to the measurement above. Each frame draws a hidden
/// picture `BENCH_DRAWS` times, `BENCH_LOOPS` long each, and `BENCH_THREADS` threads never rest.
#[test]
#[ignore = "shows a window and keeps the PC busy"]
fn a_game() {
    let (draws, loops) = (setting("BENCH_DRAWS", 0), setting("BENCH_LOOPS", 60));
    for _ in 0..setting("BENCH_THREADS", 0) {
        std::thread::spawn(|| loop {
            std::hint::spin_loop();
        });
    }
    let gpu = Gpu::new().unwrap();
    let shader = |entry, target| compile(GAME, entry, target).unwrap();
    let (width, height) = (1280, 720);
    let far = gpu.texture((2560, 1440), DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET, None).unwrap();
    unsafe {
        // A game does not ask to go first.
        gpu.device.cast::<IDXGIDevice>().unwrap().SetGPUThreadPriority(0).unwrap();
        let style = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let window = CreateWindowExW(style, w!("STATIC"), w!("game"), WS_POPUP | WS_VISIBLE, 40, 40, width, height, None, None, None, None).unwrap();
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let factory: IDXGIFactory2 = gpu.device.cast::<IDXGIDevice>().unwrap().GetAdapter().unwrap().GetParent().unwrap();
        let swap = factory.CreateSwapChainForHwnd(&gpu.device, window, &desc, None, None).unwrap();
        let (mut vs, mut near, mut heavy, mut numbers) = (None, None, None, None);
        gpu.device.CreateVertexShader(&shader(s!("corner"), s!("vs_5_0")), None, Some(&mut vs)).unwrap();
        gpu.device.CreatePixelShader(&shader(s!("scene"), s!("ps_5_0")), None, Some(&mut near)).unwrap();
        gpu.device.CreatePixelShader(&shader(s!("work"), s!("ps_5_0")), None, Some(&mut heavy)).unwrap();
        let desc = D3D11_BUFFER_DESC { ByteWidth: 16, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
        gpu.device.CreateBuffer(&desc, None, Some(&mut numbers)).unwrap();
        let numbers = numbers.unwrap();
        let c = &gpu.context;
        c.VSSetShader(vs.as_ref(), None);
        c.PSSetConstantBuffers(0, Some(&[Some(numbers.clone())]));
        c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        let draw = |target: &ID3D11Texture2D, shader: &Option<ID3D11PixelShader>, size: (i32, i32), times| {
            let mut view = None;
            gpu.device.CreateRenderTargetView(target, None, Some(&mut view)).unwrap();
            c.OMSetRenderTargets(Some(&[view]), None);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: size.0 as f32, Height: size.1 as f32, MaxDepth: 1.0, ..Default::default() }]));
            c.PSSetShader(shader.as_ref(), None);
            (0..times).for_each(|_| c.Draw(3, 0));
        };
        let (start, mut frames) = (Instant::now(), 0);
        while start.elapsed() < time() {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            c.UpdateSubresource(&numbers, 0, None, [start.elapsed().as_secs_f32(), loops as f32, 0.0, 0.0].as_ptr().cast(), 0, 0);
            draw(&far, &heavy, (2560, 1440), draws);
            draw(&swap.GetBuffer(0).unwrap(), &near, (width, height), 1);
            // Without anything to do it would only fill the queue.
            swap.Present(u32::from(draws == 0), DXGI_PRESENT(0)).ok().unwrap();
            frames += 1;
        }
        println!("the game ran at {:.0} fps", frames as f64 / start.elapsed().as_secs_f64());
        DestroyWindow(window).unwrap();
    }
}

const GAME: &str = "
float time;
float loops;
float4 corner(uint i : SV_VertexID) : SV_Position { return float4(i == 2 ? 3 : -1, i == 1 ? 3 : -1, 0, 1); }
float4 scene(float4 at : SV_Position) : SV_Target {
    float2 p = at.xy + time * float2(300, 90);
    float2 cell = floor(p / 24);
    float shade = frac(sin(dot(cell, float2(12.9898, 78.233))) * 43758.5453);
    return float4(shade, 0.5 + 0.5 * sin(p.x / 70), 0.5 + 0.5 * sin(p.y / 50), 1) * (0.7 + 0.3 * sin(p.x) * sin(p.y));
}
float4 work(float4 at : SV_Position) : SV_Target {
    float2 z = at.xy / 1000;
    for (int i = 0; i < loops; i++) z = sin(z.yx * 1.7 + z * z);
    return z.xyxy;
}";
