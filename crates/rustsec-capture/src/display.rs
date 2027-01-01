//! Gives a monitor another size for as long as somebody watches it.

use std::mem::size_of;
use windows::core::PCWSTR;
use windows::Win32::Graphics::Gdi::*;

/// Puts the monitor back the way it was when it is dropped.
#[derive(Default)]
pub struct Resized {
    asked: Option<([u16; 32], Option<(u16, u16)>)>,
    changed: Option<[u16; 32]>,
}

/// The largest size that fits in `within`. There the fastest that is a multiple of the viewer's rate,
/// or else some pictures stay on the viewer's screen longer than others.
fn best(modes: impl Iterator<Item = DEVMODEW>, within: (u16, u16), hz: u16) -> Option<DEVMODEW> {
    let in_step = |rate: u32| {
        let times = (rate as f32 / f32::from(hz)).round();
        // Windows calls 59.94 Hz 59.
        times >= 1.0 && (rate as f32 - times * f32::from(hz)).abs() <= 2.0
    };
    modes
        .filter(|m| m.dmBitsPerPel == 32 && m.dmPelsWidth <= within.0.into() && m.dmPelsHeight <= within.1.into())
        .max_by_key(|m| (m.dmPelsWidth * m.dmPelsHeight, in_step(m.dmDisplayFrequency), m.dmDisplayFrequency))
}

fn mode(monitor: PCWSTR, which: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    let found = unsafe { EnumDisplaySettingsW(monitor, which, &mut mode) }.as_bool();
    mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    found.then_some(mode)
}

fn modes(monitor: PCWSTR) -> impl Iterator<Item = DEVMODEW> {
    (0..).map_while(move |i| mode(monitor, ENUM_DISPLAY_SETTINGS_MODE(i)))
}

impl Resized {
    /// Gives the monitor of this name the best size and rate for a viewer's screen; `None` puts it back.
    /// Asks for it only once, because a game may want another size. Returns whether anything changed.
    pub fn resize(&mut self, monitor: [u16; 32], within: Option<(u16, u16)>, hz: u16) -> bool {
        if self.asked.replace((monitor, within)) == Some((monitor, within)) {
            return false;
        }
        let moved = self.changed.is_some_and(|m| m != monitor) && self.restore();
        let name = PCWSTR(monitor.as_ptr());
        let Some(wanted) = within.and_then(|within| best(modes(name), within, hz)) else { return self.restore() || moved };
        let what = |m: &DEVMODEW| (m.dmPelsWidth, m.dmPelsHeight, m.dmDisplayFrequency);
        if mode(name, ENUM_CURRENT_SETTINGS).is_some_and(|m| what(&m) == what(&wanted)) {
            return moved;
        }
        // CDS_FULLSCREEN: for now only, Windows keeps the user's own choice.
        let done = unsafe { ChangeDisplaySettingsExW(name, Some(&wanted), None, CDS_FULLSCREEN, None) } == DISP_CHANGE_SUCCESSFUL;
        if done {
            self.changed = Some(monitor);
        }
        done || moved
    }

    fn restore(&mut self) -> bool {
        let Some(monitor) = self.changed.take() else { return false };
        unsafe { ChangeDisplaySettingsExW(PCWSTR(monitor.as_ptr()), None, None, CDS_TYPE(0), None) };
        true
    }
}

impl Drop for Resized {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Puts back what a crashed session left behind.
pub fn restore_all() {
    unsafe { ChangeDisplaySettingsExW(None, None, None, CDS_TYPE(0), None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(w: u32, h: u32, hz: u32, bits: u32) -> DEVMODEW {
        DEVMODEW { dmPelsWidth: w, dmPelsHeight: h, dmDisplayFrequency: hz, dmBitsPerPel: bits, ..Default::default() }
    }

    #[test]
    fn the_pc_takes_the_size_that_the_viewer_can_show_pixel_by_pixel() {
        let monitor = [mode(1280, 720, 60, 32), mode(1920, 1080, 60, 32), mode(1920, 1080, 164, 32), mode(1920, 1080, 240, 16), mode(1600, 1200, 60, 32), mode(2560, 1440, 164, 32)];
        let pick = |within| best(monitor.into_iter(), within, 164).map(|m| (m.dmPelsWidth, m.dmPelsHeight, m.dmDisplayFrequency));
        assert_eq!(pick((1920, 1080)), Some((1920, 1080, 164)));
        assert_eq!(pick((1920, 1200)), Some((1920, 1080, 164)), "a laptop with a taller screen");
        assert_eq!(pick((2400, 1080)), Some((1920, 1080, 164)), "a phone");
        assert_eq!(pick((3840, 2160)), Some((2560, 1440, 164)));
        assert_eq!(pick((800, 600)), None);
    }

    #[test]
    fn the_screen_keeps_step_with_the_viewer() {
        let monitor = [59, 60, 100, 119, 120, 144, 165].map(|hz| mode(1920, 1080, hz, 32));
        let pick = |hz| best(monitor.into_iter(), (1920, 1080), hz).unwrap().dmDisplayFrequency;
        assert_eq!(pick(60), 120, "every second picture, instead of sometimes the second and sometimes the third");
        assert_eq!(pick(59), 120, "59.94 in truth");
        assert_eq!([pick(120), pick(144), pick(165), pick(50)], [120, 144, 165, 100]);
        assert_eq!([pick(90), pick(240)], [165, 165], "no match: as fast as possible");
    }

    #[test]
    fn this_monitor_can_do_what_is_picked() {
        let main = PCWSTR::null();
        for laptop in [(1366, 768), (1600, 900), (1920, 1080), (1920, 1200), (2560, 1440), (2880, 1800)] {
            let Some(picked) = best(modes(main), laptop, 60) else { return };
            println!("{laptop:?} gets {}x{} at {} Hz", picked.dmPelsWidth, picked.dmPelsHeight, picked.dmDisplayFrequency);
            // Only asks, the monitor stays as it is.
            assert_eq!(unsafe { ChangeDisplaySettingsExW(main, Some(&picked), None, CDS_TEST, None) }, DISP_CHANGE_SUCCESSFUL);
        }
    }
}
