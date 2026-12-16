use crate::engine::{
    fetch_wan_hosts, run_client_session, run_client_session_wan, run_host_service, OutgoingInput,
    SharedStreamState,
};
use anyhow::Result;
use eframe::egui;
use rustsec_net::lan::{discover_lan_hosts, DiscoveredLanHost};
use rustsec_protocol::packet::{InputKeyEvent, InputMouseEvent, StreamMode};
use rustsec_protocol::signaling::HostRecord;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Computers,
    HostPc,
    StreamView,
}

pub struct RustsecGuiApp {
    rt: tokio::runtime::Runtime,
    shared: Arc<Mutex<SharedStreamState>>,
    tab: ActiveTab,
    // Config fields
    host_name: String,
    host_port: u16,
    shared_secret: String,
    signaling_url: String,
    connect_addr: String,
    mode: StreamMode,
    // Discovered LAN & WAN computers
    lan_hosts: Arc<Mutex<Vec<DiscoveredLanHost>>>,
    wan_hosts: Arc<Mutex<Vec<HostRecord>>>,
    // Runtime channels
    host_stop_tx: Option<mpsc::Sender<()>>,
    client_input_tx: Option<mpsc::Sender<OutgoingInput>>,
    // Viewport rendering + Chrome Remote Desktop-style zoom & pan
    remote_texture: Option<egui::TextureHandle>,
    last_frame_id: u32,
    zoom_level: f32,
    pan_offset: egui::Vec2,
    show_hud: bool,
    input_forwarding_enabled: bool,
    audio_enabled: bool,
}

impl RustsecGuiApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let shared = Arc::new(Mutex::new(SharedStreamState::default()));
        let lan_hosts = Arc::new(Mutex::new(Vec::new()));
        let wan_hosts = Arc::new(Mutex::new(Vec::new()));

        let app = Self {
            rt,
            shared,
            tab: ActiveTab::Computers,
            host_name: "PC-Rumah-RTX3070".into(),
            host_port: 47960,
            shared_secret: "rustsec-dev-token".into(),
            signaling_url: "".into(),
            connect_addr: "127.0.0.1:47960".into(),
            mode: StreamMode::GameLan,
            lan_hosts,
            wan_hosts,
            host_stop_tx: None,
            client_input_tx: None,
            remote_texture: None,
            last_frame_id: 0,
            zoom_level: 1.0,
            pan_offset: egui::Vec2::ZERO,
            show_hud: true,
            input_forwarding_enabled: false,
            audio_enabled: true,
        };
        app.scan_computers();
        app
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
        if let Some(tx) = self.client_input_tx.take() {
            let _ = tx.try_send(OutgoingInput::Disconnect);
        }
    }
}

impl eframe::App for RustsecGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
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

        // Top Navigation Bar (Parsec-inspired dark sleek UI)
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
                    ui.label(
                        egui::RichText::new(&gpu_summary)
                            .small()
                            .color(egui::Color32::from_rgb(0x94, 0xA3, 0xB8)),
                    );
                    if host_running {
                        ui.label(
                            egui::RichText::new("● HOSTING")
                                .small()
                                .strong()
                                .color(egui::Color32::from_rgb(0x4A, 0xDE, 0x80)),
                        );
                    }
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

        // Main Panel
        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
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
                });

                ui.horizontal(|ui| {
                    ui.label("WAN Signaling:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.signaling_url)
                            .hint_text("ws://your-vps:8443"),
                    );
                    ui.label("Token:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.shared_secret)
                            .password(true)
                            .desired_width(130.0),
                    );
                    if ui.button("Refresh LAN & WAN").clicked() {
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
                            "No LAN hosts found yet. Enable 'Host This PC' on your home PC or click 'Refresh LAN & WAN'.",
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

                        ui.label("Account / Pair Secret:");
                        ui.add(egui::TextEdit::singleline(&mut self.shared_secret).password(true));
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
                            .button(egui::RichText::new("▶ Start Hosting This PC").strong())
                            .clicked()
                        {
                            self.start_host();
                        }
                    } else if ui.button("■ Stop Hosting").clicked() {
                        self.stop_host();
                    }
                });

                ui.add_space(12.0);
                ui.separator();
                ui.label(format!("Local LAN IP     : {lan_ip}"));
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
                ui.horizontal(|ui| {
                    if client_running {
                        if ui.button("Disconnect").clicked() {
                            self.disconnect_client();
                        }
                    }
                    ui.checkbox(&mut self.show_hud, "HUD");
                    ui.checkbox(
                        &mut self.input_forwarding_enabled,
                        "Send Input (Mouse + Keyboard)",
                    );
                    if ui.checkbox(&mut self.audio_enabled, "Audio 48kHz").changed() {
                        if let Some(tx) = &self.client_input_tx {
                            let _ = tx.try_send(OutgoingInput::SetAudioEnabled(self.audio_enabled));
                        }
                    }
                    ui.separator();
                    ui.label(format!("Zoom: {:.0}%", self.zoom_level * 100.0));
                    if ui.button("−").clicked() {
                        self.zoom_level = (self.zoom_level - 0.25).max(1.0);
                    }
                    if ui.button("+").clicked() {
                        self.zoom_level = (self.zoom_level + 0.25).min(4.0);
                    }
                    if ui.button("Reset View").clicked() {
                        self.zoom_level = 1.0;
                        self.pan_offset = egui::Vec2::ZERO;
                    }
                });

                if self.show_hud {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(format!("Path: {}", hud.path_label))
                                    .strong()
                                    .color(egui::Color32::from_rgb(0x4A, 0xDE, 0x80)),
                            );
                            ui.separator();
                            ui.label(format!("Codec: {}", hud.codec_label));
                            ui.separator();
                            ui.label(format!("RTT: {:.1} ms", hud.rtt_ms));
                            ui.separator();
                            ui.label(format!("FPS: {:.1}", hud.fps));
                            ui.separator();
                            ui.label(format!(
                                "Bitrate: {:.1} Mbps",
                                hud.bitrate_kbps as f32 / 1000.0
                            ));
                            ui.separator();
                            ui.label(format!("Enc/Dec: {:.2} ms", hud.capture_or_decode_ms));
                            ui.separator();
                            ui.label(format!(
                                "Audio: {}",
                                if hud.audio_active { "48kHz" } else { "Off" }
                            ));
                            ui.separator();
                            ui.label(format!("Loss: {:.1}%", hud.loss_percent));
                            ui.separator();
                            ui.label(format!("FEC Recov: {}", hud.fec_recoveries));
                        });
                    });
                }

                let latest = self.shared.lock().unwrap().latest_frame.clone();
                if let Some(frame) = latest {
                    if frame.frame_id != self.last_frame_id {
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
                }

                if let Some(tex) = &self.remote_texture {
                    let avail = ui.available_size();
                    let tex_size = tex.size_vec2();
                    let fit_scale = (avail.x / tex_size.x).min(avail.y / tex_size.y);
                    let display_size = tex_size * fit_scale * self.zoom_level;

                    let response = ui.add(
                        egui::Image::from_texture(egui::load::SizedTexture::new(
                            tex.id(),
                            display_size,
                        ))
                        .sense(egui::Sense::click_and_drag()),
                    );

                    // Forward Mouse + Wheel + Full Keyboard when input forwarding is enabled
                    if self.input_forwarding_enabled {
                        if let Some(tx) = self.client_input_tx.as_ref() {
                            if let Some(pos) = response.hover_pos() {
                                let rect = response.rect;
                                let nx = (((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0)
                                    * 65535.0) as i32;
                                let ny = (((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0)
                                    * 65535.0) as i32;
                                let (mut buttons, scroll_y) = ui.input(|i| {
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
                                let _ = &mut buttons;
                                let _ = tx.try_send(OutgoingInput::Mouse(InputMouseEvent {
                                    absolute: true,
                                    x: nx,
                                    y: ny,
                                    buttons,
                                    wheel_delta,
                                }));
                            }

                            // Forward keyboard press/release events cleanly to Windows Host
                            let key_events: Vec<InputKeyEvent> = ui.input(|i| {
                                i.events
                                    .iter()
                                    .filter_map(|ev| match ev {
                                        egui::Event::Key {
                                            key,
                                            pressed,
                                            repeat: false,
                                            ..
                                        } => egui_key_to_vk(*key).map(|(vk, ext)| InputKeyEvent {
                                            vk_code: vk,
                                            scan_code: 0,
                                            pressed: *pressed,
                                            extended: ext,
                                        }),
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
        });
    }
}

/// Maps `egui::Key` to Windows Virtual-Key code `(vk, is_extended)` for remote desktop & gaming.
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
