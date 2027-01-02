//! Rustsec: your PC from anywhere, for work and for games.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(test)]
mod bench;
mod client;
mod clip;
mod feed;
mod gui;
mod home;
mod host;
mod log;
mod menu;
mod pad;
#[cfg(test)]
mod painted;
mod painter;
mod saved;
mod sound;
mod updater;
mod viewer;

use anyhow::{bail, Result};
use rustsec_capture::rights::{admin, only_raises, start_as_admin};
use std::time::Duration;
use windows::core::{w, Owned, HSTRING};
use windows::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, MessageBoxW, SetForegroundWindow, ShowWindow, MB_ICONERROR, SW_RESTORE};

fn main() {
    if let Err(e) = start() {
        tracing::error!("{e:#}");
        unsafe { MessageBoxW(None, &HSTRING::from(format!("{e:#}")), w!("Rustsec"), MB_ICONERROR) };
    }
}

fn start() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if only_raises(&args) {
        return Ok(());
    }
    let folder = saved::folder()?;
    let wanted = saved::Saved::load(folder.join("account.json")).is_some_and(|s| s.as_admin);
    let tried = hand_over(&args, wanted, admin()).map(|args| start_as_admin(&args));
    if let Some(Ok(())) = tried {
        return Ok(());
    }
    let Some(only) = only_one()? else { return Ok(()) };
    log::start(&folder)?;
    tracing::info!("Rustsec {} starts, administrator: {:?}", updater::CURRENT_VERSION_NAME, admin());
    if let Some(Err(e)) = tried {
        tracing::warn!("Windows did not let Rustsec be administrator: {e:#}");
    }
    updater::clean_up();
    // Windows counts in real pixels from here on. It has to, before anything asks for a size.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    rustsec_capture::be_quick();
    rustsec_capture::display::restore_all();
    if gui::run(args.iter().any(|a| a == "--minimized"))? {
        drop(only);
        updater::restart()?;
    }
    Ok(())
}

/// Was started by another one that was not administrator.
const AGAIN: &str = "--again";

/// What to hand over when this program starts itself once more to become administrator. It does so only
/// once: Windows may say yes and still not do it.
fn hand_over(args: &[String], wanted: bool, admin: Option<bool>) -> Option<String> {
    let tried = args.iter().any(|a| a == AGAIN);
    (wanted && admin == Some(false) && !tried).then(|| [args, &[AGAIN.into()]].concat().join(" "))
}

/// Two of them would fight over the port and the screen, so the second one only shows the first.
fn only_one() -> Result<Option<Owned<HANDLE>>> {
    unsafe {
        // One without a window is just saying goodbye.
        for _ in 0..80 {
            match CreateMutexW(None, false, w!("Rustsec")).map(|m| Owned::new(m)) {
                Ok(mutex) if WaitForSingleObject(*mutex, 100) != WAIT_TIMEOUT => return Ok(Some(mutex)),
                Ok(_) => {}
                // The first one runs as administrator, and this one does not.
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
            if let Ok(window) = FindWindowW(w!("Window Class"), w!("Rustsec")) {
                let _ = ShowWindow(window, SW_RESTORE);
                let _ = SetForegroundWindow(window);
                return Ok(None);
            }
        }
    }
    bail!("Rustsec is already running, but does not react. End it in the Task Manager and try again.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_asks_windows_once_to_be_administrator() {
        let hidden = ["--minimized".to_string()];
        let args = hand_over(&hidden, true, Some(false)).expect("it stays as it is");
        assert!(args.starts_with("--minimized "), "the window would pop up at every start of Windows: {args}");
        let again: Vec<String> = args.split(' ').map(Into::into).collect();
        assert_eq!(hand_over(&again, true, Some(false)), None, "it would start forever");
        assert_eq!(hand_over(&hidden, true, Some(true)), None);
        assert_eq!(hand_over(&hidden, true, None), None, "another user would have to sign in");
        assert_eq!(hand_over(&hidden, false, Some(false)), None, "nobody asked for it");
    }
}
