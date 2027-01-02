//! What stays on this PC between two starts.

use anyhow::{Context, Result};
use data_encoding::HEXLOWER;
use rustsec_net::find::Listed;
use rustsec_protocol::account::DeviceId;
use rustsec_protocol::wire::{Codec, Settings};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Saved {
    pub username: String,
    /// Stands for the password. Older versions called it something else, sent it to a server and took any
    /// password, so their logins are asked for once more.
    pub secret: String,
    #[serde(default = "computer_name")]
    pub host_name: String,
    #[serde(default = "host_port")]
    pub host_port: u16,
    #[serde(default = "yes")]
    pub auto_host_enabled: bool,
    /// Rustsec shall run as administrator, so that Windows lets it use the windows of administrators too.
    #[serde(default)]
    pub as_admin: bool,
    #[serde(default)]
    pub prefs: Prefs,
    /// The user's other PCs, as they were when somebody last looked.
    #[serde(default)]
    pub pcs: Vec<Listed>,
    /// Where it is kept; `None` keeps it in memory only.
    #[serde(skip)]
    pub file: Option<PathBuf>,
}

/// How this PC likes to watch others.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub max_kbps: u32,
    pub size: Size,
    /// `None` takes the best one both sides can do.
    pub codec: Option<Codec>,
    pub lock_bitrate: bool,
    pub smooth_first: bool,
    pub fullscreen: bool,
    pub immersive: bool,
    pub sound: bool,
    pub clipboard: bool,
    pub stats: bool,
    pub button: bool,
}

/// Desktop size of the PC while it is being watched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Size {
    /// Same as the screen in front of the viewer, so every pixel is shown as it is.
    Viewer,
    Keep,
    Fixed(u16, u16),
}

pub const SIZES: [Size; 9] = [
    Size::Viewer,
    Size::Keep,
    Size::Fixed(3840, 2160),
    Size::Fixed(2560, 1440),
    Size::Fixed(1920, 1200),
    Size::Fixed(1920, 1080),
    Size::Fixed(1600, 900),
    Size::Fixed(1366, 768),
    Size::Fixed(1280, 720),
];
pub const MBPS: [u32; 7] = [3, 5, 10, 20, 30, 50, 100];
pub const CODECS: [(&str, Option<Codec>); 3] = [("Automatic", None), ("H.264", Some(Codec::H264)), ("H.265", Some(Codec::Hevc))];

impl Size {
    pub fn text(self) -> String {
        match self {
            Size::Viewer => "Same as this screen".into(),
            Size::Keep => "Leave the PC as it is".into(),
            Size::Fixed(w, h) => format!("{w} x {h}"),
        }
    }
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            max_kbps: 30_000,
            size: Size::Viewer,
            codec: None,
            lock_bitrate: false,
            smooth_first: false,
            fullscreen: true,
            immersive: true,
            sound: true,
            clipboard: true,
            stats: false,
            button: true,
        }
    }
}

impl Prefs {
    /// `screen` is the size of the screen the window is on.
    pub fn settings(&self, screen: (u16, u16), hevc: bool) -> Settings {
        Settings {
            codec: match self.codec {
                Some(Codec::H264) => Codec::H264,
                _ if hevc => Codec::Hevc,
                _ => Codec::H264,
            },
            max_kbps: self.max_kbps,
            size: match self.size {
                Size::Viewer => Some(screen),
                Size::Keep => None,
                Size::Fixed(w, h) => Some((w, h)),
            },
            smooth_first: self.smooth_first,
            lock_bitrate: self.lock_bitrate,
            sound: self.sound,
            clipboard: self.clipboard,
        }
    }
}

fn yes() -> bool {
    true
}

fn host_port() -> u16 {
    47960
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "PC".into())
}

/// Rustsec's own folder, made on first use.
pub fn folder() -> Result<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("APPDATA").context("Windows has no APPDATA folder")?).join("Rustsec");
    std::fs::create_dir_all(&folder)?;
    Ok(folder)
}

/// Tells this PC from the user's others. Random, made once, and kept after signing out.
pub fn device_id(folder: &Path) -> Result<DeviceId> {
    let file = folder.join("device-id");
    if let Some(id) = std::fs::read(&file).ok().and_then(|id| id.try_into().ok()) {
        return Ok(id);
    }
    let id = rand::random();
    std::fs::write(&file, id)?;
    Ok(id)
}

const AUTOSTART: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

/// Whether Windows starts Rustsec when this user signs in.
pub fn starts_with_windows() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, AUTOSTART, w!("Rustsec"), RRF_RT_REG_SZ, None, None, None) }.is_ok()
}

pub fn start_with_windows(on: bool) -> Result<()> {
    let line = HSTRING::from(format!("\"{}\" --minimized", std::env::current_exe()?.display()));
    unsafe {
        if on {
            let bytes = (line.len() as u32 + 1) * 2;
            RegSetKeyValueW(HKEY_CURRENT_USER, AUTOSTART, w!("Rustsec"), REG_SZ.0, Some(line.as_ptr().cast()), bytes).ok()?;
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, AUTOSTART, w!("Rustsec")).ok()?;
        }
    }
    Ok(())
}

/// Locks something so that only this Windows user can open it again, or opens it. Whoever steals
/// the disk or copies the file gets nothing.
fn windows_lock(data: &[u8], open: bool) -> Result<Vec<u8>> {
    let given = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut made = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if open {
            CryptUnprotectData(&given, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut made)?;
        } else {
            CryptProtectData(&given, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut made)?;
        }
        let bytes = std::slice::from_raw_parts(made.pbData, made.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(made.pbData.cast()));
        Ok(bytes)
    }
}

impl Saved {
    pub fn load(file: PathBuf) -> Option<Self> {
        let saved: Self = serde_json::from_str(&std::fs::read_to_string(&file).ok()?).ok()?;
        let secret = windows_lock(&HEXLOWER.decode(saved.secret.as_bytes()).ok()?, true).ok()?;
        Some(Self { file: Some(file), secret: String::from_utf8(secret).ok()?, ..saved })
    }

    pub fn save(&self) {
        let Some(file) = &self.file else { return };
        // Written next to it first, so a power cut never leaves half a file.
        let new = file.with_extension("new");
        let written = windows_lock(self.secret.as_bytes(), false)
            .and_then(|secret| Ok(serde_json::to_string_pretty(&Self { secret: HEXLOWER.encode(&secret), ..self.clone() })?))
            .and_then(|text| Ok(std::fs::write(&new, text)?))
            .and_then(|()| Ok(std::fs::rename(&new, file)?));
        if let Err(e) = written {
            tracing::warn!("settings were not saved: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_from_an_older_version_is_asked_for_again() {
        let old = r#"{"username":"ana","derived_secret":"abc","host_name":"PC","host_port":47961,"signaling_url":"wss://old",
            "auto_host_enabled":false,"max_bitrate_kbps":10000,"res_preset":"UseClient","lock_bitrate":true,"constant_fps":false}"#;
        assert!(serde_json::from_str::<Saved>(old).is_err());
        let least: Saved = serde_json::from_str(r#"{"username":"ana","secret":"abc"}"#).unwrap();
        assert!(least.auto_host_enabled && !least.as_admin && least.prefs == Prefs::default());
    }

    #[test]
    fn saving_replaces_the_file_and_leaves_nothing_else() {
        let folder = std::env::temp_dir().join(format!("rustsec-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("account.json");
        let mut saved: Saved = serde_json::from_str(r#"{"username":"ana","secret":"very secret"}"#).unwrap();
        saved.file = Some(file.clone());
        saved.save();
        saved.prefs.max_kbps = 5_000;
        saved.save();
        let back = Saved::load(file.clone()).unwrap();
        let files = std::fs::read_dir(&folder).unwrap().count();
        let text = std::fs::read_to_string(&file).unwrap();
        // As if another Windows user had locked it.
        std::fs::write(&file, text.replace("\"secret\": \"", "\"secret\": \"00")).unwrap();
        let foreign = Saved::load(file);
        let (id, again) = (device_id(&folder).unwrap(), device_id(&folder).unwrap());
        assert!(id == again && id != [0; 16], "{id:?} and {again:?}");
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!((back.prefs.max_kbps, files), (5_000, 1));
        assert_eq!(back.secret, "very secret");
        assert!(!text.contains("very secret"), "whoever steals the disk can use the PC at home");
        assert!(foreign.is_none());
    }
}
