pub mod audio_wasapi;
pub mod canvas;
pub mod clipboard;
pub mod display;
pub mod dxgi;
pub mod gpu;
pub mod gpu_convert;
pub mod hw_decoder;
pub mod hw_encoder;
pub mod input;
pub mod rights;
pub mod room;
pub mod scene;
pub mod tiles;
pub mod vigem;

/// Keeps delays short while a game needs every core: Rustsec's small jobs go first, and its threads
/// can sleep for single milliseconds instead of 15, even while the window is covered.
pub fn be_quick() {
    use windows::Win32::Media::timeBeginPeriod;
    use windows::Win32::System::Threading::*;
    let exact = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    unsafe {
        // Without it, a busy processor makes pictures three times as late and drops half of them.
        let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
        timeBeginPeriod(1);
        // Fails on Windows 10, which does not take the milliseconds away in the first place.
        let _ = SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, std::ptr::from_ref(&exact).cast(), size_of_val(&exact) as u32);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetPriorityClass, HIGH_PRIORITY_CLASS};

    #[test]
    fn it_goes_first_when_a_game_needs_every_core() {
        super::be_quick();
        assert_eq!(unsafe { GetPriorityClass(GetCurrentProcess()) }, HIGH_PRIORITY_CLASS.0);
        let start = Instant::now();
        (0..20).for_each(|_| std::thread::sleep(Duration::from_millis(1)));
        assert!(start.elapsed() < Duration::from_millis(100), "a nap of 1 ms takes {:?}", start.elapsed() / 20);
    }
}
