use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::sync::{Arc, Mutex};

pub const CURRENT_VERSION_CODE: u32 = 17;
pub const CURRENT_VERSION_NAME: &str = "0.2.17";

const VERSION_JSON_URL: &str =
    "https://github.com/rickzasyam/Rustsec/releases/download/windows-latest/version-win.json";
const SIGNAL_JSON_URL: &str =
    "https://github.com/rickzasyam/Rustsec/releases/download/windows-latest/signal.json";
const DEFAULT_EXE_URL: &str =
    "https://github.com/rickzasyam/Rustsec/releases/download/windows-latest/rustsec.exe";

#[derive(Debug, Clone, Deserialize)]
struct AutoSignalConfig {
    #[serde(rename = "signalingUrl")]
    signaling_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WinUpdateInfo {
    #[serde(rename = "versionCode")]
    pub version_code: u32,
    #[serde(rename = "versionName")]
    pub version_name: String,
    #[serde(rename = "exeUrl", default = "default_exe_url")]
    pub exe_url: String,
    #[serde(rename = "notes", default)]
    pub _notes: String,
}

fn default_exe_url() -> String {
    DEFAULT_EXE_URL.to_string()
}

#[derive(Debug, Clone, Default)]
pub struct UpdateUiState {
    pub checking: bool,
    pub downloading: bool,
    pub progress_pct: f32,
    pub status_text: String,
    pub available: Option<WinUpdateInfo>,
}

/// Cleans up leftover `rustsec.exe.old` / `rustsec.exe.new` after a successful self-update restart.
pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("exe.old");
        let new = exe.with_extension("exe.new");
        let _ = std::fs::remove_file(old);
        let _ = std::fs::remove_file(new);
    }
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn parse_https_url(url: &str) -> Result<(bool, String, u16, String)> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(anyhow!("unsupported URL scheme: {url}"));
    };

    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };

    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(if secure { 443 } else { 80 })),
        None => (host_port.to_string(), if secure { 443 } else { 80 }),
    };

    Ok((secure, host, port, path.to_string()))
}

#[cfg(windows)]
struct WinHttpHandle(*mut core::ffi::c_void);

#[cfg(windows)]
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = windows::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Native Windows WinHTTP GET helper (respects corporate proxy, TLS 1.3, and GitHub 302 redirects automatically!).
#[cfg(windows)]
fn winhttp_get(url: &str, mut on_chunk: impl FnMut(&[u8], u64, u64)) -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::Networking::WinHttp::{
        WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetOption, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS, WINHTTP_QUERY_CONTENT_LENGTH,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_STATUS_CODE,
    };

    let (secure, host, port, path) = parse_https_url(url)?;
    let agent = to_wide_null(&format!("Rustsec-Windows/{CURRENT_VERSION_NAME}"));
    let host_w = to_wide_null(&host);
    let verb_w = to_wide_null("GET");
    let path_w = to_wide_null(&path);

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

        let h_connect = WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0);
        if h_connect.is_null() {
            return Err(anyhow!("WinHttpConnect failed for {host}:{port}"));
        }
        let connect = WinHttpHandle(h_connect);

        let flags = if secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let h_req = WinHttpOpenRequest(
            connect.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if h_req.is_null() {
            return Err(anyhow!("WinHttpOpenRequest failed"));
        }
        let req = WinHttpHandle(h_req);

        // Automatically follow GitHub Release 302 redirects to objects.githubusercontent.com
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS.to_ne_bytes();
        let _ = WinHttpSetOption(Some(req.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&policy));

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
            on_chunk(&buf[..read as usize], downloaded, content_len);
        }
    }

    Ok(())
}

#[cfg(not(windows))]
fn winhttp_get(_url: &str, _on_chunk: impl FnMut(&[u8], u64, u64)) -> Result<()> {
    Err(anyhow!("Windows self-updater requires Windows"))
}

/// Strips optional UTF-8 BOM (`0xEF 0xBB 0xBF`) written by PowerShell 5.1 before JSON parsing.
fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

/// Checks GitHub Release `windows-latest/version-win.json` for a newer `rustsec.exe`.
pub fn check_for_update() -> Result<Option<WinUpdateInfo>> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let url = format!("{VERSION_JSON_URL}?t={ts}");
    let mut body = Vec::new();
    winhttp_get(&url, |chunk, _, _| {
        body.extend_from_slice(chunk);
    })?;
    let clean = strip_utf8_bom(&body);
    let info: WinUpdateInfo = serde_json::from_slice(clean)?;
    if info.version_code > CURRENT_VERSION_CODE {
        Ok(Some(info))
    } else {
        Ok(None)
    }
}

/// Automatically resolves the zero-config Rustsec Signaling URL (Parsec-style: no manual URL typing!).
/// Prefers local `ws://127.0.0.1:8443` if `rustsec-signaling.exe` is running on this PC,
/// otherwise fetches the active `wss://` endpoint from `signal.json`.
pub fn resolve_auto_signaling_url() -> Option<String> {
    // 1. Fast 80ms check: if local rustsec-signaling daemon runs on this PC, connect over 0.1ms localhost!
    if let Ok(addr) = "127.0.0.1:8443".parse() {
        if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(80)).is_ok()
        {
            return Some("ws://127.0.0.1:8443".to_string());
        }
    }
    // 2. Otherwise auto-fetch live wss:// signaling URL from GitHub Release bootstrap config!
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let url = format!("{SIGNAL_JSON_URL}?t={ts}");
    let mut body = Vec::new();
    if winhttp_get(&url, |chunk, _, _| {
        body.extend_from_slice(chunk);
    })
    .is_ok()
    {
        if let Ok(cfg) = serde_json::from_slice::<AutoSignalConfig>(strip_utf8_bom(&body)) {
            let trimmed = cfg.signaling_url.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Downloads the latest `rustsec.exe` beside the running binary, atomically swaps it via rename
/// (`rustsec.exe -> rustsec.exe.old`, `rustsec.exe.new -> rustsec.exe`), launches the new version, and exits!
pub fn download_and_restart(info: WinUpdateInfo, ui_state: Arc<Mutex<UpdateUiState>>) -> Result<()> {
    use std::io::Write;

    let current_exe = std::env::current_exe()?;
    let new_exe = current_exe.with_extension("exe.new");
    let old_exe = current_exe.with_extension("exe.old");
    let _ = std::fs::remove_file(&new_exe);

    {
        let mut file = std::fs::File::create(&new_exe)?;
        winhttp_get(&info.exe_url, |chunk, dl, total| {
            let _ = file.write_all(chunk);
            if let Ok(mut st) = ui_state.lock() {
                let pct = if total > 0 {
                    (dl as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                st.progress_pct = pct;
                let mb = dl as f32 / (1024.0 * 1024.0);
                if total > 0 {
                    let tot_mb = total as f32 / (1024.0 * 1024.0);
                    st.status_text = format!(
                        "Downloading v{}... {:.0}% ({:.1}/{:.1} MB)",
                        info.version_name,
                        pct * 100.0,
                        mb,
                        tot_mb
                    );
                } else {
                    st.status_text = format!("Downloading v{}... {:.1} MB", info.version_name, mb);
                }
            }
        })?;
        file.flush()?;
    }

    // Validate Windows PE executable magic ("MZ") and minimum size before swapping!
    let meta = std::fs::metadata(&new_exe)?;
    if meta.len() < 1_000_000 {
        let _ = std::fs::remove_file(&new_exe);
        return Err(anyhow!("downloaded binary too small ({} bytes)", meta.len()));
    }
    let mut magic = [0u8; 2];
    {
        use std::io::Read;
        let mut f = std::fs::File::open(&new_exe)?;
        f.read_exact(&mut magic)?;
    }
    if &magic != b"MZ" {
        let _ = std::fs::remove_file(&new_exe);
        return Err(anyhow!("downloaded file is not a valid Windows executable"));
    }

    if let Ok(mut st) = ui_state.lock() {
        st.status_text = format!("Installing v{} & restarting...", info.version_name);
    }

    let _ = std::fs::remove_file(&old_exe);
    std::fs::rename(&current_exe, &old_exe)?;
    if let Err(e) = std::fs::rename(&new_exe, &current_exe) {
        // Roll back immediately if final rename ever fails
        let _ = std::fs::rename(&old_exe, &current_exe);
        return Err(e.into());
    }

    // Spawn the newly updated rustsec.exe and exit the old instance cleanly!
    std::process::Command::new(&current_exe).spawn()?;
    std::process::exit(0);
}
