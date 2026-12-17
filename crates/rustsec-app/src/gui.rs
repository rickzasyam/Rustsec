use crate::engine::{
    fetch_wan_hosts, run_client_session, run_client_session_wan, run_host_service, OutgoingInput,
    SharedStreamState,
};
use crate::updater::{
    self, UpdateUiState, CURRENT_VERSION_CODE, CURRENT_VERSION_NAME,
};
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
    HostPc,
    StreamView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedAccount {
    username: String,
    derived_secret: String,
    host_name: String,
    host_port: u16,
    signaling_url: String,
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

pub struct RustsecGuiApp {
    rt: tokio::runtime::Runtime,
    shared: Arc<Mutex<SharedStreamState>>,
    tab: ActiveTab,
    // Account login state (Parsec-style: sign in once with same Username + Password on PC & Phone!)
    signed_in: bool,
    login_username: String,
    login_password: String,
    login_error: String,
    account_username: String,
    shared_secret: String,
    // Host & Connect fields
    host_name: String,
    host_port: u16,
    signaling_url: String,
    connect_addr: String,
    mode: StreamMode,
    // Discovered LAN & WAN computers
    lan_hosts: Arc<Mutex<Vec<DiscoveredLanHost>>>,
    wan_hosts: Arc<Mutex<Vec<HostRecord>>>,
    // Runtime channels
    host_stop_tx: Option<mpsc::Sender<()>>,
    client_input_tx: Option<mpsc::Sender<OutgoingInput>>,
    // Viewport rendering + Parsec-style floating overlay menu, Fullscreen & Immersive Mode
    remote_texture: Option<egui::TextureHandle>,
    logo_texture: Option<egui::TextureHandle>,
    last_frame_id: u32,
    zoom_level: f32,
    pan_offset: egui::Vec2,
    show_hud: bool,
    overlay_menu_open: bool,
    overlay_btn_hidden: bool,
    is_fullscreen: bool,
    immersive_mode: bool,
    hook_currently_active: bool,
    toast_text: String,
    toast_until: Option<std::time::Instant>,
    prev_ctrl: bool,
    prev_shift: bool,
    prev_alt: bool,
    input_forwarding_enabled: bool,
    audio_enabled: bool,
    update_state: Arc<Mutex<UpdateUiState>>,
}

impl RustsecGuiApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let shared = Arc::new(Mutex::new(SharedStreamState::default()));
        let lan_hosts = Arc::new(Mutex::new(Vec::new()));
        let wan_hosts = Arc::new(Mutex::new(Vec::new()));

        let saved = load_saved_account();
        let signed_in = saved.is_some();
        let (acc_user, secret, host_name, host_port, sig_url) = match saved {
            Some(s) => (
                s.username,
                s.derived_secret,
                s.host_name,
                s.host_port,
                s.signaling_url,
            ),
            None => (
                String::new(),
                String::new(),
                "PC-RUMAH-RTX3070".into(),
                47960,
                String::new(),
            ),
        };

        let app = Self {
            rt,
            shared,
            tab: ActiveTab::HostPc,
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
            signaling_url: sig_url,
            connect_addr: "127.0.0.1:47960".into(),
            mode: StreamMode::GameLan,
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
            overlay_btn_hidden: false,
            is_fullscreen: false,
            immersive_mode: false,
            hook_currently_active: false,
            toast_text: String::new(),
            toast_until: None,
            prev_ctrl: false,
            prev_shift: false,
            prev_alt: false,
            input_forwarding_enabled: true,
            audio_enabled: true,
            update_state: Arc::new(Mutex::new(UpdateUiState::default())),
        };
        app.trigger_update_check(true);
        if app.signed_in {
            app.scan_computers();
        }
        app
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
                signaling_url: self.signaling_url.clone(),
            });
        }
    }

    fn perform_sign_in(&mut self) {
        let user = self.login_username.trim();
        if user.is_empty() || self.login_password.is_empty() {
            self.login_error = "Please enter both Username and Password.".into();
            return;
        }
        self.account_username = user.to_string();
        self.shared_secret = derive_account_secret(user, &self.login_password);
        self.login_password.clear();
        self.login_error.clear();
        self.signed_in = true;
        self.persist_account();
        self.shared
            .lock()
            .unwrap()
            .log(format!("Signed in as '{}' — ready to Host or Connect!", self.account_username));
        self.scan_computers();
    }

    fn perform_sign_out(&mut self) {
        self.stop_host();
        self.disconnect_client();
        self.signed_in = false;
        self.account_username.clear();
        self.shared_secret.clear();
        clear_saved_account();
    }

    fn scan_computers(&self) {
        let list = Arc::clone(&self.lan_hosts);
        let shared = Arc::clone(&self.shared);
        self.rt.spawn(async move {
            shared
                .lock()
                .unwrap()
                .log("Scanning LAN for Rustsec Hosts...");
            match discover_lan_hosts(Duration::from_millis(1600)).await {
                Ok(hosts) => {
                    let count = hosts.len();
                    *list.lock().unwrap() = hosts;
                    shared
                        .lock()
                        .unwrap()
                        .log(format!("LAN scan finished: {count} host(s) found."));
                }
                Err(e) => {
                    shared.lock().unwrap().log(format!("LAN scan error: {e}"));
                }
            }
        });

        if !self.signaling_url.trim().is_empty() {
            let url = self.signaling_url.trim().to_string();
            let token = self.shared_secret.clone();
            let wlist = Arc::clone(&self.wan_hosts);
            let shared_w = Arc::clone(&self.shared);
            self.rt.spawn(async move {
                match fetch_wan_hosts(&url, &token).await {
                    Ok(hosts) => {
                        let count = hosts.len();
                        *wlist.lock().unwrap() = hosts;
                        shared_w
                            .lock()
                            .unwrap()
                            .log(format!("WAN Signaling returned {count} online host(s)."));
                    }
                    Err(e) => {
                        shared_w
                            .lock()
                            .unwrap()
                            .log(format!("WAN Signaling query failed: {e}"));
                    }
                }
            });
        }
    }

    fn start_host(&mut self) {
        if self.host_stop_tx.is_some() {
            return;
        }
        self.persist_account();
        let (tx, rx) = mpsc::channel(1);
        self.host_stop_tx = Some(tx);

        let name = self.host_name.clone();
        let port = self.host_port;
        let secret = self.shared_secret.clone();
        let mode = self.mode;
        let sig = if self.signaling_url.trim().is_empty() {
            None
        } else {
            Some(self.signaling_url.trim().to_string())
        };
        let shared = Arc::clone(&self.shared);

        self.rt.spawn(async move {
            if let Err(e) =
                run_host_service(name, port, secret, mode, sig, shared.clone(), rx).await
            {
                shared.lock().unwrap().log(format!("Host error: {e}"));
                shared.lock().unwrap().host_running = false;
            }
        });
    }

    fn stop_host(&mut self) {
        if let Some(tx) = self.host_stop_tx.take() {
            let _ = tx.try_send(());
        }
    }

    fn connect_to_direct(&mut self, addr: SocketAddr) {
        self.disconnect_client();
        let (tx, rx) = mpsc::channel(128);
        self.client_input_tx = Some(tx);
        self.tab = ActiveTab::StreamView;

        let secret = self.shared_secret.clone();
        let mode = self.mode;
        let shared = Arc::clone(&self.shared);

        self.rt.spawn(async move {
            if let Err(e) = run_client_session(addr, secret, mode, shared.clone(), rx).await {
                shared.lock().unwrap().log(format!("Connect error: {e}"));
                shared.lock().unwrap().client_running = false;
            }
        });
    }

    fn connect_to_wan_host(&mut self, host_id: String) {
        if self.signaling_url.trim().is_empty() {
            return;
        }
        self.disconnect_client();
        let (tx, rx) = mpsc::channel(128);
        self.client_input_tx = Some(tx);
        self.tab = ActiveTab::StreamView;

        let url = self.signaling_url.trim().to_string();
        let secret = self.shared_secret.clone();
        let mode = self.mode;
        let shared = Arc::clone(&self.shared);

        self.rt.spawn(async move {
            if let Err(e) =
                run_client_session_wan(url, host_id, secret, mode, shared.clone(), rx).await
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
}

impl eframe::App for RustsecGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Parsec-style Sign-In Screen (shown once until logged in!)
        if !self.signed_in {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(70.0);
                    ui.heading(
                        egui::RichText::new("RUSTSEC")
                            .size(34.0)
                            .strong()
                            .color(egui::Color32::from_rgb(0x60, 0xA5, 0xFA)),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Sign in with the same Username & Password on your PC and Xiaomi 11T to pair automatically.",
                        )
                        .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                    );
                    ui.add_space(24.0);

                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(380.0);
                        ui.add_space(8.0);
                        ui.label("Username:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.login_username)
                                .desired_width(360.0)
                                .hint_text("Rickzasyam"),
                        );
                        ui.add_space(8.0);
                        ui.label("Password / Pair PIN:");
                        let pass_resp = ui.add(
                            egui::TextEdit::singleline(&mut self.login_password)
                                .password(true)
                                .desired_width(360.0)
                                .hint_text("Enter your account password"),
                        );
                        ui.add_space(8.0);
                        ui.label("WAN Signaling Server (Optional — leave blank for LAN):");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.signaling_url)
                                .desired_width(360.0)
                                .hint_text("ws://your-jakarta-vps:8443"),
                        );
                        ui.add_space(12.0);
                        if !self.login_error.is_empty() {
                            ui.label(
                                egui::RichText::new(&self.login_error)
                                    .color(egui::Color32::from_rgb(0xF8, 0x71, 0x71)),
                            );
                            ui.add_space(6.0);
                        }
                        let enter_pressed = pass_resp.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if ui
                            .add_sized(
                                [360.0, 38.0],
                                egui::Button::new(egui::RichText::new("Sign In").strong().size(15.0)),
                            )
                            .clicked()
                            || enter_pressed
                        {
                            self.perform_sign_in();
                        }
                        ui.add_space(8.0);
                    });
                });
            });
            return;
        }

        let (host_running, client_running, gpu_summary, hud, logs, lan_ip, nat_type, public_addr) = {
            let st = self.shared.lock().unwrap();
            let gpu_str = st
                .gpu
                .as_ref()
                .map(|g| {
                    format!(
                        "{} · NVENC v{}.{}",
                        g.adapter_name, g.nvenc_api_major, g.nvenc_api_minor
                    )
                })
                .unwrap_or_else(|| "GPU Probing...".into());
            (
                st.host_running,
                st.client_running,
                gpu_str,
                st.hud.clone(),
                st.status_log.clone(),
                st.lan_ip.clone().unwrap_or_else(|| "-".into()),
                st.nat_type,
                st.public_addr,
            )
        };

        if host_running || client_running {
            ctx.request_repaint();
        }

        // Sync Parsec-style Immersive Mode low-level Windows keyboard hook (active ONLY when focused in Live Stream!)
        let window_focused = ctx.input(|i| i.focused);
        let in_live_stream = self.tab == ActiveTab::StreamView
            && (client_running || self.remote_texture.is_some());

        // Handle shortcuts queued from the low-level keyboard hook when Immersive Mode was active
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

        // Standard egui Parsec shortcuts when Immersive Hook isn't intercepting them
        if in_live_stream {
            let (tog_w, tog_m, tog_i) = ctx.input(|i| {
                let cs = i.modifiers.ctrl && i.modifiers.shift;
                (
                    cs && i.key_pressed(egui::Key::W),
                    cs && i.key_pressed(egui::Key::M),
                    cs && i.key_pressed(egui::Key::I),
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
        }

        let want_hook =
            in_live_stream && client_running && self.immersive_mode && self.input_forwarding_enabled && window_focused;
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

        // Top Navigation Bar & Bottom Log Strip (hidden during Live Stream for pure edge-to-edge Parsec fullscreen!)
        if !in_live_stream {
            egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.heading(
                        egui::RichText::new("RUSTSEC")
                            .color(egui::Color32::from_rgb(0x60, 0xA5, 0xFA))
                            .strong(),
                    );
                    ui.separator();
                    ui.selectable_value(&mut self.tab, ActiveTab::Computers, "Computers");
                    ui.selectable_value(&mut self.tab, ActiveTab::HostPc, "Host This PC");
                    ui.selectable_value(&mut self.tab, ActiveTab::StreamView, "Live Stream");

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Sign Out").clicked() {
                            self.perform_sign_out();
                        }
                        if ui
                            .small_button(format!("v{CURRENT_VERSION_NAME} | Update"))
                            .on_hover_text("Check for Rustsec Windows updates")
                            .clicked()
                        {
                            self.trigger_update_check(false);
                        }
                        if ui
                            .small_button("Copy Perf Report")
                            .on_hover_text("Copy GPU, Decoder, FPS, Bitrate, RTT & Event Logs to clipboard")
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
                                .log("Copied full Performance & Diagnostic Report to clipboard!");
                        }
                        ui.label(
                            egui::RichText::new(&self.account_username)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );
                        if host_running {
                            ui.separator();
                            ui.label(
                                egui::RichText::new("[HOSTING]")
                                    .small()
                                    .strong()
                                    .color(egui::Color32::from_rgb(0x4A, 0xDE, 0x80)),
                            );
                        }
                        ui.separator();
                        ui.label(
                            egui::RichText::new(&gpu_summary)
                                .small()
                                .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                        );
                    });
                });
                ui.add_space(4.0);
            });

            // Bottom Status Log Strip
            egui::TopBottomPanel::bottom("log_bar").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let last = logs.last().map(|s| s.as_str()).unwrap_or("Ready");
                    ui.label(
                        egui::RichText::new(format!("Status: {last}"))
                            .small()
                            .color(egui::Color32::from_rgb(0xCB, 0xD5, 0xE1)),
                    );
                });
            });
        }

        // Main Panel (zero-margin pure black edge-to-edge canvas when in Live Stream!)
        let central_frame = if in_live_stream {
            egui::Frame::new().fill(egui::Color32::BLACK).inner_margin(0.0)
        } else {
            egui::Frame::central_panel(&ctx.style())
        };
        egui::CentralPanel::default().frame(central_frame).show(ctx, |ui| {
            // In-App 1-Click Self-Update Banner (visible on Computers & Host tabs whenever an update or status exists)
            if !in_live_stream {
                let upd = self.update_state.lock().unwrap().clone();
                if upd.checking || upd.downloading {
                    ctx.request_repaint();
                }
                if upd.available.is_some() || upd.downloading || !upd.status_text.is_empty() {
                    let bg = if upd.available.is_some() || upd.downloading {
                        egui::Color32::from_rgb(15, 36, 56)
                    } else {
                        egui::Color32::from_rgb(24, 30, 42)
                    };
                    let stroke = if upd.available.is_some() || upd.downloading {
                        egui::Color32::from_rgb(2, 132, 199)
                    } else {
                        egui::Color32::from_rgb(51, 65, 85)
                    };
                    egui::Frame::new()
                        .fill(bg)
                        .stroke(egui::Stroke::new(1.0_f32, stroke))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(12, 8))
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
                                                    .desired_width(140.0)
                                                    .show_percentage(),
                                            );
                                        } else if let Some(info) = &upd.available {
                                            if ui
                                                .button(
                                                    egui::RichText::new(format!(
                                                        "Update ke v{} & Restart",
                                                        info.version_name
                                                    ))
                                                    .strong()
                                                    .color(egui::Color32::WHITE),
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
                    ui.add_space(6.0);
                }
            }

            match self.tab {
            ActiveTab::Computers => {
                ui.heading("Computers (Zero-VPN Direct LAN & WAN P2P)");
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label("Profile:");
                    ui.selectable_value(&mut self.mode, StreamMode::Work444, "Work 4:4:4 (Sharp Text)");
                    ui.selectable_value(&mut self.mode, StreamMode::GameLan, "Game LAN (120Hz)");
                    ui.selectable_value(&mut self.mode, StreamMode::GameWan, "Game WAN (4G/5G FEC)");
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Direct IP:Port:");
                    ui.text_edit_singleline(&mut self.connect_addr);
                    if ui.button("Connect Direct").clicked() {
                        if let Ok(addr) = self.connect_addr.trim().parse::<SocketAddr>() {
                            self.connect_to_direct(addr);
                        }
                    }
                    if ui.button("Reload Computers").clicked() {
                        self.scan_computers();
                    }
                });

                ui.add_space(10.0);
                ui.separator();
                ui.label(egui::RichText::new("Discovered LAN Hosts (<1ms Direct)").strong());
                ui.add_space(4.0);

                let hosts = self.lan_hosts.lock().unwrap().clone();
                if hosts.is_empty() {
                    ui.label(
                        egui::RichText::new(
                            "No LAN hosts found yet. Enable 'Host This PC' on your home PC or click 'Reload Computers'.",
                        )
                        .color(egui::Color32::GRAY),
                    );
                } else {
                    for h in hosts {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        egui::RichText::new(&h.beacon.display_name)
                                            .strong()
                                            .size(16.0),
                                    );
                                    ui.label(format!(
                                        "LAN {} · {} · HEVC 10-bit: {} · 4:4:4: {}",
                                        h.lan_addr,
                                        h.beacon.gpu_name,
                                        if h.beacon.supports_hevc_10bit { "Yes" } else { "No" },
                                        if h.beacon.supports_chroma_444 { "Yes" } else { "No" }
                                    ));
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.button("Connect").clicked() {
                                            self.connect_to_direct(h.lan_addr);
                                        }
                                    },
                                );
                            });
                        });
                        ui.add_space(6.0);
                    }
                }

                let whosts = self.wan_hosts.lock().unwrap().clone();
                if !whosts.is_empty() {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.label(egui::RichText::new("Online WAN Hosts (Zero-VPN P2P)").strong());
                    ui.add_space(4.0);
                    for wh in whosts {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        egui::RichText::new(&wh.display_name)
                                            .strong()
                                            .size(16.0),
                                    );
                                    ui.label(format!(
                                        "WAN P2P · {} · NAT: {:?} · {}",
                                        wh.capabilities.gpu_name, wh.nat_type, wh.os
                                    ));
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.button("Connect WAN").clicked() {
                                            self.connect_to_wan_host(wh.peer_id.clone());
                                        }
                                    },
                                );
                            });
                        });
                        ui.add_space(6.0);
                    }
                }
            }

            ActiveTab::HostPc => {
                ui.heading("Host This PC (RTX 3070 Zero-Copy NVENC + WASAPI Audio + ViGEmBus)");
                ui.add_space(8.0);

                egui::Grid::new("host_cfg_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("PC Name:");
                        ui.text_edit_singleline(&mut self.host_name);
                        ui.end_row();

                        ui.label("UDP Stream Port:");
                        ui.add(egui::DragValue::new(&mut self.host_port).range(1024..=65535));
                        ui.end_row();

                        ui.label("Account Paired:");
                        ui.label(
                            egui::RichText::new(format!("{} (auto-encrypted)", self.account_username))
                                .color(egui::Color32::from_rgb(0x4A, 0xDE, 0x80)),
                        );
                        ui.end_row();

                        ui.label("WAN Signaling URL (optional):");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.signaling_url)
                                .hint_text("ws://your-jakarta-vps:8443"),
                        );
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if !host_running {
                        if ui
                            .button(egui::RichText::new("Start Hosting This PC").strong())
                            .clicked()
                        {
                            self.start_host();
                        }
                    } else if ui.button("Stop Hosting").clicked() {
                        self.stop_host();
                    }
                });

                ui.add_space(12.0);
                ui.separator();
                ui.label(format!("Local LAN IP     : {lan_ip}:{}", self.host_port));
                ui.label(format!(
                    "STUN Public Addr : {}",
                    public_addr
                        .map(|a| a.to_string())
                        .unwrap_or_else(|| "Not probed yet (start host)".into())
                ));
                ui.label(format!("NAT Type         : {nat_type:?}"));
                ui.add_space(8.0);
                ui.label(egui::RichText::new("Recent Events:").strong());
                egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    for line in logs.iter().rev().take(20) {
                        ui.label(egui::RichText::new(line).monospace().small());
                    }
                });
            }

            ActiveTab::StreamView => {
                // Lazy-load embedded 64x64 Rustsec logo texture for the top-left Parsec overlay button
                if self.logo_texture.is_none() {
                    let rgba = include_bytes!("../assets/icon_64.rgba");
                    if rgba.len() == 64 * 64 * 4 {
                        let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], rgba);
                        self.logo_texture = Some(ctx.load_texture(
                            "rustsec_logo_btn",
                            img,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                }

                // Brief Parsec-style top-center blue toast notification (auto-hides after 2.6s)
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

                // Parsec-style floating top-left Rustsec Logo button (hideable via menu or Ctrl+Shift+M!)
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
                            }
                        });
                }

                if self.overlay_menu_open {
                    egui::Area::new(egui::Id::new("rustsec_parsec_menu"))
                        .fixed_pos(egui::pos2(12.0, 50.0))
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            egui::Frame::new()
                                .fill(egui::Color32::from_rgba_unmultiplied(22, 25, 34, 244))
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
                                    ui.separator();
                                    ui.checkbox(&mut self.show_hud, "Pin Stats Bar");
                                    ui.checkbox(&mut self.input_forwarding_enabled, "Mouse & Keyboard Input");
                                    if ui.checkbox(&mut self.audio_enabled, "Sound ON").changed() {
                                        if let Some(tx) = &self.client_input_tx {
                                            let _ = tx.try_send(OutgoingInput::SetAudioEnabled(self.audio_enabled));
                                        }
                                    }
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
                                                egui::RichText::new("Disconnect")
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
                }

                // Zero-copy frame handoff: ONLY move RGBA buffer when a brand-new frame_id arrives!
                // Avoids copying 8.3 MB every single 60-144Hz UI repaint (~1 GB/s RAM waste on laptops!).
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
                    // Edge-to-edge centered scaling (auto-expands cleanly on Maximize & Fullscreen!)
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
                                let _ = tx.try_send(OutgoingInput::Mouse(InputMouseEvent {
                                    absolute: true,
                                    x: nx,
                                    y: ny,
                                    buttons,
                                    wheel_delta,
                                }));
                            }

                            // Forward modifier key edge transitions (Ctrl, Shift, Alt) so combos like Ctrl+C / Alt+Tab work!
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

                            let key_events: Vec<InputKeyEvent> = ui.input(|i| {
                                let cs = i.modifiers.ctrl && i.modifiers.shift;
                                i.events
                                    .iter()
                                    .filter_map(|ev| match ev {
                                        egui::Event::Key {
                                            key,
                                            pressed,
                                            repeat: false,
                                            ..
                                        } => {
                                            // Do not leak Rustsec client hotkeys (Ctrl+Shift+W/M/I) to remote PC
                                            if cs
                                                && matches!(
                                                    key,
                                                    egui::Key::W | egui::Key::M | egui::Key::I
                                                )
                                            {
                                                return None;
                                            }
                                            egui_key_to_vk(*key).map(|(vk, ext)| InputKeyEvent {
                                                vk_code: vk,
                                                scan_code: 0,
                                                pressed: *pressed,
                                                extended: ext,
                                            })
                                        }
                                        _ => None,
                                    })
                                    .collect()
                            });
                            for kev in key_events {
                                let _ = tx.try_send(OutgoingInput::Key(kev));
                            }
                        }
                    }
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.label("Waiting for video frames... Connect to a Host from 'Computers'.");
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
        Key::Plus => (0xBB, false),
        Key::Comma => (0xBC, false),
        Key::Period => (0xBE, false),
        Key::Slash => (0xBF, false),
        Key::Semicolon => (0xBA, false),
        Key::OpenBracket => (0xDB, false),
        Key::CloseBracket => (0xDD, false),
        Key::Backslash => (0xDC, false),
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
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([860.0, 540.0])
            .with_icon(icon),
        ..Default::default()
    };

    eframe::run_native(
        "Rustsec — Zero-VPN Remote Gaming & Desktop",
        options,
        Box::new(|cc| Ok(Box::new(RustsecGuiApp::new(cc)))),
    )
    .map_err(|e| anyhow::anyhow!("eframe GUI error: {e}"))
}
