use crate::engine::{
    fetch_wan_hosts, machine_peer_id, run_client_session, run_client_session_wan,
    run_host_service, ClientVideoPrefs, CodecPreference, OutgoingInput, ResolutionPreset,
    SharedStreamState,
};
use crate::updater::{self, UpdateUiState, CURRENT_VERSION_CODE, CURRENT_VERSION_NAME};
use anyhow::Result;
use eframe::egui;
use rustsec_net::lan::{discover_lan_hosts, DiscoveredLanHost};
use rustsec_protocol::crypto::derive_account_secret;
use rustsec_protocol::packet::{InputKeyEvent, InputMouseEvent, StreamMode};
use rustsec_protocol::signaling::HostRecord;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Computers,
    Settings,
    StreamView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsSubTab {
    Client,
    Host,
    Network,
    Diagnostics,
}

fn default_true() -> bool {
    true
}

fn default_computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "RUSTSEC-PC".into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedAccount {
    username: String,
    derived_secret: String,
    #[serde(default = "default_computer_name")]
    host_name: String,
    #[serde(default = "default_host_port")]
    host_port: u16,
    /// Optional user override for custom self-hosted signaling server (empty = Auto Zero-Config!)
    #[serde(default)]
    signaling_url: String,
    #[serde(default = "default_true")]
    auto_host_enabled: bool,
    #[serde(default = "default_max_bitrate_kbps")]
    max_bitrate_kbps: u32,
    #[serde(default)]
    res_preset: ResolutionPreset,
    #[serde(default)]
    lock_bitrate: bool,
    #[serde(default)]
    constant_fps: bool,
}

fn default_max_bitrate_kbps() -> u32 {
    10_000
}

fn default_host_port() -> u16 {
    47960
}

fn config_file_path() -> Option<PathBuf> {
    let base = std::env::var("APPDATA")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    Some(PathBuf::from(base).join("Rustsec").join("account.json"))
}

fn load_saved_account() -> Option<SavedAccount> {
    let path = config_file_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_account(acc: &SavedAccount) {
    if let Some(path) = config_file_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(acc) {
            let _ = std::fs::write(path, json);
        }
    }
}

fn clear_saved_account() {
    if let Some(path) = config_file_path() {
        let _ = std::fs::remove_file(path);
    }
}

fn configure_parsec_visuals(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = egui::Color32::from_rgb(0x1B, 0x1E, 0x25);
    visuals.window_fill = egui::Color32::from_rgb(0x16, 0x19, 0x20);
    visuals.extreme_bg_color = egui::Color32::from_rgb(0x12, 0x14, 0x19);
    visuals.faint_bg_color = egui::Color32::from_rgb(0x22, 0x26, 0x30);
    visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(0x1B, 0x1E, 0x25);
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(0x26, 0x2B, 0x36);
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(0x31, 0x38, 0x47);
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(0x0E, 0xA5, 0xE9);
    visuals.selection.bg_fill = egui::Color32::from_rgb(0x02, 0x84, 0xC7);
    ctx.set_visuals(visuals);
}

#[derive(Clone, Copy)]
enum SidebarIcon {
    Computers,
    Settings,
    SignOut,
}

/// Renders a Parsec-style circular sidebar button with crisp custom vector icons (DPI-independent!).
fn sidebar_icon_button(
    ui: &mut egui::Ui,
    icon: SidebarIcon,
    active: bool,
    danger: bool,
    tooltip: &str,
) -> egui::Response {
    let size = egui::vec2(44.0, 44.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let hovered = resp.hovered();

    let bg = if danger {
        if hovered {
            egui::Color32::from_rgb(0x3B, 0x1D, 0x24)
        } else {
            egui::Color32::from_rgb(0x21, 0x17, 0x1C)
        }
    } else if active {
        egui::Color32::from_rgb(0x02, 0x84, 0xC7)
    } else if hovered {
        egui::Color32::from_rgb(0x26, 0x2B, 0x36)
    } else {
        egui::Color32::from_rgb(0x1B, 0x1F, 0x28)
    };

    let fg = if danger {
        egui::Color32::from_rgb(0xF8, 0x71, 0x71)
    } else if active || hovered {
        egui::Color32::WHITE
    } else {
        egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)
    };

    let p = ui.painter();
    let c = rect.center();
    p.circle_filled(c, 21.0, bg);
    if active {
        p.circle_stroke(
            c,
            21.0,
            egui::Stroke::new(1.2_f32, egui::Color32::from_rgb(0x38, 0xBD, 0xF8)),
        );
    }

    let stroke = egui::Stroke::new(1.8_f32, fg);
    match icon {
        SidebarIcon::Computers => {
            // Crisp vector desktop monitor + stand
            let screen = egui::Rect::from_center_size(c - egui::vec2(0.0, 2.0), egui::vec2(18.0, 12.0));
            p.rect_stroke(screen, 2.0, stroke, egui::StrokeKind::Middle);
            p.line_segment([c + egui::vec2(0.0, 4.0), c + egui::vec2(0.0, 8.0)], stroke);
            p.line_segment([c + egui::vec2(-5.5, 8.0), c + egui::vec2(5.5, 8.0)], stroke);
        }
        SidebarIcon::Settings => {
            // Crisp 8-tooth precision vector gear
            p.circle_stroke(c, 5.2, stroke);
            p.circle_filled(c, 1.8, fg);
            for i in 0..8 {
                let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                let dir = egui::vec2(a.cos(), a.sin());
                p.line_segment(
                    [c + dir * 6.0, c + dir * 8.6],
                    egui::Stroke::new(2.2_f32, fg),
                );
            }
        }
        SidebarIcon::SignOut => {
            // Crisp doorway bracket + exit arrow
            let x0 = c.x - 7.5;
            let x1 = c.x - 1.5;
            let y0 = c.y - 7.0;
            let y1 = c.y + 7.0;
            p.line_segment([egui::pos2(x1, y0), egui::pos2(x0, y0)], stroke);
            p.line_segment([egui::pos2(x0, y0), egui::pos2(x0, y1)], stroke);
            p.line_segment([egui::pos2(x0, y1), egui::pos2(x1, y1)], stroke);
            p.line_segment([c + egui::vec2(-2.0, 0.0), c + egui::vec2(7.5, 0.0)], stroke);
            p.line_segment([c + egui::vec2(3.8, -3.6), c + egui::vec2(7.5, 0.0)], stroke);
            p.line_segment([c + egui::vec2(3.8, 3.6), c + egui::vec2(7.5, 0.0)], stroke);
        }
    }

    resp.on_hover_text(tooltip)
}

pub struct RustsecGuiApp {
    rt: tokio::runtime::Runtime,
    egui_ctx: egui::Context,
    shared: Arc<Mutex<SharedStreamState>>,
    tab: ActiveTab,
    settings_tab: SettingsSubTab,
    // Account login state (Parsec-style: sign in once with Username + Password!)
    signed_in: bool,
    login_username: String,
    login_password: String,
    login_error: String,
    account_username: String,
    shared_secret: String,
    // Host & Auto-Signaling state
    host_name: String,
    host_port: u16,
    auto_host_enabled: bool,
    custom_signaling_url: String,
    resolved_auto_signaling: Arc<Mutex<Option<String>>>,
    signaling_bootstrap_done: Arc<std::sync::atomic::AtomicBool>,
    startup_auto_initialized: bool,
    // Computers search & manual fallback
    search_query: String,
    connect_addr: String,
    mode: StreamMode,
    codec_pref: CodecPreference,
    max_bitrate_kbps: u32,
    res_preset: ResolutionPreset,
    lock_bitrate: bool,
    constant_fps: bool,
    lan_hosts: Arc<Mutex<Vec<DiscoveredLanHost>>>,
    wan_hosts: Arc<Mutex<Vec<HostRecord>>>,
    // Runtime channels
    host_stop_tx: Option<mpsc::Sender<()>>,
    client_input_tx: Option<mpsc::Sender<OutgoingInput>>,
    // Viewport rendering + Parsec overlay, Fullscreen & Immersive Mode
    remote_texture: Option<egui::TextureHandle>,
    logo_texture: Option<egui::TextureHandle>,
    last_frame_id: u32,
    zoom_level: f32,
    pan_offset: egui::Vec2,
    show_hud: bool,
    overlay_menu_open: bool,
    video_settings_open: bool,
    resolution_submenu_open: bool,
    overlay_btn_hidden: bool,
    is_fullscreen: bool,
    immersive_mode: bool,
    hook_currently_active: bool,
    toast_text: String,
    toast_until: Option<std::time::Instant>,
    prev_ctrl: bool,
    prev_shift: bool,
    prev_alt: bool,
    prev_ctrl_v_down: bool,
    last_mouse_sent: (i32, i32, u8),
    last_mouse_sent_at: std::time::Instant,
    input_forwarding_enabled: bool,
    audio_enabled: bool,
    clipboard_sync_enabled: bool,
    hide_local_cursor: bool,
    update_state: Arc<Mutex<UpdateUiState>>,
}

impl RustsecGuiApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_parsec_visuals(&cc.egui_ctx);

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let shared = Arc::new(Mutex::new(SharedStreamState::default()));
        let lan_hosts = Arc::new(Mutex::new(Vec::new()));
        let wan_hosts = Arc::new(Mutex::new(Vec::new()));
        let resolved_auto_signaling = Arc::new(Mutex::new(None));

        let is_rtx_3070 = shared
            .lock()
            .unwrap()
            .gpu
            .as_ref()
            .map(|g| g.adapter_name.to_lowercase().contains("3070"))
            .unwrap_or(false);

        let saved = load_saved_account();
        let signed_in = saved.is_some();
        let (
            acc_user,
            secret,
            host_name,
            host_port,
            sig_url,
            auto_host,
            max_br_kbps,
            res_preset,
            lock_bitrate,
            constant_fps,
        ) = match saved {
            Some(mut s) => {
                let mut migrated = false;
                let trimmed_sig = s.signaling_url.trim();
                // Migrate legacy localhost or ephemeral trycloudflare URLs to Auto Zero-Config mode
                if trimmed_sig == "ws://127.0.0.1:8443"
                    || trimmed_sig.to_lowercase().contains(".trycloudflare.com")
                {
                    s.signaling_url.clear();
                    migrated = true;
                }
                // Migrate legacy hardcoded v0.2.9 default "PC-RUMAH-RTX3070" on non-RTX-3070 machines (e.g. office laptop)
                if s.host_name == "PC-RUMAH-RTX3070" && !is_rtx_3070 {
                    s.host_name = default_computer_name();
                    migrated = true;
                }
                if migrated {
                    save_account(&s);
                }
                (
                    s.username,
                    s.derived_secret,
                    s.host_name,
                    s.host_port,
                    s.signaling_url,
                    s.auto_host_enabled,
                    s.max_bitrate_kbps.clamp(3_000, 50_000),
                    s.res_preset,
                    s.lock_bitrate,
                    s.constant_fps,
                )
            }
            None => (
                String::new(),
                String::new(),
                default_computer_name(),
                47960,
                String::new(),
                true,
                default_max_bitrate_kbps(),
                ResolutionPreset::UseClient,
                false,
                false,
            ),
        };

        let app = Self {
            rt,
            egui_ctx: cc.egui_ctx.clone(),
            shared,
            tab: ActiveTab::Computers,
            settings_tab: SettingsSubTab::Client,
            signed_in,
            login_username: if acc_user.is_empty() {
                "Rickzasyam".into()
            } else {
                acc_user.clone()
            },
            login_password: String::new(),
            login_error: String::new(),
            account_username: acc_user,
            shared_secret: secret,
            host_name,
            host_port,
            auto_host_enabled: auto_host,
            custom_signaling_url: sig_url,
            resolved_auto_signaling,
            signaling_bootstrap_done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            startup_auto_initialized: false,
            search_query: String::new(),
            connect_addr: String::new(),
            mode: StreamMode::GameLan,
            codec_pref: CodecPreference::Auto,
            max_bitrate_kbps: max_br_kbps,
            res_preset,
            lock_bitrate,
            constant_fps,
            lan_hosts,
            wan_hosts,
            host_stop_tx: None,
            client_input_tx: None,
            remote_texture: None,
            logo_texture: None,
            last_frame_id: 0,
            zoom_level: 1.0,
            pan_offset: egui::Vec2::ZERO,
            show_hud: false,
            overlay_menu_open: false,
            video_settings_open: false,
            resolution_submenu_open: false,
            overlay_btn_hidden: false,
            is_fullscreen: false,
            immersive_mode: false,
            hook_currently_active: false,
            toast_text: String::new(),
            toast_until: None,
            prev_ctrl: false,
            prev_shift: false,
            prev_alt: false,
            prev_ctrl_v_down: false,
            last_mouse_sent: (-1, -1, 0),
            last_mouse_sent_at: std::time::Instant::now(),
            input_forwarding_enabled: true,
            audio_enabled: true,
            clipboard_sync_enabled: true,
            hide_local_cursor: false,
            update_state: Arc::new(Mutex::new(UpdateUiState::default())),
        };

        app.trigger_update_check(true);
        app.bootstrap_auto_signaling();
        app
    }

    fn effective_signaling_url(&self) -> Option<String> {
        let custom = self.custom_signaling_url.trim();
        if !custom.is_empty() {
            return Some(custom.to_string());
        }
        self.resolved_auto_signaling.lock().unwrap().clone()
    }

    fn bootstrap_auto_signaling(&self) {
        let resolved_arc = Arc::clone(&self.resolved_auto_signaling);
        let done_flag = Arc::clone(&self.signaling_bootstrap_done);
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            if let Some(url) = updater::resolve_auto_signaling_url() {
                shared
                    .lock()
                    .unwrap()
                    .log(format!("Auto-Signaling ready: {url}"));
                *resolved_arc.lock().unwrap() = Some(url);
            }
            done_flag.store(true, std::sync::atomic::Ordering::Release);
        });
    }

    fn trigger_update_check(&self, silent: bool) {
        let st_arc = Arc::clone(&self.update_state);
        {
            let mut st = st_arc.lock().unwrap();
            if st.checking || st.downloading {
                return;
            }
            st.checking = true;
            if !silent {
                st.status_text = "Checking GitHub Releases...".into();
            }
        }
        std::thread::spawn(move || match updater::check_for_update() {
            Ok(Some(info)) => {
                let mut st = st_arc.lock().unwrap();
                st.checking = false;
                st.status_text = format!(
                    "Update baru tersedia: v{} (build {}) — klik untuk update & restart otomatis!",
                    info.version_name, info.version_code
                );
                st.available = Some(info);
            }
            Ok(None) => {
                let mut st = st_arc.lock().unwrap();
                st.checking = false;
                if !silent {
                    st.status_text = format!(
                        "Rustsec sudah versi paling baru (v{CURRENT_VERSION_NAME}, build {CURRENT_VERSION_CODE})."
                    );
                }
            }
            Err(e) => {
                let mut st = st_arc.lock().unwrap();
                st.checking = false;
                if !silent {
                    st.status_text = format!("Gagal cek update: {e}");
                }
            }
        });
    }

    fn start_self_update(&self) {
        let st_arc = Arc::clone(&self.update_state);
        let info_opt = {
            let mut st = st_arc.lock().unwrap();
            if st.downloading {
                return;
            }
            let Some(info) = st.available.clone() else {
                return;
            };
            st.downloading = true;
            st.progress_pct = 0.0;
            st.status_text = format!("Downloading v{}...", info.version_name);
            Some(info)
        };
        if let Some(info) = info_opt {
            std::thread::spawn(move || {
                if let Err(e) = updater::download_and_restart(info, Arc::clone(&st_arc)) {
                    let mut st = st_arc.lock().unwrap();
                    st.downloading = false;
                    st.status_text = format!("Update gagal: {e}");
                }
            });
        }
    }

    fn persist_account(&self) {
        if self.signed_in {
            save_account(&SavedAccount {
                username: self.account_username.clone(),
                derived_secret: self.shared_secret.clone(),
                host_name: self.host_name.clone(),
                host_port: self.host_port,
                signaling_url: self.custom_signaling_url.clone(),
                auto_host_enabled: self.auto_host_enabled,
                max_bitrate_kbps: self.max_bitrate_kbps,
                res_preset: self.res_preset,
                lock_bitrate: self.lock_bitrate,
                constant_fps: self.constant_fps,
            });
        }
    }

    fn perform_sign_in(&mut self) {
        let user = self.login_username.trim().to_string();
        if user.is_empty() || self.login_password.is_empty() {
            self.login_error = "Please enter both Username and Password.".into();
            return;
        }
        self.account_username = user.clone();
        self.shared_secret = derive_account_secret(&user, &self.login_password);
        self.login_password.clear();
        self.login_error.clear();
        self.signed_in = true;
        self.tab = ActiveTab::Computers;
        self.persist_account();
        self.shared
            .lock()
            .unwrap()
            .log(format!("Signed in as '{}' (E2E pairing key ready).", self.account_username));
        self.startup_auto_initialized = false;
    }

    fn perform_sign_out(&mut self) {
        self.stop_hosting();
        self.disconnect_client();
        clear_saved_account();
        self.signed_in = false;
        self.startup_auto_initialized = false;
        self.shared_secret.clear();
        self.account_username.clear();
        self.login_password.clear();
        self.lan_hosts.lock().unwrap().clear();
        self.wan_hosts.lock().unwrap().clear();
    }

    fn scan_computers(&self) {
        let lan_arc = Arc::clone(&self.lan_hosts);
        let wan_arc = Arc::clone(&self.wan_hosts);
        let shared = Arc::clone(&self.shared);
        let sig_url = self.effective_signaling_url();
        let token = self.shared_secret.clone();

        self.rt.spawn(async move {
            shared.lock().unwrap().log("Scanning LAN & WAN computers...");
            if let Ok(found) = discover_lan_hosts(Duration::from_millis(1200)).await {
                let count = found.len();
                *lan_arc.lock().unwrap() = found;
                shared
                    .lock()
                    .unwrap()
                    .log(format!("LAN scan found {count} computer(s)."));
            }

            if let Some(url) = sig_url.filter(|u| !u.trim().is_empty()) {
                match fetch_wan_hosts(&url, &token).await {
                    Ok(remote) => {
                        let count = remote.len();
                        *wan_arc.lock().unwrap() = remote;
                        shared
                            .lock()
                            .unwrap()
                            .log(format!("Cloud Signaling returned {count} online computer(s)."));
                    }
                    Err(e) => {
                        shared
                            .lock()
                            .unwrap()
                            .log(format!("WAN Signaling lookup failed: {e}"));
                    }
                }
            }
        });
    }

    fn start_hosting(&mut self) {
        if self.host_stop_tx.is_some() {
            return;
        }
        self.persist_account();
        let (stop_tx, stop_rx) = mpsc::channel(1);
        self.host_stop_tx = Some(stop_tx);
        let name = self.host_name.clone();
        let port = self.host_port;
        let secret = self.shared_secret.clone();
        let mode = self.mode;
        let sig = self.effective_signaling_url();
        let shared = Arc::clone(&self.shared);

        self.rt.spawn(async move {
            if let Err(e) = run_host_service(name, port, secret, mode, sig, shared.clone(), stop_rx).await {
                shared.lock().unwrap().log(format!("Host error: {e}"));
                shared.lock().unwrap().host_running = false;
            }
        });
    }

    fn stop_hosting(&mut self) {
        if let Some(tx) = self.host_stop_tx.take() {
            let _ = tx.try_send(());
        }
    }

    fn connect_direct(&mut self, addr: SocketAddr) {
        self.disconnect_client();
        let (in_tx, in_rx) = mpsc::channel(128);
        self.client_input_tx = Some(in_tx);
        let secret = self.shared_secret.clone();
        let mode = self.mode;
        let video_prefs = ClientVideoPrefs {
            codec_pref: self.codec_pref,
            max_bitrate_kbps: self.max_bitrate_kbps,
            res_preset: self.res_preset,
            lock_bitrate: self.lock_bitrate,
            constant_fps: self.constant_fps,
        };
        let shared = Arc::clone(&self.shared);
        let ctx_cb = self.egui_ctx.clone();
        let on_frame: Option<Arc<dyn Fn() + Send + Sync>> =
            Some(Arc::new(move || ctx_cb.request_repaint()));
        self.tab = ActiveTab::StreamView;

        self.rt.spawn(async move {
            if let Err(e) = run_client_session(
                addr,
                secret,
                mode,
                video_prefs,
                shared.clone(),
                in_rx,
                on_frame,
            )
            .await
            {
                shared.lock().unwrap().log(format!("Connect error: {e}"));
                shared.lock().unwrap().client_running = false;
            }
        });
    }

    fn connect_wan(&mut self, host_id: String) {
        let Some(sig_url) = self.effective_signaling_url() else {
            self.shared
                .lock()
                .unwrap()
                .log("Auto-Signaling not ready yet; click Reload in a moment.");
            return;
        };
        self.disconnect_client();
        let (in_tx, in_rx) = mpsc::channel(128);
        self.client_input_tx = Some(in_tx);
        let secret = self.shared_secret.clone();
        let mode = self.mode;
        let video_prefs = ClientVideoPrefs {
            codec_pref: self.codec_pref,
            max_bitrate_kbps: self.max_bitrate_kbps,
            res_preset: self.res_preset,
            lock_bitrate: self.lock_bitrate,
            constant_fps: self.constant_fps,
        };
        let shared = Arc::clone(&self.shared);
        let ctx_cb = self.egui_ctx.clone();
        let on_frame: Option<Arc<dyn Fn() + Send + Sync>> =
            Some(Arc::new(move || ctx_cb.request_repaint()));
        self.tab = ActiveTab::StreamView;

        self.rt.spawn(async move {
            if let Err(e) = run_client_session_wan(
                sig_url,
                host_id,
                secret,
                mode,
                video_prefs,
                shared.clone(),
                in_rx,
                on_frame,
            )
            .await
            {
                shared.lock().unwrap().log(format!("WAN Connect error: {e}"));
                shared.lock().unwrap().client_running = false;
            }
        });
    }

    fn disconnect_client(&mut self) {
        self.immersive_mode = false;
        self.hook_currently_active = false;
        rustsec_capture::keyboard_hook::set_active(false, None);
        if let Some(tx) = self.client_input_tx.take() {
            let _ = tx.try_send(OutgoingInput::Disconnect);
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_text = msg.into();
        self.toast_until = Some(std::time::Instant::now() + Duration::from_millis(2600));
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.is_fullscreen = !self.is_fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.is_fullscreen));
        self.show_toast(if self.is_fullscreen {
            "Fullscreen ON (Ctrl+Shift+W to exit)"
        } else {
            "Windowed Mode (Ctrl+Shift+W for Fullscreen)"
        });
    }

    fn toggle_immersive(&mut self) {
        self.immersive_mode = !self.immersive_mode;
        self.show_toast(if self.immersive_mode {
            "Immersive Mode ON — Alt+Tab & Win key stay inside Remote PC (Ctrl+Shift+I to disable)"
        } else {
            "Immersive Mode OFF — Alt+Tab & Win key affect local PC"
        });
    }

    fn ensure_logo_loaded(&mut self, ctx: &egui::Context) {
        if self.logo_texture.is_none() {
            let rgba = include_bytes!("../assets/icon_64.rgba");
            if rgba.len() == 64 * 64 * 4 {
                let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], rgba);
                self.logo_texture = Some(ctx.load_texture(
                    "rustsec_logo_ui",
                    img,
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
    }
}

impl eframe::App for RustsecGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.ensure_logo_loaded(ctx);

        // Once auto-signaling bootstrap finishes (typically 5ms on Home PC, ~250ms on Laptop),
        // seamlessly auto-start background Hosting (0% GPU idle) & scan Computers ONCE!
        if self.signed_in && !self.startup_auto_initialized {
            if self
                .signaling_bootstrap_done
                .load(std::sync::atomic::Ordering::Acquire)
            {
                self.startup_auto_initialized = true;
                self.scan_computers();
                if self.auto_host_enabled {
                    self.start_hosting();
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(80));
            }
        }

        // ==================== 1. PARSEC-STYLE SIGN IN SCREEN ====================
        if !self.signed_in {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(72.0);
                    if let Some(logo) = &self.logo_texture {
                        ui.image(egui::load::SizedTexture::new(logo.id(), egui::vec2(64.0, 64.0)));
                        ui.add_space(10.0);
                    }
                    ui.heading(
                        egui::RichText::new("RUSTSEC")
                            .size(32.0)
                            .strong()
                            .color(egui::Color32::WHITE),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Sign in with the same account on your PC, Laptop & Android — auto-connects with Zero VPN.",
                        )
                        .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                    );
                    ui.add_space(24.0);

                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(0x16, 0x19, 0x20))
                        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(0x2D, 0x33, 0x40)))
                        .corner_radius(10.0)
                        .inner_margin(24.0)
                        .show(ui, |ui| {
                            ui.set_width(340.0);
                            ui.label(egui::RichText::new("Username").color(egui::Color32::from_rgb(0xCB, 0xD5, 0xE1)));
                            ui.add_space(4.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut self.login_username)
                                    .desired_width(330.0)
                                    .hint_text("Rickzasyam"),
                            );
                            ui.add_space(12.0);
                            ui.label(egui::RichText::new("Password").color(egui::Color32::from_rgb(0xCB, 0xD5, 0xE1)));
                            ui.add_space(4.0);
                            let pass_resp = ui.add(
                                egui::TextEdit::singleline(&mut self.login_password)
                                    .password(true)
                                    .desired_width(330.0)
                                    .hint_text("Enter your account password"),
                            );
                            ui.add_space(16.0);
                            if !self.login_error.is_empty() {
                                ui.label(
                                    egui::RichText::new(&self.login_error)
                                        .color(egui::Color32::from_rgb(0xF8, 0x71, 0x71)),
                                );
                                ui.add_space(8.0);
                            }
                            let enter_pressed = pass_resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if ui
                                .add_sized(
                                    [330.0, 40.0],
                                    egui::Button::new(
                                        egui::RichText::new("Sign In")
                                            .strong()
                                            .size(15.0)
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(egui::Color32::from_rgb(0x02, 0x84, 0xC7)),
                                )
                                .clicked()
                                || enter_pressed
                            {
                                self.perform_sign_in();
                            }
                        });
                });
            });
            return;
        }

        let (
            host_running,
            client_running,
            reconnecting,
            reconnect_status,
            gpu_summary,
            hud,
            logs,
            lan_ip,
            nat_type,
            public_addr,
        ) = {
            let st = self.shared.lock().unwrap();
            let gpu_str = st
                .gpu
                .as_ref()
                .map(|g| format!("{}", g.adapter_name))
                .unwrap_or_else(|| "GPU Ready".into());
            (
                st.host_running,
                st.client_running,
                st.reconnecting,
                st.reconnect_status.clone(),
                gpu_str,
                st.hud.clone(),
                st.status_log.clone(),
                st.lan_ip.clone().unwrap_or_else(|| "-".into()),
                st.nat_type,
                st.public_addr,
            )
        };

        // Event-driven repaint: decoder thread wakes egui immediately on every new video frame!
        // Gentle 50ms fallback updates HUD/input cleanly without spinning Intel UHD 620 at 1000 Hz!
        if host_running || client_running {
            ctx.request_repaint_after(Duration::from_millis(if client_running { 50 } else { 300 }));
        }

        // Sync Parsec-style Immersive Mode low-level Windows keyboard hook
        let window_focused = ctx.input(|i| i.focused);
        let in_live_stream =
            self.tab == ActiveTab::StreamView && (client_running || self.remote_texture.is_some());

        if rustsec_capture::keyboard_hook::take_toggle_immersive() {
            self.immersive_mode = false;
            self.hook_currently_active = false;
            self.show_toast("Immersive Mode OFF — Alt+Tab & Win key affect local PC");
        }
        if rustsec_capture::keyboard_hook::take_toggle_fullscreen() {
            self.toggle_fullscreen(ctx);
        }
        if rustsec_capture::keyboard_hook::take_toggle_menu() {
            self.overlay_btn_hidden = false;
            self.overlay_menu_open = !self.overlay_menu_open;
        }

        if in_live_stream {
            let (tog_w, tog_m, tog_i, tog_d, tog_disc, tog_detach) = ctx.input(|i| {
                let cs = i.modifiers.ctrl && i.modifiers.shift;
                let ca = i.modifiers.ctrl && i.modifiers.alt;
                (
                    cs && i.key_pressed(egui::Key::W),
                    cs && i.key_pressed(egui::Key::M),
                    cs && i.key_pressed(egui::Key::I),
                    cs && i.key_pressed(egui::Key::D),
                    ca && i.key_pressed(egui::Key::Backtick),
                    ca && i.key_pressed(egui::Key::Z),
                )
            });
            if tog_w {
                self.toggle_fullscreen(ctx);
            }
            if tog_m {
                self.overlay_btn_hidden = false;
                self.overlay_menu_open = !self.overlay_menu_open;
            }
            if tog_i {
                self.toggle_immersive();
            }
            if tog_d {
                if let Some(tx) = &self.client_input_tx {
                    let _ = tx.try_send(OutgoingInput::SwitchMonitor);
                    self.show_toast("Switching Host Monitor (Ctrl+Shift+D)...");
                }
            }
            if tog_detach {
                self.input_forwarding_enabled = !self.input_forwarding_enabled;
                self.show_toast(if self.input_forwarding_enabled {
                    "Input Re-attached to Remote PC (Ctrl+Alt+Z)"
                } else {
                    "Input Detached — mouse & keyboard control local laptop (Ctrl+Alt+Z to re-attach)"
                });
            }
            if tog_disc {
                self.overlay_menu_open = false;
                if self.is_fullscreen {
                    self.is_fullscreen = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                self.disconnect_client();
                self.remote_texture = None;
                self.tab = ActiveTab::Computers;
            }
        }

        let want_hook = in_live_stream
            && client_running
            && self.immersive_mode
            && self.input_forwarding_enabled
            && window_focused;
        if want_hook != self.hook_currently_active {
            self.hook_currently_active = want_hook;
            if want_hook {
                if let Some(tx) = self.client_input_tx.clone() {
                    let cb: rustsec_capture::keyboard_hook::KeyCallback =
                        Arc::new(move |ev: InputKeyEvent| {
                            let _ = tx.try_send(OutgoingInput::Key(ev));
                        });
                    rustsec_capture::keyboard_hook::set_active(true, Some(cb));
                }
            } else {
                rustsec_capture::keyboard_hook::set_active(false, None);
            }
        }

        // ==================== 2. PARSEC SHELL (LEFT SIDEBAR + TOP ACCOUNT BAR) ====================
        if !in_live_stream {
            // Left Vertical Icon Sidebar (exact Parsec desktop layout!)
            egui::SidePanel::left("parsec_sidebar")
                .resizable(false)
                .exact_width(68.0)
                .frame(
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(0x12, 0x14, 0x19))
                        .inner_margin(egui::Margin::symmetric(8, 16)),
                )
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        if let Some(logo) = &self.logo_texture {
                            ui.image(egui::load::SizedTexture::new(
                                logo.id(),
                                egui::vec2(34.0, 34.0),
                            ));
                        }
                        ui.add_space(28.0);

                        let comp_active = self.tab == ActiveTab::Computers;
                        if sidebar_icon_button(
                            ui,
                            SidebarIcon::Computers,
                            comp_active,
                            false,
                            "Computers",
                        )
                        .clicked()
                        {
                            self.tab = ActiveTab::Computers;
                        }
                        ui.add_space(12.0);

                        let set_active = self.tab == ActiveTab::Settings;
                        if sidebar_icon_button(
                            ui,
                            SidebarIcon::Settings,
                            set_active,
                            false,
                            "Settings & Diagnostics",
                        )
                        .clicked()
                        {
                            self.tab = ActiveTab::Settings;
                        }

                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                            ui.add_space(8.0);
                            if sidebar_icon_button(
                                ui,
                                SidebarIcon::SignOut,
                                false,
                                true,
                                "Sign Out",
                            )
                            .clicked()
                            {
                                self.perform_sign_out();
                            }
                        });
                    });
                });

            // Sleek Top Account Header (Parsec-style top-right username + logo badge!)
            egui::TopBottomPanel::top("parsec_top_bar")
                .exact_height(46.0)
                .frame(
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(0x16, 0x19, 0x20))
                        .inner_margin(egui::Margin::symmetric(20, 8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(&self.account_username)
                                    .strong()
                                    .size(14.0)
                                    .color(egui::Color32::WHITE),
                            );
                            if let Some(logo) = &self.logo_texture {
                                ui.image(egui::load::SizedTexture::new(
                                    logo.id(),
                                    egui::vec2(20.0, 20.0),
                                ));
                            }
                            ui.add_space(12.0);
                            if ui
                                .small_button(format!("v{CURRENT_VERSION_NAME} | Update"))
                                .on_hover_text("Check for Rustsec updates")
                                .clicked()
                            {
                                self.trigger_update_check(false);
                            }
                            if host_running {
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new("Hosting Active (Idle 0% GPU)")
                                        .small()
                                        .color(egui::Color32::from_rgb(0x4A, 0xDE, 0x80)),
                                );
                            }
                        });
                    });
                });

            // Bottom Join Bar (exact Parsec bottom-right direct IP join!)
            egui::TopBottomPanel::bottom("parsec_bottom_bar")
                .exact_height(48.0)
                .frame(
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgb(0x16, 0x19, 0x20))
                        .inner_margin(egui::Margin::symmetric(20, 8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let last = logs.last().map(|s| s.as_str()).unwrap_or("Ready");
                        ui.label(
                            egui::RichText::new(last)
                                .small()
                                .color(egui::Color32::from_rgb(0x64, 0x74, 0x8B)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Join").clicked() {
                                if let Ok(addr) = self.connect_addr.trim().parse::<SocketAddr>() {
                                    self.connect_direct(addr);
                                } else {
                                    self.shared
                                        .lock()
                                        .unwrap()
                                        .log("Enter IP:Port (e.g. 192.168.2.200:47960)");
                                }
                            }
                            ui.add(
                                egui::TextEdit::singleline(&mut self.connect_addr)
                                    .desired_width(210.0)
                                    .hint_text("Direct IP:Port (optional)"),
                            );
                        });
                    });
                });
        }

        // ==================== 3. CENTRAL CONTENT AREA ====================
        let central_frame = if in_live_stream {
            egui::Frame::new().fill(egui::Color32::BLACK).inner_margin(0.0)
        } else {
            egui::Frame::new()
                .fill(egui::Color32::from_rgb(0x1B, 0x1E, 0x25))
                .inner_margin(egui::Margin::symmetric(34, 24))
        };

        egui::CentralPanel::default().frame(central_frame).show(ctx, |ui| {
            // In-App 1-Click Self-Update Banner
            if !in_live_stream {
                let upd = self.update_state.lock().unwrap().clone();
                if upd.checking || upd.downloading {
                    ctx.request_repaint();
                }
                if upd.available.is_some() || upd.downloading || !upd.status_text.is_empty() {
                    let is_actionable = upd.available.is_some() || upd.downloading;
                    egui::Frame::new()
                        .fill(if is_actionable {
                            egui::Color32::from_rgb(15, 36, 56)
                        } else {
                            egui::Color32::from_rgb(24, 30, 42)
                        })
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            if is_actionable {
                                egui::Color32::from_rgb(2, 132, 199)
                            } else {
                                egui::Color32::from_rgb(51, 65, 85)
                            },
                        ))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(14, 9))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(&upd.status_text)
                                        .color(egui::Color32::from_rgb(0xE0, 0xF2, 0xFE)),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if upd.downloading {
                                            ui.add(
                                                egui::ProgressBar::new(upd.progress_pct)
                                                    .desired_width(150.0)
                                                    .show_percentage(),
                                            );
                                        } else if let Some(info) = &upd.available {
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new(format!(
                                                            "Update ke v{} & Restart",
                                                            info.version_name
                                                        ))
                                                        .strong()
                                                        .color(egui::Color32::WHITE),
                                                    )
                                                    .fill(egui::Color32::from_rgb(0x02, 0x84, 0xC7)),
                                                )
                                                .clicked()
                                            {
                                                self.start_self_update();
                                            }
                                        } else if ui.small_button("Close").clicked() {
                                            self.update_state.lock().unwrap().status_text.clear();
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(12.0);
                }
            }

            match self.tab {
                // ==================== COMPUTERS TAB (PARSEC CARD GRID!) ====================
                ActiveTab::Computers => {
                    ui.label(
                        egui::RichText::new("Computers")
                            .size(34.0)
                            .color(egui::Color32::WHITE),
                    );
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(
                            "Connect to your computer in low-latency gaming & desktop mode.",
                        )
                        .size(13.5)
                        .color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)),
                    );
                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(12.0);

                    // Search + Reload row (exact Parsec layout!)
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.search_query)
                                .desired_width(360.0)
                                .hint_text("Search Hosts and Computers"),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Reload")
                                            .strong()
                                            .color(egui::Color32::from_rgb(0x38, 0xBD, 0xF8)),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                self.scan_computers();
                            }
                        });
                    });
                    ui.add_space(14.0);

                    let my_peer_id = machine_peer_id(self.host_port);
                    let q = self.search_query.trim().to_lowercase();
                    let lan_list = self.lan_hosts.lock().unwrap().clone();
                    let wan_list = self.wan_hosts.lock().unwrap().clone();

                    // Dark rounded grid showcase box (just like Parsec!)
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        egui::Frame::new()
                            .fill(egui::Color32::from_rgb(0x16, 0x19, 0x20))
                            .corner_radius(10.0)
                            .inner_margin(18.0)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.set_min_height(260.0);

                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(16.0, 16.0);

                                    // Uniform Parsec-style Computer Card renderer (strictly vertical inside each card -> zero staircase!)
                                    let card_w = 196.0;
                                    let card_h = 204.0;

                                    // Card 1: THIS COMPUTER
                                    if q.is_empty() || self.host_name.to_lowercase().contains(&q) {
                                        egui::Frame::new()
                                            .fill(egui::Color32::from_rgb(0x23, 0x27, 0x31))
                                            .stroke(egui::Stroke::new(
                                                1.0_f32,
                                                egui::Color32::from_rgb(0x33, 0x3A, 0x48),
                                            ))
                                            .corner_radius(8.0)
                                            .inner_margin(14.0)
                                            .show(ui, |ui| {
                                                ui.allocate_ui_with_layout(
                                                    egui::vec2(card_w, card_h),
                                                    egui::Layout::top_down(egui::Align::Min),
                                                    |ui| {
                                                        ui.vertical_centered(|ui| {
                                                            ui.add_space(12.0);
                                                            if let Some(logo) = &self.logo_texture {
                                                                ui.image(egui::load::SizedTexture::new(
                                                                    logo.id(),
                                                                    egui::vec2(54.0, 54.0),
                                                                ));
                                                            }
                                                        });
                                                        ui.add_space(20.0);
                                                        ui.label(
                                                            egui::RichText::new(self.host_name.to_uppercase())
                                                                .strong()
                                                                .size(13.5)
                                                                .color(egui::Color32::WHITE),
                                                        );
                                                        ui.add_space(2.0);
                                                        ui.label(
                                                            egui::RichText::new(if host_running {
                                                                "This Computer · Hosting"
                                                            } else {
                                                                "This Computer · Paused"
                                                            })
                                                            .small()
                                                            .color(if host_running {
                                                                egui::Color32::from_rgb(0x4A, 0xDE, 0x80)
                                                            } else {
                                                                egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)
                                                            }),
                                                        );
                                                        ui.with_layout(
                                                            egui::Layout::bottom_up(egui::Align::Center),
                                                            |ui| {
                                                                let btn_lbl = if host_running {
                                                                    "Host Ready"
                                                                } else {
                                                                    "Enable Hosting"
                                                                };
                                                                if ui
                                                                    .add_sized(
                                                                        [card_w, 34.0],
                                                                        egui::Button::new(
                                                                            egui::RichText::new(btn_lbl)
                                                                                .strong()
                                                                                .color(egui::Color32::WHITE),
                                                                        )
                                                                        .fill(egui::Color32::from_rgb(0x02, 0x84, 0xC7)),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    if host_running {
                                                                        self.tab = ActiveTab::Settings;
                                                                        self.settings_tab = SettingsSubTab::Host;
                                                                    } else {
                                                                        self.auto_host_enabled = true;
                                                                        self.start_hosting();
                                                                    }
                                                                }
                                                            },
                                                        );
                                                    },
                                                );
                                            });
                                    }

                                    // Deduplicate by both peer_id AND display_name so LAN + WAN + ghost entries NEVER duplicate!
                                    let mut shown_peers: Vec<String> = vec![my_peer_id.clone()];
                                    let mut shown_names: Vec<String> =
                                        vec![self.host_name.to_lowercase()];
                                    let mut pending_direct: Option<SocketAddr> = None;
                                    let mut pending_wan: Option<String> = None;

                                    // LAN Discovered Computers (<1ms!)
                                    for h in &lan_list {
                                        let lname = h.beacon.display_name.to_lowercase();
                                        if shown_peers.contains(&h.beacon.peer_id)
                                            || shown_names.contains(&lname)
                                        {
                                            continue;
                                        }
                                        if !q.is_empty() && !lname.contains(&q) {
                                            continue;
                                        }
                                        shown_peers.push(h.beacon.peer_id.clone());
                                        shown_names.push(lname);
                                        egui::Frame::new()
                                            .fill(egui::Color32::from_rgb(0x1E, 0x22, 0x2B))
                                            .stroke(egui::Stroke::new(
                                                1.0_f32,
                                                egui::Color32::from_rgb(0x2F, 0x36, 0x45),
                                            ))
                                            .corner_radius(8.0)
                                            .inner_margin(14.0)
                                            .show(ui, |ui| {
                                                ui.allocate_ui_with_layout(
                                                    egui::vec2(card_w, card_h),
                                                    egui::Layout::top_down(egui::Align::Min),
                                                    |ui| {
                                                        ui.vertical_centered(|ui| {
                                                            ui.add_space(12.0);
                                                            if let Some(logo) = &self.logo_texture {
                                                                ui.image(egui::load::SizedTexture::new(
                                                                    logo.id(),
                                                                    egui::vec2(54.0, 54.0),
                                                                ));
                                                            }
                                                        });
                                                        ui.add_space(20.0);
                                                        ui.label(
                                                            egui::RichText::new(
                                                                h.beacon.display_name.to_uppercase(),
                                                            )
                                                            .strong()
                                                            .size(13.5)
                                                            .color(egui::Color32::WHITE),
                                                        );
                                                        ui.add_space(2.0);
                                                        ui.label(
                                                            egui::RichText::new("Your Computer · Direct LAN")
                                                                .small()
                                                                .color(egui::Color32::from_rgb(0x38, 0xBD, 0xF8)),
                                                        );
                                                        ui.with_layout(
                                                            egui::Layout::bottom_up(egui::Align::Center),
                                                            |ui| {
                                                                if ui
                                                                    .add_sized(
                                                                        [card_w, 34.0],
                                                                        egui::Button::new(
                                                                            egui::RichText::new("Connect")
                                                                                .strong()
                                                                                .color(egui::Color32::WHITE),
                                                                        )
                                                                        .fill(egui::Color32::from_rgb(0x23, 0x28, 0x33))
                                                                        .stroke(egui::Stroke::new(
                                                                            1.0_f32,
                                                                            egui::Color32::from_rgb(0x94, 0xA3, 0xB8),
                                                                        )),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    pending_direct = Some(h.lan_addr);
                                                                }
                                                            },
                                                        );
                                                    },
                                                );
                                            });
                                    }

                                    // WAN Discovered Computers (Zero-VPN Cloud Auto-Pairing!)
                                    for h in &wan_list {
                                        let lname = h.display_name.to_lowercase();
                                        if shown_peers.contains(&h.peer_id)
                                            || shown_names.contains(&lname)
                                        {
                                            continue;
                                        }
                                        if !q.is_empty() && !lname.contains(&q) {
                                            continue;
                                        }
                                        shown_peers.push(h.peer_id.clone());
                                        shown_names.push(lname);
                                        egui::Frame::new()
                                            .fill(egui::Color32::from_rgb(0x1E, 0x22, 0x2B))
                                            .stroke(egui::Stroke::new(
                                                1.0_f32,
                                                egui::Color32::from_rgb(0x2F, 0x36, 0x45),
                                            ))
                                            .corner_radius(8.0)
                                            .inner_margin(14.0)
                                            .show(ui, |ui| {
                                                ui.allocate_ui_with_layout(
                                                    egui::vec2(card_w, card_h),
                                                    egui::Layout::top_down(egui::Align::Min),
                                                    |ui| {
                                                        ui.vertical_centered(|ui| {
                                                            ui.add_space(12.0);
                                                            if let Some(logo) = &self.logo_texture {
                                                                ui.image(egui::load::SizedTexture::new(
                                                                    logo.id(),
                                                                    egui::vec2(54.0, 54.0),
                                                                ));
                                                            }
                                                        });
                                                        ui.add_space(20.0);
                                                        ui.label(
                                                            egui::RichText::new(
                                                                h.display_name.to_uppercase(),
                                                            )
                                                            .strong()
                                                            .size(13.5)
                                                            .color(egui::Color32::WHITE),
                                                        );
                                                        ui.add_space(2.0);
                                                        ui.label(
                                                            egui::RichText::new(format!(
                                                                "Your Computer · WAN ({:?})",
                                                                h.nat_type
                                                            ))
                                                            .small()
                                                            .color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)),
                                                        );
                                                        ui.with_layout(
                                                            egui::Layout::bottom_up(egui::Align::Center),
                                                            |ui| {
                                                                if ui
                                                                    .add_sized(
                                                                        [card_w, 34.0],
                                                                        egui::Button::new(
                                                                            egui::RichText::new("Connect")
                                                                                .strong()
                                                                                .color(egui::Color32::WHITE),
                                                                        )
                                                                        .fill(egui::Color32::from_rgb(0x23, 0x28, 0x33))
                                                                        .stroke(egui::Stroke::new(
                                                                            1.0_f32,
                                                                            egui::Color32::from_rgb(0x94, 0xA3, 0xB8),
                                                                        )),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    pending_wan = Some(h.peer_id.clone());
                                                                }
                                                            },
                                                        );
                                                    },
                                                );
                                            });
                                    }

                                    if let Some(addr) = pending_direct {
                                        self.connect_direct(addr);
                                    } else if let Some(pid) = pending_wan {
                                        self.connect_wan(pid);
                                    }
                                });
                            });
                    });
                }

                // ==================== SETTINGS TAB (EXACT PARSEC SUB-TABS!) ====================
                ActiveTab::Settings => {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Settings")
                                    .size(34.0)
                                    .color(egui::Color32::WHITE),
                            );
                            ui.label(
                                egui::RichText::new("Customize your Rustsec experience.")
                                    .size(13.5)
                                    .color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Check for Updates").clicked() {
                                self.trigger_update_check(false);
                            }
                            ui.label(
                                egui::RichText::new(format!(
                                    "Version {CURRENT_VERSION_NAME} (Build {CURRENT_VERSION_CODE})"
                                ))
                                .small()
                                .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                            );
                        });
                    });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(8.0);

                    // Parsec Horizontal Sub-Tabs
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 18.0;
                        for (sub, title) in [
                            (SettingsSubTab::Client, "Client"),
                            (SettingsSubTab::Host, "Host"),
                            (SettingsSubTab::Network, "Network"),
                            (SettingsSubTab::Diagnostics, "Diagnostics & Perf"),
                        ] {
                            let active = self.settings_tab == sub;
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new(title)
                                            .size(14.0)
                                            .strong()
                                            .color(if active {
                                                egui::Color32::from_rgb(0x38, 0xBD, 0xF8)
                                            } else {
                                                egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)
                                            }),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                self.settings_tab = sub;
                            }
                        }
                    });
                    ui.add_space(18.0);

                    egui::ScrollArea::vertical().show(ui, |ui| match self.settings_tab {
                        SettingsSubTab::Client => {
                            ui.label(
                                egui::RichText::new("CLIENT SETTINGS")
                                    .strong()
                                    .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                            );
                            ui.add_space(12.0);

                            egui::Grid::new("client_settings_grid")
                                .num_columns(2)
                                .spacing([40.0, 18.0])
                                .show(ui, |ui| {
                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new("Streaming Profile").strong().color(egui::Color32::WHITE));
                                        ui.label(egui::RichText::new("Choose between ultra-low-latency 120Hz gaming or sharp text desktop.").small().color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)));
                                    });
                                    ui.horizontal(|ui| {
                                        ui.selectable_value(&mut self.mode, StreamMode::GameLan, "Game LAN 120Hz");
                                        ui.selectable_value(&mut self.mode, StreamMode::GameWan, "Game WAN");
                                        ui.selectable_value(&mut self.mode, StreamMode::Work444, "Work 4:4:4");
                                    });
                                    ui.end_row();

                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new("Max Video Bitrate").strong().color(egui::Color32::WHITE));
                                        ui.label(egui::RichText::new("Higher bitrate = sharper desktop text & video (10 Mbps recommended for office WAN, 25-50 Mbps for LAN).").small().color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)));
                                    });
                                    ui.horizontal(|ui| {
                                        let prev = self.max_bitrate_kbps;
                                        for (kbps, lbl) in [
                                            (5_000u32, "5 Mbps"),
                                            (8_000, "8 Mbps"),
                                            (10_000, "10 Mbps"),
                                            (15_000, "15 Mbps"),
                                            (25_000, "25 Mbps"),
                                            (50_000, "50 Mbps"),
                                        ] {
                                            ui.selectable_value(&mut self.max_bitrate_kbps, kbps, lbl);
                                        }
                                        if self.max_bitrate_kbps != prev {
                                            self.persist_account();
                                            if let Some(tx) = &self.client_input_tx {
                                                let _ = tx.try_send(OutgoingInput::SetMaxBitrateKbps(
                                                    self.max_bitrate_kbps,
                                                ));
                                            }
                                        }
                                    });
                                    ui.end_row();

                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new("Resolution (Parsec-Style Auto Match)").strong().color(egui::Color32::WHITE));
                                        ui.label(egui::RichText::new("Use Client Resolution switches Host PC 1:1 to your laptop/phone screen (zero blur!) & restores on disconnect.").small().color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)));
                                    });
                                    ui.horizontal_wrapped(|ui| {
                                        let prev = self.res_preset;
                                        ui.selectable_value(&mut self.res_preset, ResolutionPreset::UseClient, "Use Client Resolution");
                                        ui.selectable_value(&mut self.res_preset, ResolutionPreset::KeepHost, "Keep Host Resolution");
                                        ui.selectable_value(&mut self.res_preset, ResolutionPreset::Fixed(1920, 1080), "1920x1080");
                                        ui.selectable_value(&mut self.res_preset, ResolutionPreset::Fixed(2560, 1440), "2560x1440");
                                        ui.selectable_value(&mut self.res_preset, ResolutionPreset::Fixed(2400, 1080), "2400x1080 (20:9)");
                                        ui.selectable_value(&mut self.res_preset, ResolutionPreset::Fixed(1600, 900), "1600x900");
                                        ui.selectable_value(&mut self.res_preset, ResolutionPreset::Fixed(1280, 720), "1280x720");
                                        if self.res_preset != prev {
                                            self.persist_account();
                                            if let Some(tx) = &self.client_input_tx {
                                                let _ = tx.try_send(OutgoingInput::SetResolution(self.res_preset));
                                            }
                                        }
                                    });
                                    ui.end_row();

                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new("Quality vs FPS Priority").strong().color(egui::Color32::WHITE));
                                        ui.label(egui::RichText::new("Parsec default: Constant FPS OFF sacrifices slight FPS on bad Wi-Fi to keep image sharp. Lock Bitrate disables auto-cut.").small().color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)));
                                    });
                                    ui.horizontal(|ui| {
                                        if ui.checkbox(&mut self.lock_bitrate, "Lock Bitrate (Anti-Burem)").changed() {
                                            self.persist_account();
                                            if let Some(tx) = &self.client_input_tx {
                                                let _ = tx.try_send(OutgoingInput::SetLockBitrate(self.lock_bitrate));
                                            }
                                        }
                                        if ui.checkbox(&mut self.constant_fps, "Constant FPS").changed() {
                                            self.persist_account();
                                            if let Some(tx) = &self.client_input_tx {
                                                let _ = tx.try_send(OutgoingInput::SetConstantFps(self.constant_fps));
                                            }
                                        }
                                    });
                                    ui.end_row();

                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new("Hardware Decoder Codec").strong().color(egui::Color32::WHITE));
                                        ui.label(egui::RichText::new("Auto picks H.264 QuickSync DXVA on Intel laptops & HEVC on RTX/GTX GPUs.").small().color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)));
                                    });
                                    ui.horizontal(|ui| {
                                        let prev = self.codec_pref;
                                        ui.selectable_value(&mut self.codec_pref, CodecPreference::Auto, "Auto (Recommended)");
                                        ui.selectable_value(&mut self.codec_pref, CodecPreference::H264, "H.264");
                                        ui.selectable_value(&mut self.codec_pref, CodecPreference::Hevc, "HEVC (H.265)");
                                        if self.codec_pref != prev {
                                            if let Some(tx) = &self.client_input_tx {
                                                let _ = tx.try_send(OutgoingInput::SetCodec(self.codec_pref));
                                            }
                                        }
                                    });
                                    ui.end_row();

                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new("Overlay Button").strong().color(egui::Color32::WHITE));
                                        ui.label(egui::RichText::new("Display the top-left Rustsec menu button while streaming (Ctrl+Shift+M).").small().color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)));
                                    });
                                    let mut show_btn = !self.overlay_btn_hidden;
                                    if ui.checkbox(&mut show_btn, "Show Overlay Button").changed() {
                                        self.overlay_btn_hidden = !show_btn;
                                    }
                                    ui.end_row();

                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new("Audio 48kHz").strong().color(egui::Color32::WHITE));
                                        ui.label(egui::RichText::new("Stream 10ms stereo system audio from the remote computer.").small().color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)));
                                    });
                                    ui.checkbox(&mut self.audio_enabled, "Sound ON");
                                    ui.end_row();

                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new("Keyboard Shortcuts").strong().color(egui::Color32::WHITE));
                                        ui.label(egui::RichText::new("Parsec-compatible hotkeys while streaming.").small().color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)));
                                    });
                                    ui.vertical(|ui| {
                                        ui.label("Ctrl + Shift + W  ->  Fullscreen / Windowed");
                                        ui.label("Ctrl + Shift + I   ->  Immersive Mode (Alt+Tab / Win in Remote)");
                                        ui.label("Ctrl + Shift + M  ->  Show / Hide Overlay Menu");
                                        ui.label("Ctrl + Shift + D  ->  Switch Host Monitor");
                                        ui.label("Ctrl + Alt + Z    ->  Detach / Re-attach Mouse & Keyboard");
                                        ui.label("Ctrl + Alt + `    ->  Disconnect Session");
                                    });
                                    ui.end_row();
                                });
                        }

                        SettingsSubTab::Host => {
                            ui.label(
                                egui::RichText::new("HOST SETTINGS (AUTO-START, 0% GPU WHEN IDLE)")
                                    .strong()
                                    .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                            );
                            ui.add_space(12.0);

                            egui::Grid::new("host_settings_grid")
                                .num_columns(2)
                                .spacing([40.0, 16.0])
                                .show(ui, |ui| {
                                    ui.vertical(|ui| {
                                        ui.label(egui::RichText::new("Auto-Host on Launch").strong().color(egui::Color32::WHITE));
                                        ui.label(egui::RichText::new("Automatically makes this PC connectable whenever Rustsec is open.\nGPU capture & NVENC only start when a device actually connects!").small().color(egui::Color32::from_rgb(0x9C, 0xA3, 0xAF)));
                                    });
                                    if ui.checkbox(&mut self.auto_host_enabled, "Enabled (Recommended)").changed() {
                                        self.persist_account();
                                        if self.auto_host_enabled {
                                            self.start_hosting();
                                        } else {
                                            self.stop_hosting();
                                        }
                                    }
                                    ui.end_row();

                                    ui.label(egui::RichText::new("Computer Name").strong().color(egui::Color32::WHITE));
                                    ui.add(egui::TextEdit::singleline(&mut self.host_name).desired_width(240.0));
                                    ui.end_row();

                                    ui.label(egui::RichText::new("UDP Stream Port").strong().color(egui::Color32::WHITE));
                                    ui.add(egui::DragValue::new(&mut self.host_port).range(1024..=65535));
                                    ui.end_row();

                                    ui.label(egui::RichText::new("Detected Hardware").strong().color(egui::Color32::WHITE));
                                    ui.label(&gpu_summary);
                                    ui.end_row();

                                    ui.label(egui::RichText::new("Host Network / NAT").strong().color(egui::Color32::WHITE));
                                    ui.label(format!("LAN {lan_ip}:{} | STUN {:?} ({:?})", self.host_port, public_addr, nat_type));
                                    ui.end_row();
                                });

                            ui.add_space(14.0);
                            if ui.button("Apply & Restart Host Service").clicked() {
                                self.persist_account();
                                self.stop_hosting();
                                if self.auto_host_enabled {
                                    self.start_hosting();
                                }
                            }
                        }

                        SettingsSubTab::Network => {
                            ui.label(
                                egui::RichText::new("NETWORK & ZERO-CONFIG SIGNALING")
                                    .strong()
                                    .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                            );
                            ui.add_space(12.0);

                            let active_sig = self
                                .effective_signaling_url()
                                .unwrap_or_else(|| "Resolving automatically...".into());
                            ui.label(
                                egui::RichText::new(format!("Active Signaling Server: {active_sig}"))
                                    .color(egui::Color32::from_rgb(0x4A, 0xDE, 0x80)),
                            );
                            ui.add_space(10.0);
                            ui.label("Custom Signaling Server URL (Leave BLANK for automatic Parsec-style pairing!):");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.custom_signaling_url)
                                    .desired_width(420.0)
                                    .hint_text("Auto (Zero-Config — no URL needed!)"),
                            );
                            ui.add_space(10.0);
                            if ui.button("Save & Reconnect Signaling").clicked() {
                                self.persist_account();
                                self.stop_hosting();
                                if self.auto_host_enabled {
                                    self.start_hosting();
                                }
                                self.scan_computers();
                            }
                        }

                        SettingsSubTab::Diagnostics => {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("PERFORMANCE & DIAGNOSTIC REPORT")
                                        .strong()
                                        .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                                );
                                ui.add_space(14.0);
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("Copy Perf Report")
                                                .strong()
                                                .color(egui::Color32::WHITE),
                                        )
                                        .fill(egui::Color32::from_rgb(0x02, 0x84, 0xC7)),
                                    )
                                    .clicked()
                                {
                                    let report = self
                                        .shared
                                        .lock()
                                        .unwrap()
                                        .build_perf_report(CURRENT_VERSION_NAME, self.mode);
                                    ctx.copy_text(report);
                                    self.shared
                                        .lock()
                                        .unwrap()
                                        .log("Copied Performance & Diagnostic Report to clipboard!");
                                }
                            });
                            ui.add_space(10.0);
                            let report_preview = self
                                .shared
                                .lock()
                                .unwrap()
                                .build_perf_report(CURRENT_VERSION_NAME, self.mode);
                            egui::Frame::new()
                                .fill(egui::Color32::from_rgb(0x10, 0x12, 0x18))
                                .corner_radius(6.0)
                                .inner_margin(12.0)
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(report_preview)
                                            .monospace()
                                            .small()
                                            .color(egui::Color32::from_rgb(0xCB, 0xD5, 0xE1)),
                                    );
                                });
                        }
                    });
                }

                // ==================== 4. LIVE STREAM VIEW (EDGE-TO-EDGE PARSEC!) ====================
                ActiveTab::StreamView => {
                    if let Some(until) = self.toast_until {
                        if std::time::Instant::now() < until {
                            ctx.request_repaint();
                            egui::Area::new(egui::Id::new("rustsec_toast_banner"))
                                .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 14.0))
                                .order(egui::Order::Foreground)
                                .show(ctx, |ui| {
                                    egui::Frame::new()
                                        .fill(egui::Color32::from_rgba_unmultiplied(29, 78, 216, 235))
                                        .corner_radius(8.0)
                                        .inner_margin(egui::Margin::symmetric(16, 8))
                                        .show(ui, |ui| {
                                            ui.label(
                                                egui::RichText::new(&self.toast_text)
                                                    .color(egui::Color32::WHITE)
                                                    .strong(),
                                            );
                                        });
                                });
                        } else {
                            self.toast_until = None;
                        }
                    }

                    if self.show_hud || self.overlay_menu_open {
                        egui::Area::new(egui::Id::new("rustsec_stats_bar"))
                            .fixed_pos(egui::pos2(60.0, 10.0))
                            .order(egui::Order::Foreground)
                            .show(ctx, |ui| {
                                egui::Frame::new()
                                    .fill(egui::Color32::from_rgba_unmultiplied(16, 18, 24, 220))
                                    .corner_radius(6.0)
                                    .inner_margin(egui::Margin::symmetric(12, 6))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(format!("Path: {}", hud.path_label))
                                                    .strong()
                                                    .color(egui::Color32::from_rgb(0x4A, 0xDE, 0x80)),
                                            );
                                            ui.separator();
                                            ui.label(format!("Network: {:.1} ms", hud.rtt_ms));
                                            ui.separator();
                                            ui.label(format!("FPS: {:.0}/{:.0}", hud.fps, hud.rx_fps));
                                            ui.separator();
                                            ui.label(format!("Bitrate: {:.1} Mbps", hud.bitrate_kbps as f32 / 1000.0));
                                            ui.separator();
                                            ui.label(format!("Dec: {:.1} ms (max {:.1})", hud.capture_or_decode_ms, hud.max_decode_ms));
                                            ui.separator();
                                            ui.label(format!("Codec: {}", hud.codec_label));
                                            ui.separator();
                                            ui.label(format!("Loss: {:.1}%", hud.loss_percent));
                                            if self.immersive_mode {
                                                ui.separator();
                                                ui.label(
                                                    egui::RichText::new("IMMERSIVE")
                                                        .strong()
                                                        .color(egui::Color32::from_rgb(0x38, 0xBD, 0xF8)),
                                                );
                                            }
                                        });
                                    });
                            });
                    }

                    // Parsec-style floating top-left Rustsec Logo button
                    if !self.overlay_btn_hidden || self.overlay_menu_open {
                        egui::Area::new(egui::Id::new("rustsec_parsec_btn"))
                            .fixed_pos(egui::pos2(12.0, 10.0))
                            .order(egui::Order::Foreground)
                            .show(ctx, |ui| {
                                let btn = if let Some(logo) = &self.logo_texture {
                                    egui::Button::image(egui::load::SizedTexture::new(
                                        logo.id(),
                                        egui::vec2(26.0, 26.0),
                                    ))
                                } else {
                                    egui::Button::new(egui::RichText::new("R").strong())
                                };
                                if ui
                                    .add(
                                        btn.fill(egui::Color32::from_rgba_unmultiplied(20, 24, 34, 215))
                                            .corner_radius(6.0),
                                    )
                                    .on_hover_text("Rustsec Menu (Ctrl+Shift+M)")
                                    .clicked()
                                {
                                    self.overlay_menu_open = !self.overlay_menu_open;
                                    if !self.overlay_menu_open {
                                        self.video_settings_open = false;
                                        self.resolution_submenu_open = false;
                                    }
                                }
                            });
                    }

                    if !self.overlay_menu_open {
                        self.video_settings_open = false;
                        self.resolution_submenu_open = false;
                    }

                    if self.overlay_menu_open {
                        egui::Area::new(egui::Id::new("rustsec_parsec_menu"))
                            .fixed_pos(egui::pos2(12.0, 50.0))
                            .order(egui::Order::Foreground)
                            .show(ctx, |ui| {
                                egui::Frame::new()
                                    .fill(egui::Color32::from_rgba_unmultiplied(22, 25, 34, 246))
                                    .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(51, 65, 85)))
                                    .corner_radius(8.0)
                                    .inner_margin(10.0)
                                    .show(ui, |ui| {
                                        ui.set_min_width(250.0);
                                        if ui.button("Hide Button           Ctrl+Shift+M").clicked() {
                                            self.overlay_btn_hidden = true;
                                            self.overlay_menu_open = false;
                                            self.show_toast("Overlay button hidden — press Ctrl+Shift+M to show menu");
                                        }
                                        let fs_label = if self.is_fullscreen {
                                            "Windowed              Ctrl+Shift+W"
                                        } else {
                                            "Fullscreen            Ctrl+Shift+W"
                                        };
                                        if ui.button(fs_label).clicked() {
                                            self.overlay_menu_open = false;
                                            self.toggle_fullscreen(ctx);
                                        }
                                        let imm_label = if self.immersive_mode {
                                            "Immersive Mode: ON    Ctrl+Shift+I"
                                        } else {
                                            "Immersive Mode: OFF   Ctrl+Shift+I"
                                        };
                                        if ui.button(imm_label).clicked() {
                                            self.toggle_immersive();
                                        }
                                        // Parsec-style Video Settings cascading submenu trigger!
                                        let vid_btn = egui::Button::new(
                                            egui::RichText::new("Video Settings        >")
                                                .strong()
                                                .color(if self.video_settings_open {
                                                    egui::Color32::from_rgb(0x38, 0xBD, 0xF8)
                                                } else {
                                                    egui::Color32::WHITE
                                                }),
                                        )
                                        .fill(if self.video_settings_open {
                                            egui::Color32::from_rgb(30, 41, 59)
                                        } else {
                                            egui::Color32::TRANSPARENT
                                        });
                                        if ui.add_sized([248.0, 26.0], vid_btn).clicked() {
                                            self.video_settings_open = !self.video_settings_open;
                                            if !self.video_settings_open {
                                                self.resolution_submenu_open = false;
                                            }
                                        }
                                        if ui.button("Switch Monitor        Ctrl+Shift+D").clicked() {
                                            self.overlay_menu_open = false;
                                            if let Some(tx) = &self.client_input_tx {
                                                let _ = tx.try_send(OutgoingInput::SwitchMonitor);
                                                self.show_toast("Switching Host Monitor...");
                                            }
                                        }
                                        if ui.button("Send Task Manager     Ctrl+Shift+Esc").clicked() {
                                            self.overlay_menu_open = false;
                                            if let Some(tx) = &self.client_input_tx {
                                                for &(vk, p) in &[
                                                    (0x11u16, true),
                                                    (0x10, true),
                                                    (0x1B, true),
                                                    (0x1B, false),
                                                    (0x10, false),
                                                    (0x11, false),
                                                ] {
                                                    let _ = tx.try_send(OutgoingInput::Key(InputKeyEvent {
                                                        vk_code: vk,
                                                        scan_code: 0,
                                                        pressed: p,
                                                        extended: false,
                                                    }));
                                                }
                                            }
                                        }
                                        ui.separator();
                                        ui.checkbox(&mut self.show_hud, "Pin Stats Bar");
                                        ui.checkbox(&mut self.input_forwarding_enabled, "Mouse & Keyboard (Ctrl+Alt+Z)");
                                        if ui.checkbox(&mut self.audio_enabled, "Sound ON").changed() {
                                            if let Some(tx) = &self.client_input_tx {
                                                let _ = tx.try_send(OutgoingInput::SetAudioEnabled(self.audio_enabled));
                                            }
                                        }
                                        if ui
                                            .checkbox(
                                                &mut self.clipboard_sync_enabled,
                                                "Clipboard Sync (Text & Images)",
                                            )
                                            .changed()
                                        {
                                            if let Some(tx) = &self.client_input_tx {
                                                let _ = tx.try_send(OutgoingInput::SetClipboardSync(
                                                    self.clipboard_sync_enabled,
                                                ));
                                            }
                                        }
                                        ui.checkbox(
                                            &mut self.hide_local_cursor,
                                            "Hide Local Cursor (Game Mode)",
                                        );
                                        ui.separator();
                                        ui.horizontal(|ui| {
                                            ui.label(format!("Zoom: {:.0}%", self.zoom_level * 100.0));
                                            if ui.small_button("-").clicked() {
                                                self.zoom_level = (self.zoom_level - 0.25).max(1.0);
                                            }
                                            if ui.small_button("+").clicked() {
                                                self.zoom_level = (self.zoom_level + 0.25).min(4.0);
                                            }
                                            if ui.small_button("1x").clicked() {
                                                self.zoom_level = 1.0;
                                                self.pan_offset = egui::Vec2::ZERO;
                                            }
                                        });
                                        ui.separator();
                                        if ui.button("Copy Perf Report (Diagnostics)").clicked() {
                                            let report = self
                                                .shared
                                                .lock()
                                                .unwrap()
                                                .build_perf_report(CURRENT_VERSION_NAME, self.mode);
                                            ctx.copy_text(report);
                                            self.overlay_menu_open = false;
                                            self.show_toast("Perf Report copied to clipboard — paste into chat!");
                                        }
                                        if ui.button("Back to Computers").clicked() {
                                            self.overlay_menu_open = false;
                                            if self.is_fullscreen {
                                                self.is_fullscreen = false;
                                                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                                            }
                                            self.remote_texture = None;
                                            self.tab = ActiveTab::Computers;
                                        }
                                        if client_running {
                                            if ui
                                                .button(
                                                    egui::RichText::new("Disconnect            Ctrl+Alt+`")
                                                        .strong()
                                                        .color(egui::Color32::from_rgb(0xF8, 0x71, 0x71)),
                                                )
                                                .clicked()
                                            {
                                                self.overlay_menu_open = false;
                                                if self.is_fullscreen {
                                                    self.is_fullscreen = false;
                                                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                                                }
                                                self.disconnect_client();
                                                self.remote_texture = None;
                                                self.tab = ActiveTab::Computers;
                                            }
                                        }
                                    });
                            });

                        // Parsec-exact Column 2: Video Settings floating submenu
                        if self.video_settings_open {
                            egui::Area::new(egui::Id::new("rustsec_video_settings_menu"))
                                .fixed_pos(egui::pos2(284.0, 50.0))
                                .order(egui::Order::Foreground)
                                .show(ctx, |ui| {
                                    egui::Frame::new()
                                        .fill(egui::Color32::from_rgba_unmultiplied(20, 23, 31, 248))
                                        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(51, 65, 85)))
                                        .corner_radius(8.0)
                                        .inner_margin(10.0)
                                        .show(ui, |ui| {
                                            ui.set_min_width(235.0);
                                            ui.label(
                                                egui::RichText::new("VIDEO SETTINGS")
                                                    .small()
                                                    .strong()
                                                    .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                                            );
                                            ui.add_space(6.0);

                                            let res_btn = egui::Button::new(
                                                egui::RichText::new(format!(
                                                    "Resolution: {}  >",
                                                    match self.res_preset {
                                                        ResolutionPreset::UseClient => "Client".into(),
                                                        ResolutionPreset::KeepHost => "Host".into(),
                                                        ResolutionPreset::Fixed(w, h) => format!("{w}x{h}"),
                                                    }
                                                ))
                                                .color(if self.resolution_submenu_open {
                                                    egui::Color32::from_rgb(0x38, 0xBD, 0xF8)
                                                } else {
                                                    egui::Color32::WHITE
                                                }),
                                            );
                                            if ui.add_sized([232.0, 26.0], res_btn).clicked() {
                                                self.resolution_submenu_open = !self.resolution_submenu_open;
                                            }

                                            ui.add_space(6.0);
                                            ui.label(
                                                egui::RichText::new("Bandwidth Limit")
                                                    .small()
                                                    .color(egui::Color32::from_rgb(0xCB, 0xD5, 0xE1)),
                                            );
                                            ui.horizontal_wrapped(|ui| {
                                                let prev = self.max_bitrate_kbps;
                                                for (kbps, lbl) in [
                                                    (5_000u32, "5M"),
                                                    (8_000, "8M"),
                                                    (10_000, "10M"),
                                                    (15_000, "15M"),
                                                    (25_000, "25M"),
                                                    (50_000, "50M"),
                                                ] {
                                                    ui.selectable_value(&mut self.max_bitrate_kbps, kbps, lbl);
                                                }
                                                if self.max_bitrate_kbps != prev {
                                                    self.persist_account();
                                                    if let Some(tx) = &self.client_input_tx {
                                                        let _ = tx.try_send(OutgoingInput::SetMaxBitrateKbps(
                                                            self.max_bitrate_kbps,
                                                        ));
                                                    }
                                                    self.show_toast(format!(
                                                        "Bandwidth Limit -> {} Mbps",
                                                        self.max_bitrate_kbps / 1000
                                                    ));
                                                }
                                            });

                                            ui.add_space(6.0);
                                            ui.label(
                                                egui::RichText::new("Codec")
                                                    .small()
                                                    .color(egui::Color32::from_rgb(0xCB, 0xD5, 0xE1)),
                                            );
                                            ui.horizontal(|ui| {
                                                let prev = self.codec_pref;
                                                ui.selectable_value(&mut self.codec_pref, CodecPreference::Auto, "Auto");
                                                ui.selectable_value(&mut self.codec_pref, CodecPreference::H264, "H.264");
                                                ui.selectable_value(&mut self.codec_pref, CodecPreference::Hevc, "H.265");
                                                if self.codec_pref != prev {
                                                    if let Some(tx) = &self.client_input_tx {
                                                        let _ = tx.try_send(OutgoingInput::SetCodec(self.codec_pref));
                                                    }
                                                    self.show_toast(format!("Switching Codec -> {:?}", self.codec_pref));
                                                }
                                            });

                                            ui.separator();
                                            if ui
                                                .checkbox(&mut self.lock_bitrate, "Lock Bitrate (Anti-Burem)")
                                                .on_hover_text("Keeps bitrate locked to your Bandwidth Limit without auto-lowering on minor Wi-Fi jitter.")
                                                .changed()
                                            {
                                                self.persist_account();
                                                if let Some(tx) = &self.client_input_tx {
                                                    let _ = tx.try_send(OutgoingInput::SetLockBitrate(self.lock_bitrate));
                                                }
                                                self.show_toast(if self.lock_bitrate {
                                                    "Lock Bitrate ON — constant crisp quality!"
                                                } else {
                                                    "Lock Bitrate OFF — smooth adaptive bitrate"
                                                });
                                            }
                                            if ui
                                                .checkbox(&mut self.constant_fps, "Constant FPS")
                                                .on_hover_text("OFF (Parsec default): prioritizes image sharpness by easing FPS slightly on slow Wi-Fi. ON: keeps locked 60/120 FPS.")
                                                .changed()
                                            {
                                                self.persist_account();
                                                if let Some(tx) = &self.client_input_tx {
                                                    let _ = tx.try_send(OutgoingInput::SetConstantFps(self.constant_fps));
                                                }
                                                self.show_toast(if self.constant_fps {
                                                    "Constant FPS ON"
                                                } else {
                                                    "Quality-First Mode (Parsec Default)"
                                                });
                                            }
                                        });
                                });
                        }

                        // Parsec-exact Column 3: Resolution preset picker (switches Host PC natively & restores on disconnect!)
                        if self.video_settings_open && self.resolution_submenu_open {
                            egui::Area::new(egui::Id::new("rustsec_resolution_menu"))
                                .fixed_pos(egui::pos2(544.0, 50.0))
                                .order(egui::Order::Foreground)
                                .show(ctx, |ui| {
                                    egui::Frame::new()
                                        .fill(egui::Color32::from_rgba_unmultiplied(18, 21, 28, 250))
                                        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(51, 65, 85)))
                                        .corner_radius(8.0)
                                        .inner_margin(8.0)
                                        .show(ui, |ui| {
                                            ui.set_min_width(225.0);
                                            let (cw, ch) = rustsec_capture::display::primary_screen_resolution();
                                            let options: Vec<(ResolutionPreset, String)> = vec![
                                                (ResolutionPreset::UseClient, format!("Use Client Resolution ({cw}x{ch})")),
                                                (ResolutionPreset::KeepHost, "Keep Host Resolution".into()),
                                                (ResolutionPreset::Fixed(2560, 1440), "2560x1440 (16:9)".into()),
                                                (ResolutionPreset::Fixed(2400, 1080), "2400x1080 (20:9 Mobile)".into()),
                                                (ResolutionPreset::Fixed(1920, 1200), "1920x1200 (16:10)".into()),
                                                (ResolutionPreset::Fixed(1920, 1080), "1920x1080 (16:9)".into()),
                                                (ResolutionPreset::Fixed(1680, 1050), "1680x1050 (16:10)".into()),
                                                (ResolutionPreset::Fixed(1600, 900), "1600x900 (16:9)".into()),
                                                (ResolutionPreset::Fixed(1366, 768), "1366x768 (16:9)".into()),
                                                (ResolutionPreset::Fixed(1280, 720), "1280x720 (16:9)".into()),
                                            ];
                                            for (idx, (preset, label)) in options.into_iter().enumerate() {
                                                if idx == 2 {
                                                    ui.separator();
                                                }
                                                let active = self.res_preset == preset;
                                                let text = if active {
                                                    format!("* {label}")
                                                } else {
                                                    format!("  {label}")
                                                };
                                                if ui
                                                    .add_sized(
                                                        [222.0, 24.0],
                                                        egui::Button::new(
                                                            egui::RichText::new(text).color(if active {
                                                                egui::Color32::from_rgb(0x38, 0xBD, 0xF8)
                                                            } else {
                                                                egui::Color32::from_rgb(0xE2, 0xE8, 0xF0)
                                                            }),
                                                        )
                                                        .fill(if active {
                                                            egui::Color32::from_rgb(28, 39, 56)
                                                        } else {
                                                            egui::Color32::TRANSPARENT
                                                        }),
                                                    )
                                                    .clicked()
                                                {
                                                    self.res_preset = preset;
                                                    self.persist_account();
                                                    if let Some(tx) = &self.client_input_tx {
                                                        let _ = tx.try_send(OutgoingInput::SetResolution(preset));
                                                    }
                                                    self.show_toast(format!("Resolution -> {label}"));
                                                    self.resolution_submenu_open = false;
                                                    self.video_settings_open = false;
                                                    self.overlay_menu_open = false;
                                                }
                                            }
                                        });
                                });
                        }
                    }

                    // Parsec-style Seamless Auto-Reconnect Banner (Wi-Fi switch / Host restart recovery!)
                    if reconnecting {
                        self.last_frame_id = 0;
                        ctx.request_repaint_after(Duration::from_millis(200));
                        egui::Area::new(egui::Id::new("rustsec_reconnecting_banner"))
                            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 52.0))
                            .order(egui::Order::Foreground)
                            .show(ctx, |ui| {
                                egui::Frame::new()
                                    .fill(egui::Color32::from_rgba_unmultiplied(180, 83, 9, 240))
                                    .stroke(egui::Stroke::new(
                                        1.0_f32,
                                        egui::Color32::from_rgb(251, 191, 36),
                                    ))
                                    .corner_radius(8.0)
                                    .inner_margin(egui::Margin::symmetric(16, 9))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label(
                                                egui::RichText::new(if reconnect_status.is_empty() {
                                                    "Connection interrupted — reconnecting automatically..."
                                                } else {
                                                    &reconnect_status
                                                })
                                                .strong()
                                                .color(egui::Color32::WHITE),
                                            );
                                            ui.add_space(10.0);
                                            if ui.small_button("Cancel").clicked() {
                                                self.overlay_menu_open = false;
                                                if self.is_fullscreen {
                                                    self.is_fullscreen = false;
                                                    ctx.send_viewport_cmd(
                                                        egui::ViewportCommand::Fullscreen(false),
                                                    );
                                                }
                                                self.disconnect_client();
                                                self.remote_texture = None;
                                                self.tab = ActiveTab::Computers;
                                            }
                                        });
                                    });
                            });
                    }

                    // Zero-copy frame handoff + recycled RGBA buffer (eliminates 500 MB/s VirtualAlloc churn!)
                    let latest = {
                        let mut st = self.shared.lock().unwrap();
                        if st.latest_frame.as_ref().map(|f| f.frame_id) != Some(self.last_frame_id) {
                            st.latest_frame.take()
                        } else {
                            None
                        }
                    };
                    if let Some(frame) = latest {
                        self.last_frame_id = frame.frame_id;
                        let img = egui::ColorImage::from_rgba_unmultiplied(
                            [frame.width, frame.height],
                            &frame.rgba,
                        );
                        // Immediately return the 8.3 MB buffer back to the DXVA decoder thread for zero-alloc reuse!
                        {
                            let mut st = self.shared.lock().unwrap();
                            if st.spare_rgba_buf.is_none() {
                                st.spare_rgba_buf = Some(frame.rgba);
                            }
                        }
                        if let Some(tex) = &mut self.remote_texture {
                            tex.set(img, egui::TextureOptions::LINEAR);
                        } else {
                            self.remote_texture = Some(ctx.load_texture(
                                "rustsec_remote_frame",
                                img,
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                    }

                    if let Some(tex) = &self.remote_texture {
                        let full_rect = ui.max_rect();
                        let tex_size = tex.size_vec2();
                        let fit_scale = (full_rect.width() / tex_size.x).min(full_rect.height() / tex_size.y);
                        let display_size = tex_size * fit_scale * self.zoom_level;
                        let img_rect = egui::Rect::from_center_size(full_rect.center(), display_size);

                        let response = ui.put(
                            img_rect,
                            egui::Image::from_texture(egui::load::SizedTexture::new(
                                tex.id(),
                                display_size,
                            ))
                            .sense(egui::Sense::click_and_drag()),
                        );

                        if self.input_forwarding_enabled && !self.overlay_menu_open {
                            // Always keep your crisp 0ms local laptop cursor visible!
                            // (Host PC's cursor is automatically hidden by HostCursorHider during the session!)
                            // Only hide local cursor if user explicitly toggles Game Mode.
                            if response.hovered() && self.hide_local_cursor {
                                ctx.set_cursor_icon(egui::CursorIcon::None);
                            }

                            if let Some(tx) = self.client_input_tx.as_ref() {
                                if let Some(pos) = response.hover_pos() {
                                    let rect = response.rect;
                                    let nx = (((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0)
                                        * 65535.0) as i32;
                                    let ny = (((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0)
                                        * 65535.0) as i32;
                                    let (buttons, scroll_y) = ui.input(|i| {
                                        let mut b = 0u8;
                                        if i.pointer.primary_down() {
                                            b |= 0x01;
                                        }
                                        if i.pointer.secondary_down() {
                                            b |= 0x02;
                                        }
                                        if i.pointer.middle_down() {
                                            b |= 0x04;
                                        }
                                        (b, i.smooth_scroll_delta.y)
                                    });
                                    let wheel_delta = if scroll_y.abs() > 1.0 {
                                        (scroll_y * 3.0).clamp(-360.0, 360.0) as i16
                                    } else {
                                        0
                                    };
                                    let cur_mouse = (nx, ny, buttons);
                                    let buttons_changed = buttons != self.last_mouse_sent.2;
                                    let moved = cur_mouse != self.last_mouse_sent;
                                    let move_ready = moved
                                        && self.last_mouse_sent_at.elapsed()
                                            >= Duration::from_millis(8);
                                    if buttons_changed || wheel_delta != 0 || move_ready {
                                        self.last_mouse_sent = cur_mouse;
                                        self.last_mouse_sent_at = std::time::Instant::now();
                                        let _ = tx.try_send(OutgoingInput::Mouse(InputMouseEvent {
                                            absolute: true,
                                            x: nx,
                                            y: ny,
                                            buttons,
                                            wheel_delta,
                                        }));
                                    }
                                }

                                let (cur_ctrl, cur_shift, cur_alt) = ui.input(|i| {
                                    (i.modifiers.ctrl, i.modifiers.shift, i.modifiers.alt)
                                });
                                if cur_ctrl != self.prev_ctrl {
                                    self.prev_ctrl = cur_ctrl;
                                    let _ = tx.try_send(OutgoingInput::Key(InputKeyEvent {
                                        vk_code: 0x11,
                                        scan_code: 0,
                                        pressed: cur_ctrl,
                                        extended: false,
                                    }));
                                }
                                if cur_shift != self.prev_shift {
                                    self.prev_shift = cur_shift;
                                    let _ = tx.try_send(OutgoingInput::Key(InputKeyEvent {
                                        vk_code: 0x10,
                                        scan_code: 0,
                                        pressed: cur_shift,
                                        extended: false,
                                    }));
                                }
                                if cur_alt != self.prev_alt {
                                    self.prev_alt = cur_alt;
                                    let _ = tx.try_send(OutgoingInput::Key(InputKeyEvent {
                                        vk_code: 0x12,
                                        scan_code: 0,
                                        pressed: cur_alt,
                                        extended: false,
                                    }));
                                }

                                // Collect keyboard + clipboard events!
                                // CRITICAL: egui-winit converts Ctrl+C/X/V into Event::Copy/Cut/Paste, AND when the
                                // clipboard holds an IMAGE or FILE (no text), egui-winit SWALLOWS Ctrl+V completely!
                                // We handle Event::Copy/Cut/Paste + check GetAsyncKeyState(VK_V) fallback so pasting
                                // BOTH text and WhatsApp/Snipping Tool images ALWAYS works cleanly!
                                let mut flush_clip_before_paste = false;
                                let mut v_handled = false;
                                let mut key_events: Vec<InputKeyEvent> = Vec::new();
                                ui.input(|i| {
                                    let cs = i.modifiers.ctrl && i.modifiers.shift;
                                    let ca = i.modifiers.ctrl && i.modifiers.alt;
                                    for ev in &i.events {
                                        match ev {
                                            egui::Event::Copy => {
                                                key_events.push(InputKeyEvent {
                                                    vk_code: 0x11,
                                                    scan_code: 0,
                                                    pressed: true,
                                                    extended: false,
                                                });
                                                key_events.push(InputKeyEvent {
                                                    vk_code: 0x43, // C
                                                    scan_code: 0,
                                                    pressed: true,
                                                    extended: false,
                                                });
                                                key_events.push(InputKeyEvent {
                                                    vk_code: 0x43,
                                                    scan_code: 0,
                                                    pressed: false,
                                                    extended: false,
                                                });
                                                if !i.modifiers.ctrl {
                                                    key_events.push(InputKeyEvent {
                                                        vk_code: 0x11,
                                                        scan_code: 0,
                                                        pressed: false,
                                                        extended: false,
                                                    });
                                                }
                                            }
                                            egui::Event::Cut => {
                                                key_events.push(InputKeyEvent {
                                                    vk_code: 0x11,
                                                    scan_code: 0,
                                                    pressed: true,
                                                    extended: false,
                                                });
                                                key_events.push(InputKeyEvent {
                                                    vk_code: 0x58, // X
                                                    scan_code: 0,
                                                    pressed: true,
                                                    extended: false,
                                                });
                                                key_events.push(InputKeyEvent {
                                                    vk_code: 0x58,
                                                    scan_code: 0,
                                                    pressed: false,
                                                    extended: false,
                                                });
                                                if !i.modifiers.ctrl {
                                                    key_events.push(InputKeyEvent {
                                                        vk_code: 0x11,
                                                        scan_code: 0,
                                                        pressed: false,
                                                        extended: false,
                                                    });
                                                }
                                            }
                                            egui::Event::Paste(_text) => {
                                                v_handled = true;
                                                flush_clip_before_paste = true;
                                                key_events.push(InputKeyEvent {
                                                    vk_code: 0x11,
                                                    scan_code: 0,
                                                    pressed: true,
                                                    extended: false,
                                                });
                                                key_events.push(InputKeyEvent {
                                                    vk_code: 0x56, // V
                                                    scan_code: 0,
                                                    pressed: true,
                                                    extended: false,
                                                });
                                                key_events.push(InputKeyEvent {
                                                    vk_code: 0x56,
                                                    scan_code: 0,
                                                    pressed: false,
                                                    extended: false,
                                                });
                                                if !i.modifiers.ctrl {
                                                    key_events.push(InputKeyEvent {
                                                        vk_code: 0x11,
                                                        scan_code: 0,
                                                        pressed: false,
                                                        extended: false,
                                                    });
                                                }
                                            }
                                            egui::Event::Key {
                                                key,
                                                pressed,
                                                ..
                                            } => {
                                                if cs
                                                    && matches!(
                                                        key,
                                                        egui::Key::W
                                                            | egui::Key::M
                                                            | egui::Key::I
                                                            | egui::Key::D
                                                    )
                                                {
                                                    continue;
                                                }
                                                if ca
                                                    && matches!(
                                                        key,
                                                        egui::Key::Backtick | egui::Key::Z
                                                    )
                                                {
                                                    continue;
                                                }
                                                if *key == egui::Key::V && *pressed && i.modifiers.ctrl {
                                                    v_handled = true;
                                                    flush_clip_before_paste = true;
                                                }
                                                if let Some((vk, ext)) = egui_key_to_vk(*key) {
                                                    key_events.push(InputKeyEvent {
                                                        vk_code: vk,
                                                        scan_code: 0,
                                                        pressed: *pressed,
                                                        extended: ext,
                                                    });
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                });
                                // Catch Ctrl+V swallowed by egui-winit when clipboard holds an image (WhatsApp/Snipping Tool) or file!
                                #[cfg(windows)]
                                {
                                    let v_phys_down = unsafe {
                                        (windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(
                                            0x56,
                                        ) as u16
                                            & 0x8000)
                                            != 0
                                    };
                                    let ctrl_only = cur_ctrl && !cur_shift && !cur_alt;
                                    if ctrl_only
                                        && v_phys_down
                                        && !self.prev_ctrl_v_down
                                        && !v_handled
                                    {
                                        flush_clip_before_paste = true;
                                        key_events.push(InputKeyEvent {
                                            vk_code: 0x11,
                                            scan_code: 0,
                                            pressed: true,
                                            extended: false,
                                        });
                                        key_events.push(InputKeyEvent {
                                            vk_code: 0x56,
                                            scan_code: 0,
                                            pressed: true,
                                            extended: false,
                                        });
                                        key_events.push(InputKeyEvent {
                                            vk_code: 0x56,
                                            scan_code: 0,
                                            pressed: false,
                                            extended: false,
                                        });
                                    }
                                    self.prev_ctrl_v_down = ctrl_only && v_phys_down;
                                }
                                if flush_clip_before_paste {
                                    let _ = tx.try_send(OutgoingInput::FlushClipboardNow);
                                }
                                for kev in key_events {
                                    let _ = tx.try_send(OutgoingInput::Key(kev));
                                }
                            }
                        }
                    } else {
                        ui.centered_and_justified(|ui| {
                            ui.label(
                                egui::RichText::new("Connecting to remote computer...")
                                    .size(15.0)
                                    .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                            );
                        });
                    }
                }
            }
        });
    }
}

fn egui_key_to_vk(key: egui::Key) -> Option<(u16, bool)> {
    use egui::Key;
    Some(match key {
        Key::A => (0x41, false),
        Key::B => (0x42, false),
        Key::C => (0x43, false),
        Key::D => (0x44, false),
        Key::E => (0x45, false),
        Key::F => (0x46, false),
        Key::G => (0x47, false),
        Key::H => (0x48, false),
        Key::I => (0x49, false),
        Key::J => (0x4A, false),
        Key::K => (0x4B, false),
        Key::L => (0x4C, false),
        Key::M => (0x4D, false),
        Key::N => (0x4E, false),
        Key::O => (0x4F, false),
        Key::P => (0x50, false),
        Key::Q => (0x51, false),
        Key::R => (0x52, false),
        Key::S => (0x53, false),
        Key::T => (0x54, false),
        Key::U => (0x55, false),
        Key::V => (0x56, false),
        Key::W => (0x57, false),
        Key::X => (0x58, false),
        Key::Y => (0x59, false),
        Key::Z => (0x5A, false),
        Key::Num0 => (0x30, false),
        Key::Num1 => (0x31, false),
        Key::Num2 => (0x32, false),
        Key::Num3 => (0x33, false),
        Key::Num4 => (0x34, false),
        Key::Num5 => (0x35, false),
        Key::Num6 => (0x36, false),
        Key::Num7 => (0x37, false),
        Key::Num8 => (0x38, false),
        Key::Num9 => (0x39, false),
        Key::F1 => (0x70, false),
        Key::F2 => (0x71, false),
        Key::F3 => (0x72, false),
        Key::F4 => (0x73, false),
        Key::F5 => (0x74, false),
        Key::F6 => (0x75, false),
        Key::F7 => (0x76, false),
        Key::F8 => (0x77, false),
        Key::F9 => (0x78, false),
        Key::F10 => (0x79, false),
        Key::F11 => (0x7A, false),
        Key::F12 => (0x7B, false),
        Key::Escape => (0x1B, false),
        Key::Tab => (0x09, false),
        Key::Backspace => (0x08, false),
        Key::Enter => (0x0D, false),
        Key::Space => (0x20, false),
        Key::ArrowLeft => (0x25, true),
        Key::ArrowUp => (0x26, true),
        Key::ArrowRight => (0x27, true),
        Key::ArrowDown => (0x28, true),
        Key::Insert => (0x2D, true),
        Key::Delete => (0x2E, true),
        Key::Home => (0x24, true),
        Key::End => (0x23, true),
        Key::PageUp => (0x21, true),
        Key::PageDown => (0x22, true),
        Key::Minus => (0xBD, false),
        Key::Plus | Key::Equals => (0xBB, false),
        Key::Comma => (0xBC, false),
        Key::Period => (0xBE, false),
        Key::Slash | Key::Questionmark => (0xBF, false),
        Key::Semicolon | Key::Colon => (0xBA, false),
        Key::Quote => (0xDE, false),
        Key::OpenBracket => (0xDB, false),
        Key::CloseBracket => (0xDD, false),
        Key::Backslash | Key::Pipe => (0xDC, false),
        Key::Backtick => (0xC0, false),
        _ => return None,
    })
}

pub fn launch_gui() -> Result<()> {
    let icon = egui::IconData {
        rgba: include_bytes!("../assets/icon_64.rgba").to_vec(),
        width: 64,
        height: 64,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1160.0, 740.0])
            .with_title("Rustsec")
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };
    eframe::run_native(
        "Rustsec",
        options,
        Box::new(|cc| Ok(Box::new(RustsecGuiApp::new(cc)))),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))
}
