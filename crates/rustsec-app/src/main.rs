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
    let Some(only) = only_one()? else { return Ok(()) };
    log::start(&saved::folder()?)?;
    tracing::info!("Rustsec {} starts", updater::CURRENT_VERSION_NAME);
    updater::clean_up();
    // Windows counts in real pixels from here on. It has to, before anything asks for a size.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    rustsec_capture::be_quick();
    rustsec_capture::display::restore_all();
    if gui::run(std::env::args().any(|a| a == "--minimized"))? {
        drop(only);
        updater::restart()?;
    }
    Ok(())
}

/// Two of them would fight over the port and the screen, so the second one only shows the first.
fn only_one() -> Result<Option<Owned<HANDLE>>> {
    unsafe {
        let mutex = Owned::new(CreateMutexW(None, false, w!("Rustsec"))?);
        // One without a window is just saying goodbye.
        for _ in 0..80 {
            if WaitForSingleObject(*mutex, 100) != WAIT_TIMEOUT {
                return Ok(Some(mutex));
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
