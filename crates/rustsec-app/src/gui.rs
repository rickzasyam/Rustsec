use crate::engine::{
    run_client_session, run_host_service, OutgoingInput, SharedStreamState,
};
use anyhow::Result;
use eframe::egui;
use rustsec_net::lan::{discover_lan_hosts, DiscoveredLanHost};
use rustsec_protocol::packet::{InputMouseEvent, StreamMode};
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
    // Discovered LAN computers
    lan_hosts: Arc<Mutex<Vec<DiscoveredLanHost>>>,
    // Runtime channels
    host_stop_tx: Option<mpsc::Sender<()>>,
    client_input_tx: Option<mpsc::Sender<OutgoingInput>>,
    // Viewport rendering + Chrome Remote Desktop-style zoom & pan
    remote_texture: Option<egui::TextureHandle>,
    last_frame_id: u32,
    zoom_level: f32,
    pan_offset: egui::Vec2,
    show_hud: bool,
    mouse_control_enabled: bool,
}

impl RustsecGuiApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let shared = Arc::new(Mutex::new(SharedStreamState::default()));
        let lan_hosts = Arc::new(Mutex::new(Vec::new()));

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
            host_stop_tx: None,
            client_input_tx: None,
            remote_texture: None,
            last_frame_id: 0,
            zoom_level: 1.0,
            pan_offset: egui::Vec2::ZERO,
            show_hud: true,
            mouse_control_enabled: false,
        };
        app.scan_lan();
        app
    }

    fn scan_lan(&self) {
        let list = Arc::clone(&self.lan_hosts);
        let shared = Arc::clone(&self.shared);
        self.rt.spawn(async move {
            shared.lock().unwrap().log("Scanning LAN for Rustsec Hosts...");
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
            Some(self.signaling_url.clone())
        };
        let shared = Arc::clone(&self.shared);

        self.rt.spawn(async move {
            if let Err(e) = run_host_service(name, port, secret, mode, sig, shared.clone(), rx).await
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

    fn connect_to(&mut self, addr: SocketAddr) {
        self.disconnect_client();
        let (tx, rx) = mpsc::channel(64);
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

    fn disconnect_client(&mut self) {
        if let Some(tx) = self.client_input_tx.take() {
            let _ = tx.try_send(OutgoingInput::Disconnect);
        }
    }
}

impl eframe::App for RustsecGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Request continuous repaints while streaming for buttery responsiveness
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
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label("Profile:");
                    ui.selectable_value(&mut self.mode, StreamMode::Work444, "Work 4:4:4 (Sharp Text)");
                    ui.selectable_value(&mut self.mode, StreamMode::GameLan, "Game LAN (120Hz)");
                    ui.selectable_value(&mut self.mode, StreamMode::GameWan, "Game WAN (4G/5G FEC)");
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("Direct Addr:");
                    ui.text_edit_singleline(&mut self.connect_addr);
                    if ui.button("Connect").clicked() {
                        if let Ok(addr) = self.connect_addr.trim().parse::<SocketAddr>() {
                            self.connect_to(addr);
                        }
                    }
                    if ui.button("Refresh LAN").clicked() {
                        self.scan_lan();
                    }
                });

                ui.add_space(12.0);
                ui.separator();
                ui.label(egui::RichText::new("Discovered LAN Hosts (<1ms Direct)").strong());
                ui.add_space(6.0);

                let hosts = self.lan_hosts.lock().unwrap().clone();
                if hosts.is_empty() {
                    ui.label(
                        egui::RichText::new(
                            "No LAN hosts found yet. Enable 'Host This PC' on your home PC or click 'Refresh LAN'.",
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
                                        "{} · {} · HEVC 10-bit: {} · 4:4:4: {}",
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
                                            self.connect_to(h.lan_addr);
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
                ui.heading("Host This PC (Windows RTX 3070 Engine)");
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
                // Toolbar with Zoom/Pan (Chrome Remote Desktop style!) + Telemetry HUD toggle
                ui.horizontal(|ui| {
                    if client_running {
                        if ui.button("Disconnect").clicked() {
                            self.disconnect_client();
                        }
                    }
                    ui.checkbox(&mut self.show_hud, "HUD");
                    ui.checkbox(&mut self.mouse_control_enabled, "Send Mouse Input");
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
                            ui.label(format!("Bitrate: {:.1} Mbps", hud.bitrate_kbps as f32 / 1000.0));
                            ui.separator();
                            ui.label(format!("Enc/Dec: {:.2} ms", hud.capture_or_decode_ms));
                            ui.separator();
                            ui.label(format!("Loss: {:.1}%", hud.loss_percent));
                            ui.separator();
                            ui.label(format!("FEC Recov: {}", hud.fec_recoveries));
                        });
                    });
                }

                // Upload latest decoded frame into GPU texture if changed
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

                    // Forward mouse coordinates when enabled
                    if self.mouse_control_enabled {
                        if let (Some(pos), Some(tx)) =
                            (response.hover_pos(), self.client_input_tx.as_ref())
                        {
                            let rect = response.rect;
                            let nx = (((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0)
                                * 65535.0) as i32;
                            let ny = (((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0)
                                * 65535.0) as i32;
                            let mut buttons = 0u8;
                            if ui.input(|i| i.pointer.primary_down()) {
                                buttons |= 0x01;
                            }
                            if ui.input(|i| i.pointer.secondary_down()) {
                                buttons |= 0x02;
                            }
                            let _ = tx.try_send(OutgoingInput::Mouse(InputMouseEvent {
                                absolute: true,
                                x: nx,
                                y: ny,
                                buttons,
                                wheel_delta: 0,
                            }));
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

pub fn launch_gui() -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([840.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Rustsec — Zero-VPN Remote Gaming & Desktop",
        options,
        Box::new(|cc| Ok(Box::new(RustsecGuiApp::new(cc)))),
    )
    .map_err(|e| anyhow::anyhow!("eframe GUI error: {e}"))
}
