//! Plays the viewer's mouse, keys and gamepad on this PC.

use crate::rights::{outranked, raise};
use crate::vigem::VirtualPad;
use anyhow::Result;
use rustsec_protocol::wire::{InputGamepadEvent, InputKeyEvent, Move};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, XBUTTON1, XBUTTON2,
};

/// Carries out one piece of input.
pub type Play = Box<dyn FnMut(INPUT) + Send>;

/// Everything still held down is let go when this is dropped, so a lost connection leaves no
/// stuck key behind.
pub struct Injector {
    play: Play,
    /// Whether the window at a pixel belongs to an administrator, so that Windows ignores clicks on it.
    /// Without a pixel: the window in front. Then Windows ignores everything.
    pub deaf: Box<dyn Fn(Option<(i32, i32)>) -> bool + Send>,
    /// Puts the window at a pixel in front, or the desktop.
    pub raise: Box<dyn Fn(Option<(i32, i32)>) + Send>,
    screen: RECT,
    /// The last place the viewer pointed at.
    at: Option<(i32, i32)>,
    /// What Windows believes to be held down.
    keys: Vec<InputKeyEvent>,
    buttons: Vec<u8>,
    /// Some of it was let go of while Windows did not listen.
    stuck: bool,
    /// The outer one is empty until the viewer uses a gamepad, the inner one if this PC cannot have any.
    gamepad: Option<Option<VirtualPad>>,
}

impl Default for Injector {
    fn default() -> Self {
        let mut real = Self::new(Box::new(|input| unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }));
        real.deaf = Box::new(outranked);
        real.raise = Box::new(raise);
        real
    }
}

impl Injector {
    pub fn new(play: Play) -> Self {
        Self { play, deaf: Box::new(|_| false), raise: Box::new(|_| {}), screen: RECT::default(), at: None, keys: vec![], buttons: vec![], stuck: false, gamepad: None }
    }

    /// The shared screen's place on the desktop.
    pub fn set_screen(&mut self, screen: RECT) {
        self.screen = screen;
    }

    fn mouse(&mut self, flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) {
        let mi = MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, ..Default::default() };
        (self.play)(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } });
    }

    pub fn mouse_move(&mut self, to: Move) {
        match to {
            Move::By(x, y) => self.mouse(MOUSEEVENTF_MOVE, x, y, 0),
            Move::To(x, y) => {
                let to = self.pixel(x, y);
                self.at = Some(to);
                self.jump(to);
            }
        }
    }

    fn jump(&mut self, (x, y): (i32, i32)) {
        let [left, top, width, height] =
            [SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN].map(|m| unsafe { GetSystemMetrics(m) });
        self.mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            to_desktop_units(x - left, width),
            to_desktop_units(y - top, height),
            0,
        );
    }

    /// Whether Windows ignores what the viewer does now.
    pub fn ignored(&self) -> bool {
        (self.deaf)(None) || self.at.is_some_and(|at| (self.deaf)(Some(at)))
    }

    /// Whether Windows will hear of this press or release.
    fn heard(&mut self, down: bool) -> bool {
        if (self.deaf)(None) {
            self.stuck |= !down;
            return false;
        }
        if std::mem::take(&mut self.stuck) {
            // shortcut: lets go of a key that is still held as well, remember the lost ones if that disturbs.
            self.release();
        }
        true
    }

    /// Moves by the way from the last position to this one. A game that has hidden the pointer
    /// would take a jump to a position for a wild turn of the head.
    pub fn push(&mut self, x: u16, y: u16) {
        let to = self.pixel(x, y);
        let from = self.at.replace(to).unwrap_or(to);
        if from != to {
            self.mouse(MOUSEEVENTF_MOVE, to.0 - from.0, to.1 - from.1, 0);
        }
    }

    /// Where a pixel of the desktop lies on the shared screen; the way back from [`Move::To`].
    pub fn at(&self, pixel: (i32, i32)) -> (u16, u16) {
        let along = |p: i32, from: i32, to: i32| {
            let size = i64::from(to - from).max(1);
            ((i64::from(p - from).clamp(0, size - 1) * 65536 + 32768) / size) as u16
        };
        (along(pixel.0, self.screen.left, self.screen.right), along(pixel.1, self.screen.top, self.screen.bottom))
    }

    fn pixel(&self, x: u16, y: u16) -> (i32, i32) {
        let along = |at: u16, from: i32, to: i32| from + (i64::from(at) * i64::from(to - from) / 65536) as i32;
        (along(x, self.screen.left, self.screen.right), along(y, self.screen.top, self.screen.bottom))
    }

    pub fn button(&mut self, button: u8, down: bool) {
        let (press, release, data) = match button {
            0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            1 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            2 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            3 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1),
            4 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2),
            _ => return,
        };
        if let Some(at) = self.at.filter(|at| down && (self.deaf)(None) && !(self.deaf)(Some(*at))) {
            // Windows has ignored the way to this place too.
            (self.raise)(Some(at));
            self.jump(at);
        }
        if !self.heard(down) {
            return;
        }
        self.buttons.retain(|b| *b != button);
        if down {
            self.buttons.push(button);
        }
        self.mouse(if down { press } else { release }, 0, 0, data.into());
    }

    /// 120 is one notch.
    pub fn wheel(&mut self, x: i16, y: i16) {
        if x != 0 {
            self.mouse(MOUSEEVENTF_HWHEEL, 0, 0, x.into());
        }
        if y != 0 {
            self.mouse(MOUSEEVENTF_WHEEL, 0, 0, y.into());
        }
    }

    pub fn key(&mut self, key: InputKeyEvent) {
        if key.pressed && [VK_LWIN, VK_RWIN].contains(&VIRTUAL_KEY(key.vk_code)) && (self.deaf)(None) {
            // The way out if that window fills the screen.
            (self.raise)(None);
        }
        if !self.heard(key.pressed) {
            return;
        }
        self.keys.retain(|k| (k.scan_code, k.vk_code, k.extended) != (key.scan_code, key.vk_code, key.extended));
        if key.pressed {
            self.keys.push(key);
        }
        let mut flags = KEYBD_EVENT_FLAGS(0);
        for (on, flag) in [
            (key.scan_code != 0, KEYEVENTF_SCANCODE),
            (!key.pressed, KEYEVENTF_KEYUP),
            (key.extended, KEYEVENTF_EXTENDEDKEY),
        ] {
            if on {
                flags |= flag;
            }
        }
        // Games read the physical key (scan code); phones only know the key's meaning.
        let vk = if key.scan_code != 0 { 0 } else { key.vk_code };
        let ki = KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: key.scan_code, dwFlags: flags, ..Default::default() };
        (self.play)(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } });
    }

    /// Lets go of everything that is held down.
    pub fn release(&mut self) {
        if !(self.keys.is_empty() && self.buttons.is_empty()) && (self.deaf)(None) {
            // Later nobody may be here to let go of them.
            (self.raise)(None);
        }
        if self.heard(false) {
            for key in std::mem::take(&mut self.keys) {
                self.key(InputKeyEvent { pressed: false, ..key });
            }
            for button in std::mem::take(&mut self.buttons) {
                self.button(button, false);
            }
        }
        self.gamepad.iter().flatten().for_each(|pad| pad.update(&InputGamepadEvent::default()));
    }

    /// The virtual gamepad is plugged in when the viewer first uses one. Only that time it can fail.
    pub fn gamepad(&mut self, state: &InputGamepadEvent) -> Result<()> {
        if self.gamepad.is_none() {
            self.gamepad = Some(None);
            self.gamepad = Some(Some(VirtualPad::plug_in()?));
        }
        self.gamepad.iter().flatten().for_each(|pad| pad.update(state));
        Ok(())
    }

    pub fn rumble(&self) -> (u8, u8) {
        self.gamepad.iter().flatten().next().map_or((0, 0), |pad| pad.rumble())
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release();
    }
}

/// Windows counts mouse positions in 65536ths of the whole desktop and rounds down.
fn to_desktop_units(pixel: i32, size: i32) -> i32 {
    ((pixel as i64 * 65536 + size as i64 - 1) / size.max(1) as i64) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::{Arc, Mutex};

    fn recorder() -> (Injector, Arc<Mutex<Vec<INPUT>>>) {
        let played = Arc::new(Mutex::new(vec![]));
        let to = played.clone();
        (Injector::new(Box::new(move |i| to.lock().unwrap().push(i))), played)
    }

    fn key(scan_code: u16, pressed: bool) -> InputKeyEvent {
        InputKeyEvent { vk_code: 0x41, scan_code, pressed, extended: false }
    }

    #[test]
    fn every_pixel_can_be_hit_exactly() {
        for size in [1366, 1920, 2560, 4480, 7680] {
            for pixel in 0..size {
                let units = to_desktop_units(pixel, size) as i64;
                assert_eq!((units * size as i64 / 65536) as i32, pixel, "{size}");
            }
        }
    }

    #[test]
    fn nothing_stays_pressed_after_the_viewer_is_gone() {
        let (mut pc, played) = recorder();
        pc.key(key(30, true));
        pc.key(key(30, true)); // held down, repeating
        pc.key(key(42, true));
        pc.key(key(42, false));
        pc.button(0, true);
        pc.button(4, true);
        pc.button(4, false);
        played.lock().unwrap().clear();
        drop(pc);
        let played = played.lock().unwrap();
        let ups: Vec<_> = played
            .iter()
            .map(|i| unsafe {
                if i.r#type == INPUT_KEYBOARD {
                    (i.Anonymous.ki.wScan, i.Anonymous.ki.dwFlags.0)
                } else {
                    (0, i.Anonymous.mi.dwFlags.0)
                }
            })
            .collect();
        assert_eq!(ups, vec![(30, (KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP).0), (0, MOUSEEVENTF_LEFTUP.0)]);
    }

    /// While the window of an administrator is in front, Windows hears nothing. Here it covers the left half.
    #[test]
    fn there_is_a_way_past_the_window_of_an_administrator() {
        let (heard, deaf) = (Arc::new(Mutex::new(vec![])), Arc::new(AtomicBool::new(false)));
        let (to, front) = (heard.clone(), deaf.clone());
        let mut pc = Injector::new(Box::new(move |i| if !front.load(Relaxed) { to.lock().unwrap().push(i) }));
        let (front, other) = (deaf.clone(), deaf.clone());
        pc.deaf = Box::new(move |place| place.map_or_else(|| front.load(Relaxed), |at| at.0 < 500));
        pc.raise = Box::new(move |_| other.store(false, Relaxed));
        pc.set_screen(RECT { left: 0, top: 0, right: 1000, bottom: 500 });

        // The press brings that window to the front, so Windows never hears that it is over.
        pc.mouse_move(Move::To(0, 0));
        pc.key(key(29, true));
        pc.button(0, true);
        deaf.store(true, Relaxed);
        pc.key(key(29, true)); // held down, repeating
        pc.key(key(29, false));
        pc.button(0, false);
        pc.button(1, true);
        pc.button(1, false);
        assert!(deaf.load(Relaxed), "it covers this place");
        heard.lock().unwrap().clear();

        pc.mouse_move(Move::To(32768, 0));
        pc.button(0, true);
        pc.button(0, false);
        let heard = || -> Vec<_> {
            std::mem::take(&mut *heard.lock().unwrap()).iter().map(|i| unsafe {
                if i.r#type == INPUT_KEYBOARD { (i.Anonymous.ki.wScan.into(), i.Anonymous.ki.dwFlags.0) } else { (0, i.Anonymous.mi.dwFlags.0) }
            }).collect()
        };
        let (way, up) = ((MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK).0, (KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP).0);
        // First away from that window: let go of there, the old press would still count.
        assert_eq!(heard(), [(0, way), (29, up), (0, MOUSEEVENTF_LEFTUP.0), (0, MOUSEEVENTF_LEFTDOWN.0), (0, MOUSEEVENTF_LEFTUP.0)]);

        // It may fill the whole screen.
        deaf.store(true, Relaxed);
        pc.key(InputKeyEvent { vk_code: VK_LWIN.0, ..key(91, true) });
        assert_eq!(heard(), [(91, KEYEVENTF_SCANCODE.0)]);
        // Nobody is left to let go of it later.
        deaf.store(true, Relaxed);
        drop(pc);
        assert_eq!(heard(), [(91, up)]);
    }

    #[test]
    fn the_pointer_is_found_on_the_shared_screen() {
        let (mut pc, _) = recorder();
        pc.set_screen(RECT { left: -1366, top: 100, right: 0, bottom: 868 });
        for (x, y) in [(-1366, 100), (-1000, 500), (-1, 867)] {
            let at = pc.at((x, y));
            assert_eq!(pc.pixel(at.0, at.1), (x, y));
        }
        assert_eq!(pc.at((5000, -5000)), pc.at((-1, 100)), "on another monitor");
    }

    #[test]
    fn a_hidden_pointer_is_pushed_and_never_jumps() {
        let (mut pc, played) = recorder();
        pc.set_screen(RECT { left: 100, top: 0, right: 1100, bottom: 500 });
        pc.push(1000, 1000);
        assert_eq!(played.lock().unwrap().len(), 0, "from where?");
        pc.mouse_move(Move::To(32768, 32768));
        pc.push(32768 + 656, 32768 - 1310); // 10 pixels of 1000, and 10 of 500
        pc.push(32768 + 656, 32768 - 1310);
        let played: Vec<_> = played.lock().unwrap().iter().map(|i| unsafe { i.Anonymous.mi }).collect();
        assert_eq!(played.len(), 2);
        assert_eq!((played[1].dwFlags, played[1].dx, played[1].dy), (MOUSEEVENTF_MOVE, 10, -10));
    }

    #[test]
    fn side_buttons_and_both_wheels_arrive() {
        let (mut pc, played) = recorder();
        pc.button(3, true);
        pc.wheel(-120, 0);
        pc.wheel(0, 30);
        let mice: Vec<_> = played.lock().unwrap().iter().map(|i| unsafe { (i.Anonymous.mi.dwFlags, i.Anonymous.mi.mouseData as i32) }).collect();
        assert_eq!(mice, vec![(MOUSEEVENTF_XDOWN, 1), (MOUSEEVENTF_HWHEEL, -120), (MOUSEEVENTF_WHEEL, 30)]);
    }
}
