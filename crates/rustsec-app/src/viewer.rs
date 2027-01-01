//! The window that shows the PC and passes on mouse and keyboard.

use crate::gui::{dark_frame, ORANGE, RED, WHITE};
use crate::menu::{self, Entry, Row};
use crate::pad;
use crate::painter::{self, Bar, Paint};
use crate::saved::{computer_name, Prefs, Saved, Size, CODECS, MBPS, SIZES};
use anyhow::{ensure, Context, Result};
use rustsec_capture::canvas::fit;
use rustsec_capture::clipboard::{set_clipboard_content, ClipboardContent};
use rustsec_capture::gpu::Gpu;
use rustsec_capture::hw_decoder::HwVideoDecoder;
use rustsec_net::visit::{Counts, Hands};
use rustsec_protocol::wire::{Codec, Cursor, CursorShape, Hello, InputKeyEvent, Motion, Settings, ToHost};
use std::cell::{Cell, OnceCell, RefCell};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::watch;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// What the window, the painter and the network tell each other.
pub struct Shared {
    pub saved: Arc<Mutex<Saved>>,
    /// Size of the PC's picture, to find the pixel under the mouse.
    pub picture: Mutex<(u32, u32)>,
    /// How the connection is doing; empty when there is nothing to say.
    pub status: Mutex<String>,
    pub stats: Mutex<String>,
    pub counts: Mutex<Counts>,
    pub bar: Mutex<Bar>,
    /// This PC can show H.265.
    pub hevc: AtomicBool,
    /// How strongly the game shakes the gamepad.
    pub shake: Mutex<(u8, u8)>,
}

impl Shared {
    pub fn new(saved: Arc<Mutex<Saved>>) -> Self {
        Self {
            saved,
            picture: Mutex::default(),
            status: Mutex::default(),
            stats: Mutex::default(),
            counts: Mutex::default(),
            bar: Mutex::default(),
            hevc: AtomicBool::new(false),
            shake: Mutex::default(),
        }
    }

    fn settings(&self, screen: (u16, u16)) -> Settings {
        self.saved.lock().unwrap().prefs.settings(screen, self.hevc.load(Ordering::Relaxed))
    }
}

/// News from the PC for the window.
pub enum Order {
    Show,
    Cursor(Cursor),
    Shape(CursorShape),
}

pub struct Viewer {
    pub window: isize,
    pub paint: mpsc::Sender<Paint>,
    pub shared: Arc<Shared>,
    orders: mpsc::Sender<Order>,
}

impl Viewer {
    /// Makes the window, but does not show it yet.
    pub fn open(title: &str, shared: Arc<Shared>) -> Result<(Self, Hands)> {
        let gpu = Gpu::new()?;
        shared.hevc.store(HwVideoDecoder::new(&gpu, Codec::Hevc, (1920, 1080)).is_ok(), Ordering::Relaxed);
        let (acts, act_list) = unbounded_channel();
        let (motions, motion) = watch::channel(Motion::default());
        let (paint, work) = mpsc::channel();
        let (orders, order_list) = mpsc::channel();
        let (ready, window) = mpsc::channel();
        let weak = acts.downgrade();
        let (title, window_shared, window_paint) = (HSTRING::from(title), shared.clone(), paint.clone());
        std::thread::Builder::new().name("window".into()).spawn(move || {
            let made = Window::make(&title, |hwnd| Window {
                hwnd,
                shared: window_shared,
                paint: window_paint,
                acts,
                motions,
                orders: order_list,
                motion: Cell::default(),
                keys: RefCell::default(),
                buttons: Cell::default(),
                pointer: Cell::new(None),
                visible: Cell::new(true),
                focused: Cell::new(false),
                holding: Cell::new(false),
                hook: Cell::new(None),
                full: Cell::new(None),
                toast: RefCell::new((String::new(), Instant::now())),
                sent: Cell::new(None),
            });
            let _ = ready.send(made);
            let mut message = MSG::default();
            while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
                unsafe { DispatchMessageW(&message) };
            }
        })?;
        let window = window.recv()??;
        let (pad_acts, pad_shared) = (weak.clone(), shared.clone());
        std::thread::Builder::new().name("gamepad".into()).spawn(move || pad::run(window, pad_acts, || *pad_shared.shake.lock().unwrap()))?;
        let painter_shared = shared.clone();
        std::thread::Builder::new().name("painter".into()).spawn(move || painter::run(gpu, window, work, weak, &painter_shared))?;
        Ok((Self { window, paint, shared, orders }, Hands { acts: act_list, motions: motion }))
    }

    pub fn tell(&self, order: Order) {
        let _ = self.orders.send(order);
        // The window looks at its orders with every message.
        let _ = unsafe { PostMessageW(HWND(self.window as _), WM_APP, WPARAM(0), LPARAM(0)) };
    }

    pub fn hello(&self) -> Hello {
        let (w, h, hz) = screen(HWND(self.window as _));
        Hello { name: computer_name(), hz, tiles: true, settings: self.shared.settings((w, h)) }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = unsafe { PostMessageW(HWND(self.window as _), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// Width, height and pictures per second of the screen the window is on.
fn screen(window: HWND) -> (u16, u16, u16) {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut info.monitorInfo);
        let _ = EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode);
    }
    // 0 and 1 stand for "whatever the screen does by itself".
    let hz = if mode.dmDisplayFrequency < 24 { 60 } else { mode.dmDisplayFrequency };
    (mode.dmPelsWidth as u16, mode.dmPelsHeight as u16, hz as u16)
}

/// Where a pixel of the window lies on the PC's screen; `place` is the picture in the window.
fn position(point: (i32, i32), place: (u32, u32, u32, u32)) -> (u16, u16) {
    let along = |p: i32, start: u32, size: u32| {
        let last = i64::from(size.max(1)) - 1;
        match i64::from(p) - i64::from(start) {
            // A small window skips pixels, but never the ones at the edge: hidden taskbars wait there.
            p if p <= 0 => 0,
            p if p >= last => u16::MAX,
            // The middle of the pixel, so that at the same size each one finds its twin.
            p => ((2 * p + 1) * 32768 / (last + 1)) as u16,
        }
    };
    (along(point.0, place.0, place.2), along(point.1, place.1, place.3))
}

/// Builds a pointer from the way Windows handed it out on the PC.
fn pointer(shape: &CursorShape) -> Result<HCURSOR> {
    let (width, height, pitch) = (shape.width as usize, shape.height as usize, shape.pitch as usize);
    let row = if shape.kind == 1 { width.div_ceil(8) } else { width * 4 };
    ensure!((1..=512).contains(&width) && (1..=1024).contains(&height), "a pointer of {width} by {height}");
    ensure!((row..=4096).contains(&pitch) && shape.data.len() >= pitch * height, "a pointer without all its pixels");
    let bitmap = |height: usize, bits: u32, data: &[u8]| unsafe { CreateBitmap(width as i32, height as i32, 1, bits, Some(data.as_ptr().cast())) };
    // Windows wants the rows of black and white pictures to fill up two bytes.
    let mask_row = width.div_ceil(16) * 2;
    let rows = || shape.data.chunks(pitch).take(height);
    let (mask, colour) = if shape.kind == 1 {
        let mask: Vec<u8> = rows().flat_map(|r| r[..row].iter().copied().chain(std::iter::repeat(0)).take(mask_row)).collect();
        (bitmap(height, 1, &mask), HBITMAP::default())
    } else {
        // Kind 4 uses the last byte the other way round: set means mixing with what is below.
        let below = |p: &[u8]| if shape.kind == 4 { p[3] != 0 } else { p[3] == 0 };
        let mut mask = vec![0; mask_row * height];
        let mut colour: Vec<u8> = rows().flat_map(|r| &r[..row]).copied().collect();
        for (i, p) in colour.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i % width, i / width);
            mask[y * mask_row + x / 8] |= u8::from(below(p)) << (7 - x % 8);
            if shape.kind == 4 {
                p[3] = 0;
            }
        }
        (bitmap(height, 1, &mask), bitmap(height, 32, &colour))
    };
    let info = ICONINFO { fIcon: false.into(), xHotspot: shape.hot.0 as u32, yHotspot: shape.hot.1 as u32, hbmMask: mask, hbmColor: colour };
    unsafe {
        let made = CreateIconIndirect(&info);
        let _ = (DeleteObject(mask), DeleteObject(colour));
        Ok(HCURSOR(made?.0))
    }
}

thread_local! {
    /// Each window lives on a thread of its own.
    static WINDOW: OnceCell<Window> = const { OnceCell::new() };
}

/// Lives on the window's thread. Windows calls back while it is being used, so nothing here
/// stays borrowed during a call to Windows.
struct Window {
    hwnd: HWND,
    shared: Arc<Shared>,
    paint: mpsc::Sender<Paint>,
    acts: UnboundedSender<ToHost>,
    motions: watch::Sender<Motion>,
    orders: mpsc::Receiver<Order>,
    motion: Cell<Motion>,
    /// Held down on the PC.
    keys: RefCell<Vec<InputKeyEvent>>,
    buttons: Cell<u8>,
    pointer: Cell<Option<HCURSOR>>,
    /// The PC shows its pointer.
    visible: Cell<bool>,
    focused: Cell<bool>,
    /// The mouse is locked in for a game.
    holding: Cell<bool>,
    hook: Cell<Option<HHOOK>>,
    /// In full screen: where the window was before.
    full: Cell<Option<WINDOWPLACEMENT>>,
    toast: RefCell<(String, Instant)>,
    sent: Cell<Option<Settings>>,
}

#[derive(Clone, Copy)]
enum Choice {
    Menu,
    Button,
    Fullscreen,
    Immersive,
    Size(Size),
    Speed(u32),
    Codec(Option<Codec>),
    LockBitrate,
    SmoothFirst,
    Monitor,
    TaskManager,
    Stats,
    Sound,
    Clipboard,
    CopyStats,
    Close,
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let handled = WINDOW.with(|window| window.get().and_then(|window| window.handle(message, w, l)));
    handled.unwrap_or_else(|| DefWindowProcW(hwnd, message, w, l))
}

/// Sees every key before Windows acts on it, and takes those that are meant for the PC.
unsafe extern "system" fn system_keys(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let key = &*(l.0 as *const KBDLLHOOKSTRUCT);
        let vk = VIRTUAL_KEY(key.vkCode as u16);
        let alt = key.flags.0 & LLKHF_ALTDOWN.0 != 0;
        let ctrl = GetAsyncKeyState(VK_CONTROL.0.into()) < 0;
        let theirs = match vk {
            VK_LWIN | VK_RWIN | VK_SNAPSHOT => true,
            VK_TAB => alt,
            VK_ESCAPE => alt || ctrl,
            _ => false,
        };
        let pressed = matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let extended = key.flags.0 & LLKHF_EXTENDED.0 != 0;
        let event = InputKeyEvent { vk_code: vk.0, scan_code: key.scanCode as u16, pressed, extended };
        if theirs {
            // This way is faster than the usual one, where the Alt before this Tab may still be waiting.
            let mut earlier = MSG::default();
            while PeekMessageW(&mut earlier, None, WM_KEYFIRST, WM_KEYLAST, PM_REMOVE).as_bool() {
                DispatchMessageW(&earlier);
            }
            if WINDOW.with(|window| window.get().is_some_and(|window| window.key(event, false))) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, w, l)
}

impl Window {
    fn make(title: &HSTRING, new: impl FnOnce(HWND) -> Self) -> Result<isize> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(procedure),
                hInstance: instance.into(),
                hIcon: LoadIconW(instance, PCWSTR(1 as _)).unwrap_or_default(),
                lpszClassName: w!("RustsecViewer"),
                ..Default::default()
            };
            // Fails the second time, when it is there already.
            RegisterClassExW(&class);
            let (style, auto) = (WS_OVERLAPPEDWINDOW, CW_USEDEFAULT);
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("RustsecViewer"), title, style, auto, auto, 1280, 760, None, None, instance, None)?;
            WINDOW.with(|window| window.set(new(hwnd)).ok().context("this thread has a window already"))?;
            dark_frame(hwnd);
            SetTimer(hwnd, 1, 250, None);
            Ok(hwnd.0 as isize)
        }
    }

    fn handle(&self, message: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        while let Ok(order) = self.orders.try_recv() {
            self.obey(order);
        }
        let point = (i32::from(l.0 as i16), i32::from((l.0 >> 16) as i16));
        let high = (w.0 >> 16) as i16;
        let side_button = if high == 1 { 3 } else { 4 };
        match message {
            WM_MOUSEMOVE if !self.motion.get().grabbed => {
                self.motions.send_replace(self.moved(point));
            }
            WM_INPUT => {
                self.rolled(l);
                return None;
            }
            WM_LBUTTONDOWN if self.on_button(point) => self.run(Choice::Menu),
            WM_LBUTTONDOWN | WM_LBUTTONUP => self.button(0, message == WM_LBUTTONDOWN, point),
            WM_RBUTTONDOWN | WM_RBUTTONUP => self.button(1, message == WM_RBUTTONDOWN, point),
            WM_MBUTTONDOWN | WM_MBUTTONUP => self.button(2, message == WM_MBUTTONDOWN, point),
            WM_XBUTTONDOWN | WM_XBUTTONUP => self.button(side_button, message == WM_XBUTTONDOWN, point),
            WM_MOUSEWHEEL => self.act(ToHost::Wheel { x: 0, y: high, motion: self.next(|_| ()) }),
            WM_MOUSEHWHEEL => self.act(ToHost::Wheel { x: high, y: 0, motion: self.next(|_| ()) }),
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                let bits = l.0 >> 16;
                let vk = VIRTUAL_KEY(w.0 as u16);
                // These two share their number with another key, so the PC has to go by their name.
                let scan_code = if vk == VK_PAUSE || vk == VK_NUMLOCK { 0 } else { (bits & 0xFF) as u16 };
                let key = InputKeyEvent { vk_code: vk.0, scan_code, pressed: bits & 0x8000 == 0, extended: bits & 0x100 != 0 };
                self.key(key, bits & 0x4000 != 0);
            }
            WM_SETCURSOR if l.0 & 0xFFFF == HTCLIENT as isize => {
                unsafe { SetCursor(self.current_pointer()) };
                return Some(LRESULT(1));
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                self.release();
                self.focused.set(message == WM_SETFOCUS);
                self.settle();
            }
            WM_SIZE => {
                let _ = self.paint.send(Paint::Redraw);
                self.tick();
                if self.holding.get() {
                    self.lock_in();
                }
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_MEASUREITEM => menu::measure(l),
            WM_DRAWITEM => menu::paint(l),
            WM_ENTERIDLE => menu::trim(HWND(l.0 as _)),
            WM_TIMER => self.tick(),
            WM_DESTROY => {
                self.focused.set(false);
                self.settle();
                unsafe { PostQuitMessage(0) };
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn obey(&self, order: Order) {
        match order {
            Order::Show => unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(self.hwnd);
                // A film has to keep the screen on although nobody touches the keyboard.
                SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED);
                self.cover_screen(self.prefs(|p| p.fullscreen));
                self.toast("Ctrl+Shift+M: menu | Ctrl+Shift+W: window or full screen");
            },
            Order::Cursor(cursor) => {
                self.visible.set(cursor.visible);
                if self.motion.get().grabbed != cursor.grabbed {
                    self.next(|m| (m.grabbed, m.at) = (cursor.grabbed, cursor.at));
                    self.settle();
                    if !cursor.grabbed && self.focused.get() {
                        self.put_pointer(cursor.at);
                    }
                }
                self.show_pointer();
            }
            Order::Shape(shape) => match pointer(&shape) {
                Ok(new) => {
                    let old = self.pointer.replace(Some(new));
                    self.show_pointer();
                    if let Some(old) = old {
                        let _ = unsafe { DestroyCursor(old) };
                    }
                }
                Err(e) => tracing::warn!("{e:#}"),
            },
        }
    }

    fn act(&self, what: ToHost) {
        let _ = self.acts.send(what);
    }

    fn prefs<T>(&self, with: impl FnOnce(&mut Prefs) -> T) -> T {
        with(&mut self.shared.saved.lock().unwrap().prefs)
    }

    fn next(&self, change: impl FnOnce(&mut Motion)) -> Motion {
        let mut motion = self.motion.get();
        change(&mut motion);
        motion.seq = motion.seq.wrapping_add(1);
        self.motion.set(motion);
        motion
    }

    fn inside(&self) -> (u32, u32) {
        let mut inside = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut inside) };
        (inside.right as u32, inside.bottom as u32)
    }

    fn moved(&self, point: (i32, i32)) -> Motion {
        let picture = *self.shared.picture.lock().unwrap();
        let at = position(point, fit(picture, self.inside()));
        self.next(|m| {
            if !m.grabbed {
                m.at = at;
            }
        })
    }

    /// The mouse itself reports how far it was moved, for games that turn a camera with it.
    fn rolled(&self, l: LPARAM) {
        let (mut data, mut size) = (RAWINPUT::default(), size_of::<RAWINPUT>() as u32);
        let into = Some((&mut data as *mut RAWINPUT).cast());
        let read = unsafe { GetRawInputData(HRAWINPUT(l.0 as _), RID_INPUT, into, &mut size, size_of::<RAWINPUTHEADER>() as u32) };
        if read == u32::MAX || data.header.dwType != RIM_TYPEMOUSE.0 || !self.holding.get() {
            return;
        }
        let mouse = unsafe { data.data.mouse };
        if mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 == 0 && (mouse.lLastX, mouse.lLastY) != (0, 0) {
            self.motions.send_replace(self.next(|m| {
                m.total = (m.total.0.wrapping_add(mouse.lLastX), m.total.1.wrapping_add(mouse.lLastY));
            }));
        }
    }

    fn button(&self, button: u8, down: bool, point: (i32, i32)) {
        let bit = 1 << button;
        if (self.buttons.get() & bit != 0) == down {
            return;
        }
        self.buttons.set(self.buttons.get() ^ bit);
        // While one is held the mouse may leave the window and still belongs to it.
        unsafe {
            if down {
                SetCapture(self.hwnd);
            } else if self.buttons.get() == 0 {
                let _ = ReleaseCapture();
            }
        }
        self.act(ToHost::Button { button, down, motion: self.moved(point) });
    }

    /// Returns whether this key is dealt with here or on the PC.
    fn key(&self, key: InputKeyEvent, repeated: bool) -> bool {
        let name = |k: &InputKeyEvent| (k.scan_code, k.extended, if k.scan_code == 0 { k.vk_code } else { 0 });
        let held = self.keys.borrow().iter().position(|k| name(k) == name(&key));
        match (key.pressed, held) {
            (true, None) => {
                if repeated {
                    return false;
                }
                if let Some(choice) = self.hotkey(key.vk_code) {
                    self.run(choice);
                    return true;
                }
                self.keys.borrow_mut().push(key);
            }
            // The PC never saw it go down: a hotkey, or pressed before this window was used.
            (false, None) => return false,
            (false, Some(i)) => _ = self.keys.borrow_mut().remove(i),
            (true, Some(_)) => {}
        }
        self.act(ToHost::Key(key));
        true
    }

    fn hotkey(&self, vk: u16) -> Option<Choice> {
        let held = |names: [VIRTUAL_KEY; 3]| self.keys.borrow().iter().any(|k| names.iter().any(|n| n.0 == k.vk_code));
        let ctrl = held([VK_CONTROL, VK_LCONTROL, VK_RCONTROL]);
        let shift = held([VK_SHIFT, VK_LSHIFT, VK_RSHIFT]);
        let alt = held([VK_MENU, VK_LMENU, VK_RMENU]);
        match VIRTUAL_KEY(vk) {
            VK_M if ctrl && shift => Some(Choice::Menu),
            VK_W if ctrl && shift => Some(Choice::Fullscreen),
            VK_I if ctrl && shift => Some(Choice::Immersive),
            VK_D if ctrl && shift => Some(Choice::Monitor),
            VK_OEM_3 if ctrl && alt => Some(Choice::Close),
            _ => None,
        }
    }

    /// Lets go of everything, because this window will not hear when the user does.
    fn release(&self) {
        for key in self.keys.take() {
            self.act(ToHost::Key(InputKeyEvent { pressed: false, ..key }));
        }
        let mut at = POINT::default();
        let _ = unsafe { GetCursorPos(&mut at) };
        let _ = unsafe { ScreenToClient(self.hwnd, &mut at) };
        (0..5).filter(|b| self.buttons.get() >> b & 1 == 1).for_each(|b| self.button(b, false, (at.x, at.y)));
    }

    /// Takes or gives back the mouse and the system keys, whichever is right now.
    fn settle(&self) {
        let hold = self.focused.get() && self.motion.get().grabbed;
        if self.holding.replace(hold) != hold {
            let (flags, window) = if hold { (RAWINPUTDEVICE_FLAGS(0), self.hwnd) } else { (RIDEV_REMOVE, HWND::default()) };
            let mouse = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: flags, hwndTarget: window };
            if let Err(e) = unsafe { RegisterRawInputDevices(&[mouse], size_of::<RAWINPUTDEVICE>() as u32) } {
                tracing::warn!("the mouse cannot be read directly: {e}");
            }
            if hold {
                self.lock_in();
            } else {
                let _ = unsafe { ClipCursor(None) };
            }
        }
        let hook = self.focused.get() && is_some(&self.full) && self.prefs(|p| p.immersive);
        match self.hook.take() {
            None if hook => self.hook.set(unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(system_keys), None, 0) }.ok()),
            Some(old) if !hook => _ = unsafe { UnhookWindowsHookEx(old) },
            same => self.hook.set(same),
        }
    }

    /// Keeps the pointer inside the window, or a click would leave the game.
    fn lock_in(&self) {
        let (w, h) = self.inside();
        let mut corner = POINT::default();
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut corner);
            let _ = ClipCursor(Some(&RECT { left: corner.x, top: corner.y, right: corner.x + w as i32, bottom: corner.y + h as i32 }));
        }
    }

    /// The PC put its pointer here, for example when a game let go of it.
    fn put_pointer(&self, at: (u16, u16)) {
        let (left, top, w, h) = fit(*self.shared.picture.lock().unwrap(), self.inside());
        let along = |at: u16, start: u32, size: u32| (start + (u32::from(at) * size >> 16)) as i32;
        let mut point = POINT { x: along(at.0, left, w), y: along(at.1, top, h) };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut point);
            let _ = SetCursorPos(point.x, point.y);
        }
    }

    fn current_pointer(&self) -> HCURSOR {
        if !self.visible.get() || self.motion.get().grabbed {
            return HCURSOR::default();
        }
        self.pointer.get().unwrap_or_else(|| unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default())
    }

    fn show_pointer(&self) {
        let mut at = POINT::default();
        unsafe {
            if GetCursorPos(&mut at).is_ok() && WindowFromPoint(at) == self.hwnd {
                SetCursor(self.current_pointer());
            }
        }
    }

    /// Without a frame and as big as the screen, or back to a normal window.
    fn cover_screen(&self, on: bool) {
        if on == is_some(&self.full) {
            return;
        }
        unsafe {
            let shown = WINDOW_STYLE(GetWindowLongPtrW(self.hwnd, GWL_STYLE) as u32) & WS_VISIBLE;
            let set_style = |style: WINDOW_STYLE| SetWindowLongPtrW(self.hwnd, GWL_STYLE, (style | shown).0 as isize);
            if let Some(before) = self.full.take() {
                set_style(WS_OVERLAPPEDWINDOW);
                let _ = SetWindowPlacement(self.hwnd, &before);
                let _ = SetWindowPos(self.hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
            } else {
                let mut before = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let _ = GetWindowPlacement(self.hwnd, &mut before);
                self.full.set(Some(before));
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
                let to = info.rcMonitor;
                set_style(WS_POPUP);
                let _ = SetWindowPos(self.hwnd, HWND_TOP, to.left, to.top, to.right - to.left, to.bottom - to.top, SWP_FRAMECHANGED);
            }
        }
        self.settle();
    }

    fn toast(&self, text: &str) {
        self.toast.replace((text.into(), Instant::now() + Duration::from_secs(4)));
        self.tick();
    }

    /// A few times a second: keeps the bar and the PC's settings up to date.
    fn tick(&self) {
        let (button, pinned) = self.prefs(|p| (p.button, p.stats));
        let mut text = self.shared.status.lock().unwrap().clone();
        let toast = self.toast.borrow().clone();
        if text.is_empty() && toast.1 > Instant::now() {
            text = toast.0;
        } else if text.is_empty() && pinned {
            text = self.shared.stats.lock().unwrap().clone();
        }
        let bar = Bar { button, text, dpi: unsafe { GetDpiForWindow(self.hwnd) }, width: self.inside().0 as i32 };
        if std::mem::replace(&mut *self.shared.bar.lock().unwrap(), bar.clone()) != bar {
            let _ = self.paint.send(Paint::Redraw);
        }
        let (w, h, _) = screen(self.hwnd);
        let settings = self.shared.settings((w, h));
        if self.sent.replace(Some(settings)).is_some_and(|old| old != settings) {
            self.act(ToHost::Settings(settings));
        }
    }

    fn on_button(&self, (x, y): (i32, i32)) -> bool {
        let bar = self.shared.bar.lock().unwrap();
        let [left, top, right, bottom] = bar.button();
        bar.button && !self.motion.get().grabbed && (left..right).contains(&x) && (top..bottom).contains(&y)
    }

    fn run(&self, choice: Choice) {
        let said = match choice {
            Choice::Menu => return self.menu(),
            Choice::Close => {
                let _ = unsafe { PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
                return;
            }
            Choice::Monitor => {
                self.act(ToHost::SwitchMonitor);
                "Switching to the PC's next monitor...".into()
            }
            Choice::TaskManager => {
                let keys = [(VK_CONTROL, 0x1D), (VK_SHIFT, 0x2A), (VK_ESCAPE, 0x01)];
                let key = |(vk, scan_code): (VIRTUAL_KEY, u16), pressed| ToHost::Key(InputKeyEvent { vk_code: vk.0, scan_code, pressed, extended: false });
                keys.into_iter().for_each(|k| self.act(key(k, true)));
                keys.into_iter().rev().for_each(|k| self.act(key(k, false)));
                return;
            }
            Choice::CopyStats => {
                set_clipboard_content(&ClipboardContent::Text(self.shared.stats.lock().unwrap().clone()));
                "Copied".into()
            }
            _ => self.prefs(|p| {
                let on = |name: &str, on: &mut bool| {
                    *on = !*on;
                    format!("{name}: {}", if *on { "on" } else { "off" })
                };
                match choice {
                    Choice::Button => {
                        p.button = !p.button;
                        if p.button { String::new() } else { "Ctrl+Shift+M opens the menu".into() }
                    }
                    Choice::Immersive => {
                        p.immersive = !p.immersive;
                        format!("Alt+Tab and the Windows key {}", if p.immersive { "go to the PC" } else { "stay here" })
                    }
                    Choice::LockBitrate => on("Lock bitrate", &mut p.lock_bitrate),
                    Choice::SmoothFirst => on("Constant FPS", &mut p.smooth_first),
                    Choice::Stats => on("Stats", &mut p.stats),
                    Choice::Sound => on("Sound", &mut p.sound),
                    Choice::Clipboard => on("Shared clipboard", &mut p.clipboard),
                    Choice::Fullscreen => {
                        p.fullscreen = !is_some(&self.full);
                        if p.fullscreen { "Ctrl+Shift+W: back to a window".into() } else { String::new() }
                    }
                    Choice::Speed(kbps) => {
                        p.max_kbps = kbps;
                        format!("Up to {} Mbps", kbps / 1000)
                    }
                    Choice::Size(size) => {
                        p.size = size;
                        "Changing the PC's resolution...".into()
                    }
                    Choice::Codec(codec) => {
                        p.codec = codec;
                        "Changing the codec...".into()
                    }
                    _ => String::new(),
                }
            }),
        };
        self.shared.saved.lock().unwrap().save();
        self.cover_screen(if matches!(choice, Choice::Fullscreen) { self.prefs(|p| p.fullscreen) } else { is_some(&self.full) });
        self.settle();
        self.toast(&said);
    }

    fn menu(&self) {
        self.release();
        // The menu needs the mouse and its own pointer.
        let focused = self.focused.replace(false);
        self.settle();
        let bar = self.shared.bar.lock().unwrap().clone();
        let [_, top, right, _] = bar.button();
        let mut corner = POINT { x: right + bar.scale(6), y: top };
        let _ = unsafe { ClientToScreen(self.hwnd, &mut corner) };
        let picked = menu::open(self.hwnd, (corner.x, corner.y), self.entries());
        self.focused.set(focused && unsafe { GetForegroundWindow() } == self.hwnd);
        self.settle();
        match picked {
            Ok(picked) => picked.into_iter().for_each(|choice| self.run(choice)),
            Err(e) => tracing::warn!("no menu: {e}"),
        }
    }

    /// The names are the same as in the settings of the main window.
    fn entries(&self) -> Vec<Entry<Choice>> {
        let p = self.prefs(|p| p.clone());
        let (w, h, _) = screen(self.hwnd);
        let row = |icon, text: &str, keys| Row { icon, text: text.into(), keys, on: None, colour: WHITE };
        let one = |icon, text, keys, choice| Entry::One(row(icon, text, keys), choice);
        let switch = |icon, text, keys, on, choice| Entry::One(Row { on: Some(on), ..row(icon, text, keys) }, choice);
        let pick = |text: &str, chosen, choice| {
            let (icon, colour) = if chosen { ("\u{E73E}", ORANGE) } else { ("", WHITE) };
            Entry::One(Row { colour, ..row(icon, text, "") }, choice)
        };
        let sizes = SIZES.map(|size| {
            let here = if size == Size::Viewer { format!(" ({w} x {h})") } else { String::new() };
            pick(&(size.text() + &here), p.size == size, Choice::Size(size))
        });
        let speeds = MBPS.map(|mbps| pick(&format!("{mbps} Mbps"), p.max_kbps == mbps * 1000, Choice::Speed(mbps * 1000)));
        let codecs = CODECS.map(|(text, codec)| pick(text, p.codec == codec, Choice::Codec(codec)));
        let (button_icon, button) = if p.button { ("\u{ED1A}", "Hide button") } else { ("\u{E7B3}", "Show button") };
        let (size_icon, size) = if is_some(&self.full) { ("\u{E73F}", "Window") } else { ("\u{E740}", "Full screen") };
        vec![
            one(button_icon, button, "", Choice::Button),
            one(size_icon, size, "Ctrl+Shift+W", Choice::Fullscreen),
            switch("\u{E765}", "Immersive mode", "Ctrl+Shift+I", p.immersive, Choice::Immersive),
            switch(if p.sound { "\u{E767}" } else { "\u{E74F}" }, "Sound", "", p.sound, Choice::Sound),
            switch("\u{E77F}", "Shared clipboard", "", p.clipboard, Choice::Clipboard),
            Entry::Line,
            Entry::More(row("\u{E950}", "Codec", ""), codecs.into()),
            Entry::More(row("\u{E7F4}", "Resolution", ""), sizes.into()),
            Entry::More(row("\u{E701}", "Bandwidth limit", ""), speeds.into()),
            switch("\u{E72E}", "Lock bitrate", "", p.lock_bitrate, Choice::LockBitrate),
            switch("\u{EC4A}", "Constant FPS", "", p.smooth_first, Choice::SmoothFirst),
            Entry::Line,
            one("\u{E97C}", "Switch display", "Ctrl+Shift+D", Choice::Monitor),
            one("\u{E9D9}", "Task manager on the PC", "", Choice::TaskManager),
            switch("\u{E9D2}", "Stats", "", p.stats, Choice::Stats),
            one("\u{E8C8}", "Copy stats", "", Choice::CopyStats),
            Entry::Line,
            Entry::One(Row { colour: RED, ..row("\u{F3B1}", "Disconnect", "Ctrl+Alt+`") }, Choice::Close),
        ]
    }
}

fn is_some<T: Copy>(cell: &Cell<Option<T>>) -> bool {
    cell.get().is_some()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    #[test]
    fn every_pixel_finds_its_twin_and_every_edge_can_be_reached() {
        // The PC turns a position back into a pixel by rounding down.
        let pixel = |at: u16, size: u32| u32::from(at) * size / 65536;
        for size in [1080, 1280, 1366, 1920, 2560, 3840] {
            for x in 0..size {
                let (at, _) = position((x as i32 + 7, 0), (7, 0, size, 100));
                assert_eq!(pixel(at, size), x, "on a screen of {size}");
            }
        }
        for window in [400, 1000, 1366] {
            let ends = [-5, 0, window as i32 - 1, 9999].map(|y| pixel(position((0, y), (0, 0, 10, window)).1, 1440));
            assert_eq!(ends, [0, 0, 1439, 1439]);
        }
    }

    /// Draws the pointer on a grey ground and gives back the colours, BGR.
    fn drawn(shape: &CursorShape, size: i32) -> Vec<[u8; 3]> {
        let pointer = pointer(shape).unwrap();
        unsafe {
            let dc = CreateCompatibleDC(None);
            let header = BITMAPINFOHEADER { biSize: 40, biWidth: size, biHeight: -size, biPlanes: 1, biBitCount: 32, ..Default::default() };
            let mut bits = std::ptr::null_mut();
            let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            SelectObject(dc, bitmap);
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), (size * size) as usize);
            pixels.fill([100, 100, 100, 0]);
            DrawIconEx(dc, 0, 0, pointer, 0, 0, 0, None, DI_NORMAL).unwrap();
            let _ = GdiFlush();
            let seen = pixels.iter().map(|p| [p[0], p[1], p[2]]).collect();
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bitmap);
            DestroyCursor(pointer).unwrap();
            seen
        }
    }

    #[test]
    fn all_kinds_of_pointers_look_right() {
        // Black and white, 32 wide: the first pixels are black, white, clear and inverted.
        let mut data = vec![0xFF; 32 * 4];
        data.extend([0; 32 * 4]);
        data[0] = 0b0011_1111;
        data[32 * 4] = 0b0101_0000;
        let shape = CursorShape { kind: 1, width: 32, height: 64, pitch: 4, hot: (3, 4), data };
        assert_eq!(drawn(&shape, 32)[..5], [[0; 3], [255; 3], [100; 3], [155; 3], [100; 3]]);

        // Colour with see-through edges, and rows with a gap at the end.
        let mut data = vec![0; 40 * 4 * 32];
        data[..12].copy_from_slice(&[10, 20, 200, 255, 0, 0, 0, 0, 200, 200, 200, 128]);
        data[40 * 4..40 * 4 + 4].copy_from_slice(&[1, 2, 3, 255]);
        let shape = CursorShape { kind: 2, width: 32, height: 32, pitch: 160, hot: (0, 0), data };
        let seen = drawn(&shape, 32);
        assert_eq!((seen[0], seen[1], seen[32]), ([10, 20, 200], [100; 3], [1, 2, 3]));
        assert!((145..=205).contains(&seen[2][0]), "half see-through: {:?}", seen[2]);

        // Colour that replaces, or inverts what is below.
        let mut data = vec![0; 32 * 4 * 32];
        data.chunks_mut(4).for_each(|p| p[3] = 255);
        data[..8].copy_from_slice(&[10, 20, 200, 0, 255, 255, 255, 255]);
        let shape = CursorShape { kind: 4, width: 32, height: 32, pitch: 128, hot: (0, 0), data };
        assert_eq!(drawn(&shape, 32)[..3], [[10, 20, 200], [155; 3], [100; 3]]);

        // Sizes that do not fit the data come from a broken or hostile PC.
        assert!(pointer(&CursorShape { kind: 2, width: 64, height: 64, pitch: 256, hot: (0, 0), data: vec![0; 100] }).is_err());
        assert!(pointer(&CursorShape { kind: 2, width: 64, height: 64, pitch: 4, hot: (0, 0), data: vec![0; 256] }).is_err());
    }

    /// A window nobody sees, with a picture of the same size as its inside.
    pub struct Hidden {
        pub viewer: Viewer,
        pub hands: Hands,
    }

    impl Hidden {
        pub fn new() -> Self {
            let saved = serde_json::from_str(r#"{"username":"ana","secret":"abc"}"#).unwrap();
            let shared = Arc::new(Shared::new(Arc::new(Mutex::new(saved))));
            let (viewer, hands) = Viewer::open("test", shared.clone()).unwrap();
            let mut inside = Default::default();
            unsafe { GetClientRect(HWND(viewer.window as _), &mut inside).unwrap() };
            *shared.picture.lock().unwrap() = (inside.right as u32, inside.bottom as u32);
            Self { viewer, hands }
        }

        fn message(&self, message: u32, w: usize, l: isize) {
            unsafe { SendMessageW(HWND(self.viewer.window as _), message, WPARAM(w), LPARAM(l)) };
        }

        fn key(&self, vk: u16, scan: u16, down: bool) {
            let l = 1 | isize::try_from(scan).unwrap() << 16 | if down { 0 } else { 0xC000_0000 };
            self.message(if down { WM_KEYDOWN } else { WM_KEYUP }, vk.into(), l);
        }

        fn acts(&mut self) -> Vec<ToHost> {
            std::iter::from_fn(|| self.hands.acts.try_recv().ok()).collect()
        }

        fn at(&self, x: u32, y: u32) -> (u16, u16) {
            let (w, h) = *self.viewer.shared.picture.lock().unwrap();
            position((x as i32, y as i32), (0, 0, w, h))
        }
    }

    fn xy(x: u32, y: u32) -> isize {
        (y << 16 | x) as isize
    }

    #[test]
    fn mouse_and_keyboard_reach_the_pc() {
        let mut it = Hidden::new();
        it.message(WM_MOUSEMOVE, 0, xy(300, 200));
        let moved = *it.hands.motions.borrow();
        assert_eq!((moved.at, moved.grabbed), (it.at(300, 200), false));
        it.message(WM_LBUTTONDOWN, 0, xy(301, 200));
        it.message(WM_XBUTTONUP, 2 << 16, xy(301, 200));
        it.message(WM_MOUSEWHEEL, (-240i16 as u16 as usize) << 16, 0);
        it.message(WM_MOUSEHWHEEL, 30 << 16, 0);
        it.key(0x41, 0x1E, true);
        it.message(WM_SYSKEYDOWN, 0x27, 1 | 0x4D << 16 | 1 << 24);
        let acts = it.acts();
        let [ToHost::Button { button: 0, down: true, motion }, ToHost::Wheel { x: 0, y: -240, .. }, ToHost::Wheel { x: 30, y: 0, .. }, a, right] = &acts[..] else {
            panic!("{acts:?}")
        };
        assert!(motion.at == it.at(301, 200) && motion.seq > moved.seq);
        assert_eq!(*a, ToHost::Key(InputKeyEvent { vk_code: 0x41, scan_code: 0x1E, pressed: true, extended: false }));
        assert_eq!(*right, ToHost::Key(InputKeyEvent { vk_code: 0x27, scan_code: 0x4D, pressed: true, extended: true }));
    }

    #[test]
    fn nothing_stays_pressed_when_the_user_goes_elsewhere() {
        let mut it = Hidden::new();
        it.key(0x11, 0x1D, true);
        it.message(WM_RBUTTONDOWN, 0, xy(100, 100));
        it.acts();
        it.message(WM_KILLFOCUS, 0, 0);
        let acts = it.acts();
        assert!(matches!(acts[..], [ToHost::Key(InputKeyEvent { scan_code: 0x1D, pressed: false, .. }), ToHost::Button { button: 1, down: false, .. }]), "{acts:?}");
        // Their real release comes later or never, and must not count twice.
        it.key(0x11, 0x1D, false);
        it.message(WM_RBUTTONUP, 0, xy(100, 100));
        assert_eq!(it.acts(), []);
    }

    #[test]
    fn hotkeys_stay_here() {
        let mut it = Hidden::new();
        let on = |it: &Hidden| it.viewer.shared.saved.lock().unwrap().prefs.immersive;
        let before = on(&it);
        it.key(0x11, 0x1D, true);
        it.key(0x10, 0x2A, true);
        it.key(0x49, 0x17, true);
        it.key(0x49, 0x17, false);
        assert_ne!(on(&it), before);
        let keys: Vec<_> = it.acts().into_iter().map(|a| if let ToHost::Key(k) = a { k.vk_code } else { 0 }).collect();
        assert_eq!(keys, [0x11, 0x10], "I was typed on the PC");
        it.key(0x44, 0x20, true);
        assert_eq!(it.acts(), [ToHost::SwitchMonitor]);
    }

    #[test]
    fn a_game_gets_movement_instead_of_positions() {
        let mut it = Hidden::new();
        it.message(WM_MOUSEMOVE, 0, xy(300, 200));
        let before = *it.hands.motions.borrow();
        it.viewer.tell(Order::Cursor(Cursor { visible: false, grabbed: true, at: (0, 0) }));
        it.message(WM_MOUSEMOVE, 0, xy(10, 20));
        assert_eq!(*it.hands.motions.borrow(), before, "a position was sent into the game");
        it.message(WM_LBUTTONDOWN, 0, xy(10, 20));
        assert!(matches!(it.acts()[..], [ToHost::Button { motion: Motion { grabbed: true, .. }, .. }]));
        // The game lets go: the mouse goes on where the PC has it.
        it.viewer.tell(Order::Cursor(Cursor { visible: true, grabbed: false, at: (40000, 1000) }));
        it.message(WM_LBUTTONUP, 0, xy(300, 200));
        assert!(matches!(it.acts()[..], [ToHost::Button { motion: Motion { grabbed: false, .. }, .. }]));
    }

    #[test]
    fn closing_the_window_ends_everything() {
        let mut it = Hidden::new();
        it.message(WM_CLOSE, 0, 0);
        assert_eq!(it.hands.acts.blocking_recv(), None);
        let it = Hidden::new();
        let window = HWND(it.viewer.window as _);
        drop(it.viewer);
        let start = std::time::Instant::now();
        while unsafe { IsWindow(window) }.as_bool() {
            assert!(start.elapsed().as_secs() < 5, "the window stayed");
        }
    }

    #[test]
    fn the_pc_learns_about_the_screen_here() {
        let it = Hidden::new();
        let hello = it.viewer.hello();
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        assert_eq!(hello.settings.size, Some((w as u16, h as u16)));
        assert!(hello.hz >= 24 && hello.tiles);
        let prefs = Prefs { size: crate::saved::Size::Keep, codec: None, ..Default::default() };
        assert_eq!(prefs.settings((1, 1), false).size, None);
    }
}
