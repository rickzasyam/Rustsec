//! Passes on the gamepad at the viewer's side.

use rustsec_protocol::wire::{InputGamepadEvent, ToHost};
use std::thread::sleep;
use std::time::Duration;
use tokio::sync::mpsc::WeakUnboundedSender;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::XboxController::*;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// Windows does not say when something changes, it has to be asked. Asking for a gamepad that is not
/// there takes it a while.
const OFTEN: Duration = Duration::from_millis(4);
const SELDOM: Duration = Duration::from_secs(2);

/// Works until the window is closed. `shake` tells how strongly the game wants the gamepad to shake.
pub fn run(window: isize, acts: WeakUnboundedSender<ToHost>, shake: impl Fn() -> (u8, u8)) {
    let mut pad = Pad::default();
    while let Some(acts) = acts.upgrade() {
        let front = unsafe { GetForegroundWindow() } == HWND(window as _);
        let (news, wait) = pad.look(&ThisPc, front, shake());
        if let Some(state) = news {
            let _ = acts.send(ToHost::Gamepad(state));
        }
        drop(acts);
        sleep(wait);
    }
    pad.look(&ThisPc, false, (0, 0));
}

/// The gamepads of this PC. Tests plug in their own.
trait Pads {
    fn read(&self, slot: u32) -> Option<InputGamepadEvent>;
    fn shake(&self, slot: u32, power: (u8, u8));
}

struct ThisPc;

impl Pads for ThisPc {
    fn read(&self, slot: u32) -> Option<InputGamepadEvent> {
        let mut state = XINPUT_STATE::default();
        let found = unsafe { XInputGetState(slot, &mut state) } == 0;
        let pad = state.Gamepad;
        found.then_some(InputGamepadEvent {
            controller_index: 0,
            buttons: pad.wButtons.0,
            left_trigger: pad.bLeftTrigger,
            right_trigger: pad.bRightTrigger,
            thumb_lx: pad.sThumbLX,
            thumb_ly: pad.sThumbLY,
            thumb_rx: pad.sThumbRX,
            thumb_ry: pad.sThumbRY,
        })
    }

    fn shake(&self, slot: u32, (large, small): (u8, u8)) {
        // 255 becomes 65535.
        let power = XINPUT_VIBRATION { wLeftMotorSpeed: u16::from(large) * 257, wRightMotorSpeed: u16::from(small) * 257 };
        unsafe { XInputSetState(slot, &power) };
    }
}

// shortcut: only the first gamepad, more when two people play from one laptop
#[derive(Default)]
struct Pad {
    slot: Option<u32>,
    /// What the PC was told last.
    told: InputGamepadEvent,
    shaking: (u8, u8),
}

impl Pad {
    /// News for the PC, and when to look again. `front` means that the window is being used.
    fn look(&mut self, pads: &impl Pads, front: bool, shake: (u8, u8)) -> (Option<InputGamepadEvent>, Duration) {
        let read = |slot| Some((slot, pads.read(slot)?));
        let Some((slot, state)) = self.slot.and_then(read).or_else(|| (0..4).find_map(read)) else {
            *self = Self { told: self.told, ..Self::default() };
            return (self.tell(InputGamepadEvent::default()), SELDOM);
        };
        self.slot = Some(slot);
        let (state, power) = if front { (state, shake) } else { Default::default() };
        if std::mem::replace(&mut self.shaking, power) != power {
            pads.shake(slot, power);
        }
        (self.tell(state), OFTEN)
    }

    fn tell(&mut self, state: InputGamepadEvent) -> Option<InputGamepadEvent> {
        (std::mem::replace(&mut self.told, state) != state).then_some(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Desk {
        /// What is plugged in where.
        pad: Option<(u32, InputGamepadEvent)>,
        shaken: RefCell<Vec<(u32, (u8, u8))>>,
    }

    impl Pads for Desk {
        fn read(&self, slot: u32) -> Option<InputGamepadEvent> {
            self.pad.filter(|p| p.0 == slot).map(|p| p.1)
        }

        fn shake(&self, slot: u32, power: (u8, u8)) {
            self.shaken.borrow_mut().push((slot, power));
        }
    }

    fn holding(buttons: u16) -> InputGamepadEvent {
        InputGamepadEvent { buttons, left_trigger: 200, thumb_lx: -9000, ..Default::default() }
    }

    #[test]
    fn a_game_gets_the_gamepad_as_long_as_the_window_is_used() {
        let (mut desk, mut pad) = (Desk::default(), Pad::default());
        let (news, wait) = pad.look(&desk, true, (0, 0));
        assert!(news.is_none() && wait >= Duration::from_secs(1), "Windows takes long to say that there is none");

        desk.pad = Some((2, holding(1)));
        let (news, wait) = pad.look(&desk, true, (0, 0));
        assert!(news == Some(holding(1)) && wait <= Duration::from_millis(5));
        assert_eq!(pad.look(&desk, true, (0, 0)).0, None, "nothing has changed");
        desk.pad = Some((2, holding(3)));
        assert_eq!(pad.look(&desk, true, (0, 0)).0, Some(holding(3)));

        assert_eq!(pad.look(&desk, false, (0, 0)).0, Some(Default::default()), "the pad is for another program now");
        assert_eq!(pad.look(&desk, false, (0, 0)).0, None);
        assert_eq!(pad.look(&desk, true, (0, 0)).0, Some(holding(3)));

        desk.pad = None;
        assert_eq!(pad.look(&desk, true, (0, 0)).0, Some(Default::default()), "a pad without batteries runs on forever");
        desk.pad = Some((0, holding(8)));
        assert_eq!(pad.look(&desk, true, (0, 0)).0, Some(holding(8)), "another one takes over");
    }

    #[test]
    fn the_gamepad_shakes_only_while_the_game_wants_it() {
        let desk = Desk { pad: Some((1, holding(0))), ..Default::default() };
        let mut pad = Pad::default();
        for (front, shake) in [(true, (0, 0)), (true, (255, 9)), (true, (255, 9)), (false, (255, 9)), (true, (255, 9)), (true, (0, 0))] {
            pad.look(&desk, front, shake);
        }
        assert_eq!(desk.shaken.take(), [(1, (255, 9)), (1, (0, 0)), (1, (255, 9)), (1, (0, 0))]);
    }
}
