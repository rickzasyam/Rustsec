//! Looks for a newer Rustsec on GitHub and puts it in the place of this one.

use anyhow::{anyhow, ensure, Context, Result};
use serde::Deserialize;
use std::io::Write;
use std::process::Command;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_FLUSH};

pub const CURRENT_VERSION_CODE: u32 = 22;
pub const CURRENT_VERSION_NAME: &str = "0.3.2";

const NEWS: &str = "https://github.com/rickzasyam/Rustsec/releases/download/windows-latest/version-win.json";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    version_code: u32,
    pub version_name: String,
    exe_url: String,
}

/// How far the update is.
#[derive(Clone, Default)]
pub enum Update {
    #[default]
    Nothing,
    Checking,
    Latest,
    Ready(Release),
    /// Which part has arrived, from 0 to 1.
    Loading(f32),
    /// In place, waiting for a restart.
    Installed,
    Failed(String),
}

/// A newer version, if there is one.
pub fn check() -> Result<Option<Release>> {
    let mut news = vec![];
    // The question mark keeps servers on the way from handing out yesterday's news.
    let now = std::time::UNIX_EPOCH.elapsed()?.as_secs();
    winhttp_get(&format!("{NEWS}?t={now}"), |piece, _, _| {
        news.extend_from_slice(piece);
        Ok(())
    })?;
    newer(&news)
}

fn newer(news: &[u8]) -> Result<Option<Release>> {
    // Windows PowerShell writes an invisible mark in front.
    let release: Release = serde_json::from_slice(news.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(news))?;
    Ok(Some(release).filter(|r| r.version_code > CURRENT_VERSION_CODE))
}

/// Downloads the new version and swaps it in. It takes over at the next start.
pub fn install(release: &Release, progress: impl Fn(f32)) -> Result<()> {
    let exe = std::env::current_exe()?;
    let (new, old) = (exe.with_extension("exe.new"), exe.with_extension("exe.old"));
    let (mut file, mut start) = (std::fs::File::create(&new)?, vec![]);
    winhttp_get(&release.exe_url, |piece, arrived, all| {
        if start.len() < 2 {
            start.extend_from_slice(piece);
        }
        progress(arrived as f32 / all.max(arrived) as f32);
        Ok(file.write_all(piece)?)
    })?;
    file.sync_all()?;
    drop(file);
    ensure!(start.starts_with(b"MZ"), "what arrived is not a program");
    let _ = std::fs::remove_file(&old);
    // Windows lets a running program be renamed, but not replaced.
    std::fs::rename(&exe, &old)?;
    std::fs::rename(&new, &exe).inspect_err(|_| _ = std::fs::rename(&old, &exe))?;
    Ok(())
}

pub fn restart() -> Result<()> {
    Command::new(std::env::current_exe()?).spawn()?;
    Ok(())
}

/// Removes what an update left behind.
pub fn clean_up() {
    if let Ok(exe) = std::env::current_exe() {
        if exe.with_extension("exe.old").exists() {
            // Windows remembers the logo of a program that has a shortcut, and would show the old one on the taskbar.
            unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_FLUSH, None, None) };
        }
        for rest in ["exe.old", "exe.new"] {
            let _ = std::fs::remove_file(exe.with_extension(rest));
        }
    }
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0) };
    }
}

/// Fetches a file the way Windows does it, so that a company's proxy settings count here too.
/// `on_chunk` gets each piece, how much has arrived and how much there is (0 if unknown).
fn winhttp_get(url: &str, mut on_chunk: impl FnMut(&[u8], u64, u64) -> Result<()>) -> Result<()> {
    use windows::Win32::Networking::WinHttp::{
        WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_STATUS_CODE,
    };

    let (host, path) = url.strip_prefix("https://").and_then(|rest| rest.split_once('/')).context("not a safe address")?;
    let agent = HSTRING::from(format!("Rustsec-Windows/{CURRENT_VERSION_NAME}"));
    let (host_w, path_w) = (HSTRING::from(host), HSTRING::from(format!("/{path}")));

    unsafe {
        let h_session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h_session.is_null() {
            return Err(anyhow!("WinHttpOpen failed"));
        }
        let session = WinHttpHandle(h_session);
        let _ = WinHttpSetTimeouts(session.0, 8_000, 10_000, 15_000, 30_000);

        let h_connect = WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0);
        if h_connect.is_null() {
            return Err(anyhow!("WinHttpConnect failed for {host}"));
        }
        let connect = WinHttpHandle(h_connect);

        let h_req = WinHttpOpenRequest(
            connect.0,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if h_req.is_null() {
            return Err(anyhow!("WinHttpOpenRequest failed"));
        }
        let req = WinHttpHandle(h_req);

        WinHttpSendRequest(req.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())?;

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let mut hdr_idx = 0u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut _),
            &mut status_len,
            &mut hdr_idx,
        )?;
        if !(200..=299).contains(&status_code) {
            return Err(anyhow!("HTTP {status_code}"));
        }

        let mut content_len: u64 = 0;
        let mut cl_size = std::mem::size_of::<u64>() as u32;
        let mut cl_idx = 0u32;
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
            PCWSTR::null(),
            Some(&mut content_len as *mut u64 as *mut _),
            &mut cl_size,
            &mut cl_idx,
        );

        let mut buf = vec![0u8; 32 * 1024];
        let mut downloaded = 0u64;

        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(req.0, &mut avail)?;
            if avail == 0 {
                break;
            }
            let to_read = (avail as usize).min(buf.len()) as u32;
            let mut read = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, to_read, &mut read)?;
            if read == 0 {
                break;
            }
            downloaded += read as u64;
            on_chunk(&buf[..read as usize], downloaded, content_len)?;
        }
        ensure!(content_len == 0 || downloaded == content_len, "only {downloaded} of {content_len} bytes arrived");
    }

    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_version_counts() {
        let news = |code: u32| format!("\u{feff}{{\"versionCode\": {code}, \"versionName\": \"9.9\", \"exeUrl\": \"https://x/y\", \"notes\": \"\"}}");
        assert!(newer(news(CURRENT_VERSION_CODE).as_bytes()).unwrap().is_none());
        assert_eq!(newer(news(CURRENT_VERSION_CODE + 1).as_bytes()).unwrap().unwrap().version_name, "9.9");
        assert!(newer(b"<html>").is_err());
    }

    /// `cargo test -p rustsec-app --no-run`, then run a copy of that program with this test's name.
    #[test]
    #[ignore = "puts the latest version from GitHub in the place of the program that runs it"]
    fn the_new_version_takes_over() {
        let exe = std::env::current_exe().unwrap();
        assert!(!exe.to_string_lossy().contains("target"), "run a copy of this program");
        let (me, mut news, parts) = (std::fs::read(&exe).unwrap(), vec![], std::cell::RefCell::new(vec![]));
        winhttp_get(NEWS, |piece, _, _| Ok(news.extend_from_slice(piece))).unwrap();
        install(&serde_json::from_slice(&news).unwrap(), |part| parts.borrow_mut().push(part)).unwrap();
        let (new, old) = (std::fs::read(&exe).unwrap(), std::fs::read(exe.with_extension("exe.old")).unwrap());
        println!("{} bytes replaced {}", new.len(), me.len());
        assert!(new.starts_with(b"MZ") && new != me && old == me && !exe.with_extension("exe.new").exists());
        assert!(parts.borrow().is_sorted() && parts.borrow().last() == Some(&1.0));
    }
}
