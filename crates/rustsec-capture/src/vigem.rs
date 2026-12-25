//! A gamepad that only exists in software. Games take it for a real one. Needs the driver ViGEmBus.

use anyhow::{Context, Result};
use rustsec_protocol::wire::InputGamepadEvent;
use std::sync::atomic::{AtomicU16, Ordering::Relaxed};
use std::sync::Arc;
use vigem_rust::{Client, Ready, TargetHandle, X360Button, X360Report, Xbox360};

pub struct VirtualPad {
    pad: TargetHandle<Xbox360, Ready>,
    _bus: Client,
    rumble: Arc<AtomicU16>,
}

impl VirtualPad {
    pub fn plug_in() -> Result<Self> {
        let bus = Client::connect().context("the driver ViGEmBus is missing")?;
        let pad = bus.new_x360_target().plug()?.wait_for_ready()?;
        let (news, rumble) = (pad.register_notification()?, Arc::new(AtomicU16::new(0)));
        let now = rumble.clone();
        std::thread::spawn(move || {
            while let Ok(n) = news.recv() {
                now.store(u16::from_be_bytes([n.large_motor, n.small_motor]), Relaxed);
            }
        });
        Ok(Self { pad, _bus: bus, rumble })
    }

    pub fn update(&self, state: &InputGamepadEvent) {
        let mut report = X360Report::default();
        report.buttons = X360Button::from_bits_truncate(state.buttons);
        (report.left_trigger, report.right_trigger) = (state.left_trigger, state.right_trigger);
        (report.thumb_lx, report.thumb_ly) = (state.thumb_lx, state.thumb_ly);
        (report.thumb_rx, report.thumb_ry) = (state.thumb_rx, state.thumb_ry);
        let _ = self.pad.update(&report);
    }

    /// How strongly the game wants it to shake: the large and the small motor.
    pub fn rumble(&self) -> (u8, u8) {
        self.rumble.load(Relaxed).to_be_bytes().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Injector;
    use std::thread::sleep;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Input::XboxController::*;

    /// Run it by hand: `cargo test -p rustsec-capture -- --ignored gamepad`
    #[test]
    #[ignore = "plugs a gamepad into this PC for a moment"]
    fn games_see_the_gamepad_and_can_shake_it() {
        let state = |slot| {
            let mut state = XINPUT_STATE::default();
            (unsafe { XInputGetState(slot, &mut state) } == 0).then_some(state.Gamepad)
        };
        let taken: Vec<u32> = (0..4).filter(|s| state(*s).is_some()).collect();
        let mut pc = Injector::new(Box::new(|_| ()));
        let start = Instant::now();
        let held = InputGamepadEvent { buttons: 0x1000, left_trigger: 77, thumb_rx: -12345, ..Default::default() };
        pc.gamepad(&held).unwrap();
        println!("plugged in after {:?}", start.elapsed());
        let wait = |ready: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !ready() && start.elapsed() < Duration::from_secs(3) {
                sleep(Duration::from_millis(1));
            }
            println!("seen after {:?}", start.elapsed());
        };
        let new = || (0..4).filter(|s| !taken.contains(s)).find_map(|s| Some((s, state(s)?)));
        wait(&|| new().is_some());
        // Games only look at the state of a pad that has been there for a moment.
        wait(&|| new().is_some_and(|(_, g)| g.bLeftTrigger == 77));
        let (slot, seen) = new().expect("no game would see a gamepad");
        assert_eq!((seen.wButtons.0, seen.bLeftTrigger, seen.sThumbRX), (0x1000, 77, -12345));
        unsafe { XInputSetState(slot, &XINPUT_VIBRATION { wLeftMotorSpeed: 65535, wRightMotorSpeed: 0 }) };
        wait(&|| pc.rumble().0 == 255);
        assert_eq!(pc.rumble(), (255, 0));
        // The line is dead.
        pc.release();
        wait(&|| state(slot).is_some_and(|g| g.bLeftTrigger == 0));
        let left = state(slot).unwrap();
        assert_eq!((left.wButtons.0, left.bLeftTrigger, left.sThumbRX), (0, 0, 0), "the player runs on");
    }
}
