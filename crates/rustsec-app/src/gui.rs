//! The main window: signing in, this PC, the user's other PCs, and the settings.

use crate::home::{live, login, Do, Front, State, World};
use crate::host::this_pc;
use crate::saved::{device_id, folder, starts_with_windows, start_with_windows, Prefs, Saved, CODECS, MBPS, SIZES};
use crate::updater::{self, Update, CURRENT_VERSION_NAME};
use crate::viewer::Order;
use anyhow::{anyhow, Result};
use egui::load::SizedTexture;
use egui::{vec2, Align, Align2, Button, Color32, ComboBox, Context, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Frame, Label, Layout, Margin, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, Vec2, ViewportCommand, WidgetInfo, WidgetType};
use rustsec_capture::rights::admin;
use rustsec_net::link::Reach;
use rustsec_protocol::account::DeviceId;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

// Dark gray, and one colour for what matters.
pub const WHITE: Color32 = rgb(0xF4F4F5);
pub const GREY: Color32 = rgb(0xA3A4A9);
pub const ORANGE: Color32 = rgb(0xFF6B3D);
/// Text on orange, where white would be hard to read.
const INK: Color32 = rgb(0x26100A);
const GREEN: Color32 = rgb(0x5BC27F);
pub const RED: Color32 = rgb(0xF2505B);
pub const DARK: Color32 = rgb(0x1B1C1E);
const PANEL: Color32 = rgb(0x252628);
pub const CARD: Color32 = rgb(0x313235);
pub const EDGE: Color32 = rgb(0x434448);

const fn rgb(code: u32) -> Color32 {
    Color32::from_rgb((code >> 16) as u8, (code >> 8) as u8, code as u8)
}

/// The same for what Windows paints.
pub fn gdi(colour: Color32) -> COLORREF {
    COLORREF(u32::from_le_bytes([colour.r(), colour.g(), colour.b(), 0]))
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Computers,
    Client,
    Host,
    Network,
    Hotkeys,
    Account,
}

/// The signed-in user.
struct Me {
    saved: Arc<Mutex<Saved>>,
    front: Front,
    todo: UnboundedSender<Do>,
    looked: Instant,
    /// Being typed; they count from "Apply" on.
    name: String,
    port: u16,
}

/// Does the work behind the window until nobody asks for anything any more. Tests replace it.
type Live = fn(&Runtime, DeviceId, Arc<Mutex<Saved>>, Front, UnboundedReceiver<Do>) -> JoinHandle<()>;

struct App {
    folder: PathBuf,
    device: DeviceId,
    runtime: Runtime,
    live: Live,
    /// The work of the last login, which may still be saying goodbye.
    work: Option<JoinHandle<()>>,
    logo: egui::TextureHandle,
    page: Page,
    me: Option<Me>,
    username: String,
    password: String,
    /// What is wrong with the login, or with leaving it.
    trouble: String,
    update: Arc<Mutex<Update>>,
    /// The question whether to really quit is on the screen.
    asking: bool,
    quit: bool,
}

/// Gives a window a frame in the colours of the app. Older versions of Windows only make it dark.
pub fn dark_frame(window: HWND) {
    for (what, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, 1), (DWMWA_CAPTION_COLOR, gdi(DARK).0), (DWMWA_TEXT_COLOR, gdi(WHITE).0)] {
        let _ = unsafe { DwmSetWindowAttribute(window, what, std::ptr::from_ref(&value).cast(), 4) };
    }
}

/// 128 x 128 pixels, RGBA.
pub const LOGO: &[u8] = include_bytes!("../assets/icon_128.rgba");

/// Shows the window until the user quits. True if a new version waits to be started.
pub fn run(minimized: bool) -> Result<bool> {
    let icon = egui::IconData { rgba: LOGO.to_vec(), width: 128, height: 128 };
    let viewport = egui::ViewportBuilder::default().with_title("Rustsec").with_inner_size([1160.0, 740.0]).with_min_inner_size([780.0, 520.0]).with_icon(icon);
    let update = Arc::<Mutex<Update>>::default();
    let news = update.clone();
    let make: eframe::AppCreator = Box::new(move |cc| {
        let mut app = App::new(&cc.egui_ctx, folder()?, really_live)?;
        app.update = news;
        if let Some(saved) = Saved::load(app.folder.join("account.json")) {
            app.start(saved, &cc.egui_ctx);
        }
        app.look_for_update(&cc.egui_ctx, true);
        cc.egui_ctx.send_viewport_cmd(ViewportCommand::SetTheme(egui::SystemTheme::Dark));
        if let Ok(window) = unsafe { FindWindowW(w!("Window Class"), w!("Rustsec")) } {
            dark_frame(window);
        }
        cc.egui_ctx.send_viewport_cmd(ViewportCommand::Minimized(minimized));
        Ok(Box::new(app))
    });
    eframe::run_native("Rustsec", eframe::NativeOptions { viewport, ..Default::default() }, make).map_err(|e| anyhow!("The window could not be opened: {e}"))?;
    let installed = matches!(*update.lock().unwrap(), Update::Installed);
    Ok(installed)
}

fn really_live(runtime: &Runtime, device: DeviceId, saved: Arc<Mutex<Saved>>, front: Front, todo: UnboundedReceiver<Do>) -> JoinHandle<()> {
    runtime.spawn(async move {
        let world = World { reach: Reach::Internet, device, pc: this_pc, show: |viewer| viewer.tell(Order::Show) };
        if let Err(e) = live(world, saved, front.clone(), todo).await {
            front.set(|s| s.notice = format!("Rustsec cannot work here: {e:#}"));
        }
    })
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.draw(ctx);
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.me = None;
        if let Some(work) = self.work.take() {
            // Says goodbye and puts the monitor back, but never keeps the user waiting for long.
            let _ = self.runtime.block_on(async { timeout(Duration::from_secs(4), work).await });
        }
    }
}

impl App {
    fn new(ctx: &Context, folder: PathBuf, live: Live) -> Result<Self> {
        ctx.set_fonts(fonts());
        // Also where Windows itself is light.
        ctx.set_theme(egui::Theme::Dark);
        ctx.all_styles_mut(|style| {
            let look = &mut style.visuals;
            (look.panel_fill, look.window_fill, look.extreme_bg_color) = (PANEL, DARK, DARK);
            look.window_stroke = Stroke::new(1.0_f32, EDGE);
            look.menu_corner_radius = 5.into();
            // What is chosen in a list, and the edge of the field the user types in.
            (look.selection.bg_fill, look.selection.stroke) = (rgb(0x4A2A20), Stroke::new(1.0_f32, ORANGE));
            let w = &mut look.widgets;
            let states = [
                (&mut w.noninteractive, PANEL, EDGE),
                (&mut w.inactive, DARK, EDGE),
                (&mut w.hovered, CARD, GREY),
                (&mut w.active, CARD, WHITE),
                (&mut w.open, DARK, ORANGE),
            ];
            for (state, fill, edge) in states {
                (state.bg_fill, state.weak_bg_fill, state.corner_radius, state.expansion) = (fill, fill, 5.into(), 0.0);
                (state.bg_stroke, state.fg_stroke) = (Stroke::new(1.0_f32, edge), Stroke::new(1.0_f32, WHITE));
            }
            for (kind, size) in [(egui::TextStyle::Small, 12.0), (egui::TextStyle::Body, 14.0), (egui::TextStyle::Button, 14.0)] {
                style.text_styles.insert(kind, FontId::proportional(size));
            }
            style.spacing.button_padding = vec2(14.0, 7.0);
        });
        // By itself egui makes half see-through edges brighter than they are.
        let logo: Vec<u8> = LOGO.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2], 255].map(|c| (u16::from(c) * u16::from(p[3]) / 255) as u8)).collect();
        let logo = egui::ColorImage::from_rgba_premultiplied([128, 128], &logo);
        let smooth = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
        Ok(Self {
            device: device_id(&folder)?,
            folder,
            runtime: Runtime::new()?,
            live,
            work: None,
            logo: ctx.load_texture("logo", logo, smooth),
            page: Page::Computers,
            me: None,
            username: String::new(),
            password: String::new(),
            trouble: String::new(),
            update: Arc::default(),
            asking: false,
            quit: false,
        })
    }

    fn start(&mut self, saved: Saved, ctx: &Context) {
        let state = State { pcs: saved.pcs.clone(), ..State::default() };
        let ctx = ctx.clone();
        let front = Front { state: Arc::new(Mutex::new(state)), wake: Arc::new(move || ctx.request_repaint()) };
        let (todo, list) = unbounded_channel();
        if saved.auto_host_enabled {
            let _ = todo.send(Do::Share(true));
        }
        let _ = todo.send(Do::Look);
        let (name, port, saved) = (saved.host_name.clone(), saved.host_port, Arc::new(Mutex::new(saved)));
        self.work = Some((self.live)(&self.runtime, self.device, saved.clone(), front.clone(), list));
        self.me = Some(Me { saved, front, todo, looked: Instant::now(), name, port });
    }

    fn sign_out(&mut self) {
        let Some(me) = self.me.take() else { return };
        // Without its file, nothing that is still running can write the login again.
        let file = me.saved.lock().unwrap().file.take();
        if let Some(Err(e)) = file.map(std::fs::remove_file) {
            self.trouble = format!("The login is still saved on this PC: {e}");
        }
        self.page = Page::Computers;
    }

    fn look_for_update(&self, ctx: &Context, quiet: bool) {
        *self.update.lock().unwrap() = if quiet { Update::Nothing } else { Update::Checking };
        let (update, ctx) = (self.update.clone(), ctx.clone());
        std::thread::spawn(move || {
            let found = match updater::check() {
                Ok(Some(release)) => Update::Ready(release),
                Err(e) if quiet => {
                    tracing::info!("no news about updates: {e:#}");
                    Update::Nothing
                }
                Err(e) => Update::Failed(format!("Could not look for updates: {e:#}")),
                Ok(None) => if quiet { Update::Nothing } else { Update::Latest },
            };
            *update.lock().unwrap() = found;
            ctx.request_repaint();
        });
    }

    fn install(&self, release: updater::Release, ctx: &Context) {
        *self.update.lock().unwrap() = Update::Loading(0.0);
        let (update, ctx) = (self.update.clone(), ctx.clone());
        std::thread::spawn(move || {
            let say = |news| {
                *update.lock().unwrap() = news;
                ctx.request_repaint();
            };
            match updater::install(&release, |part| say(Update::Loading(part))) {
                Ok(()) => say(Update::Installed),
                Err(e) => say(Update::Failed(format!("The update did not work: {e:#}"))),
            }
        });
    }

    fn draw(&mut self, ctx: &Context) {
        let Some(me) = &mut self.me else { return self.draw_login(ctx) };
        let (state, todo) = (me.front.state.lock().unwrap().clone(), me.todo.clone());
        let ask = |what| _ = todo.send(what);
        if ctx.input(|i| i.viewport().focused == Some(true)) && me.looked.elapsed() > Duration::from_secs(60) {
            me.looked = Instant::now();
            ask(Do::Look);
        }
        let (username, shares) = {
            let saved = me.saved.lock().unwrap();
            (saved.username.clone(), saved.auto_host_enabled)
        };
        if matches!(*self.update.lock().unwrap(), Update::Installed) && !self.quit {
            self.quit = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if ctx.input(|i| i.viewport().close_requested()) && shares && !self.quit {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.asking = true;
        }
        if self.asking {
            self.draw_question(ctx);
        }

        let mut leave = false;
        egui::SidePanel::left("pages").resizable(false).exact_width(64.0).show_separator_line(false).frame(Frame::new().fill(DARK)).show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(14.0);
                ui.image(SizedTexture::new(self.logo.id(), vec2(32.0, 32.0)));
                ui.add_space(ui.available_height() * 0.16);
                ui.spacing_mut().item_spacing.y = 8.0;
                if icon_button(ui, "\u{E977}", self.page == Page::Computers, WHITE, "Computers") {
                    self.page = Page::Computers;
                }
                if icon_button(ui, "\u{E713}", self.page != Page::Computers, WHITE, "Settings") {
                    self.page = Page::Client;
                }
                leave = icon_button(ui, "\u{F3B1}", false, RED, "Sign out");
            });
        });
        egui::TopBottomPanel::top("account").exact_height(50.0).frame(Frame::new().fill(PANEL).inner_margin(Margin::symmetric(22, 0))).show(ctx, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(bold(&username, 14.0));
                let circle = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover()).0;
                ui.painter().circle_filled(circle.center(), 14.0, ORANGE);
                let first = username.chars().take(1).collect::<String>().to_uppercase();
                ui.painter().text(circle.center(), Align2::CENTER_CENTER, first, FontId::new(14.0, family("bold")), INK);
            });
        });
        egui::TopBottomPanel::bottom("guests").exact_height(52.0).frame(Frame::new().fill(DARK).inner_margin(Margin::symmetric(22, 0))).show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(bold("GUESTS", 12.0));
                ui.add_space(8.0);
                ui.label(RichText::new(if state.sharing.is_empty() { "This PC is not shared" } else { &state.sharing }).color(GREY));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let Some(visit) = &state.visit else { return };
                    if button(ui, "Disconnect", Vec2::ZERO).clicked() {
                        ask(Do::Leave);
                    }
                    ui.add_space(10.0);
                    ui.label(RichText::new(visit).color(GREEN));
                });
            });
        });
        egui::CentralPanel::default().frame(Frame::new().fill(PANEL)).show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let all = ui.available_rect_before_wrap();
                let side = ((all.width() - 860.0) / 2.0).max(28.0);
                ui.allocate_new_ui(UiBuilder::new().max_rect(all.shrink2(vec2(side, 26.0))), |ui| {
                    self.draw_update(ui);
                    if !state.notice.is_empty() {
                        banner(ui, &state.notice, |ui| {
                            if button(ui, "Close", Vec2::ZERO).clicked() {
                                self.me.as_ref().expect("signed in").front.set(|s| s.notice.clear());
                            }
                        });
                    }
                    match self.page {
                        Page::Computers => self.draw_computers(ui, &state, shares, &ask),
                        _ => self.draw_settings(ui, &state.code, &mut leave, &ask),
                    }
                    ui.add_space(26.0);
                });
            });
        });
        if leave {
            self.sign_out();
        }
    }

    fn draw_login(&mut self, ctx: &Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.13).max(16.0));
                ui.image(SizedTexture::new(self.logo.id(), vec2(72.0, 72.0)));
                ui.add_space(6.0);
                ui.label(light("Rustsec", 38.0));
                ui.label(RichText::new("Sign in with the same username and password on all your devices.").color(GREY));
                ui.add_space(26.0);
                ui.allocate_ui_with_layout(vec2(340.0, 0.0), Layout::top_down(Align::Min), |ui| {
                    let field = |ui: &mut Ui, name, text, hidden| {
                        let label = ui.label(name);
                        let field = ui.add(TextEdit::singleline(text).password(hidden).margin(Margin::symmetric(12, 10)).desired_width(316.0)).labelled_by(label.id);
                        ui.add_space(12.0);
                        field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    };
                    let enter = field(ui, "Username", &mut self.username, false) | field(ui, "Password", &mut self.password, true);
                    if !self.trouble.is_empty() {
                        ui.label(RichText::new(&self.trouble).color(RED));
                        ui.add_space(8.0);
                    }
                    ui.add_space(4.0);
                    if main_button(ui, "Sign in", vec2(340.0, 42.0)).clicked() || enter {
                        match login(&self.username, &self.password) {
                            Err(why) => self.trouble = why.into(),
                            Ok(saved) => {
                                let saved = Saved { file: Some(self.folder.join("account.json")), ..saved };
                                saved.save();
                                (self.password, self.trouble) = Default::default();
                                self.start(saved, ctx);
                            }
                        }
                    }
                });
                ui.add_space(22.0);
                let hint = "New here? Make up a username and a password. No server knows them, so nobody can reset them for you.\nA few unrelated words are easy to remember and hard to guess.";
                ui.label(RichText::new(hint).small().color(GREY));
            });
        });
    }

    fn draw_question(&mut self, ctx: &Context) {
        egui::Modal::new("quit".into()).frame(Frame::popup(&ctx.style()).inner_margin(20.0)).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(light("Quit Rustsec?", 24.0));
            ui.add_space(6.0);
            ui.label("Your other devices cannot reach this PC while Rustsec is closed. Minimized, it goes on working.");
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if main_button(ui, "Minimize", Vec2::ZERO).clicked() {
                    self.asking = false;
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
                if button(ui, "Quit", Vec2::ZERO).clicked() {
                    self.quit = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                if button(ui, "Cancel", Vec2::ZERO).clicked() {
                    self.asking = false;
                }
            });
        });
    }

    fn draw_update(&self, ui: &mut Ui) {
        let update = self.update.lock().unwrap().clone();
        let text = match &update {
            Update::Nothing => return,
            Update::Checking => "Looking for updates...".into(),
            Update::Latest => format!("Version {CURRENT_VERSION_NAME} is the newest one."),
            Update::Ready(release) => format!("Version {} is out. Install it on all your devices.", release.version_name),
            Update::Loading(part) => format!("Downloading the update, {:.0}%", part * 100.0),
            Update::Installed => "Restarting...".into(),
            Update::Failed(why) => why.clone(),
        };
        banner(ui, &text, |ui| match update {
            Update::Ready(release) => {
                if main_button(ui, "Update and restart", Vec2::ZERO).clicked() {
                    self.install(release, ui.ctx());
                }
            }
            Update::Loading(part) => _ = ui.add(egui::ProgressBar::new(part).desired_width(150.0).desired_height(8.0).fill(ORANGE)),
            Update::Latest | Update::Failed(_) => {
                if button(ui, "Close", Vec2::ZERO).clicked() {
                    *self.update.lock().unwrap() = Update::Nothing;
                }
            }
            _ => _ = ui.spinner(),
        });
    }

    fn draw_computers(&mut self, ui: &mut Ui, state: &State, shares: bool, ask: &dyn Fn(Do)) {
        title(ui, "Computers", "Connect to your computers, for work and for games.", |_| ());
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if state.looking {
                    ui.spinner();
                } else if link(ui, "Reload") {
                    ask(Do::Look);
                }
            });
        });
        ui.add_space(8.0);
        Frame::new().fill(DARK).corner_radius(8.0).inner_margin(26.0).show(ui, |ui| {
            const GAP: f32 = 16.0;
            ui.set_min_width(ui.available_width());
            let room = ui.available_width() + GAP;
            let size = vec2((room / (room / 236.0).floor().max(1.0) - GAP).floor(), 272.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(GAP, GAP);
                let me = self.me.as_ref().expect("signed in");
                let name = me.saved.lock().unwrap().host_name.clone();
                let toggle: fn(&mut Ui, Vec2) -> bool = if shares { |ui, size| button(ui, "Stop sharing", size).clicked() } else { |ui, size| main_button(ui, "Share", size).clicked() };
                if card(ui, size, &name, "This computer", true, CARD, toggle) {
                    share(me, !shares, ask);
                }
                for pc in &state.pcs {
                    let (status, on) = match (pc.near, pc.online) {
                        (Some(_), _) => ("On, in this network", true),
                        (None, true) => ("On", true),
                        _ => ("Off, or Rustsec is closed there", false),
                    };
                    let connect = |ui: &mut Ui, size| ui.add_enabled_ui(state.visit.is_none(), |ui| button(ui, "Connect", size).clicked()).inner;
                    if card(ui, size, &pc.name, status, on, PANEL, connect) {
                        ask(Do::Visit(pc.clone()));
                    }
                }
            });
            if state.pcs.is_empty() && !state.looking {
                ui.add_space(16.0);
                ui.label(RichText::new(format!("No other computer yet. Open Rustsec there and sign in with the same username and password; it must show the login code {}.", state.code)).color(GREY));
            }
        });
    }

    fn draw_settings(&mut self, ui: &mut Ui, code: &str, leave: &mut bool, ask: &dyn Fn(Do)) {
        title(ui, "Settings", "Changes take effect at once, even while you are connected.", |ui| {
            if link(ui, "Check for updates") {
                self.look_for_update(ui.ctx(), false);
            }
            ui.label(RichText::new(format!("Version {CURRENT_VERSION_NAME}")).color(GREY));
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 22.0;
            for (page, name) in [(Page::Client, "Client"), (Page::Host, "Host"), (Page::Network, "Network"), (Page::Hotkeys, "Hotkeys"), (Page::Account, "Account")] {
                let here = self.page == page;
                let text = if here { bold(name, 14.5) } else { RichText::new(name).size(14.5) };
                let tab = ui.add(Button::new(text.color(ORANGE)).frame(false)).on_hover_cursor(CursorIcon::PointingHand);
                if here {
                    ui.painter().hline(tab.rect.x_range(), tab.rect.bottom() + 4.0, Stroke::new(2.0_f32, ORANGE));
                }
                if tab.clicked() {
                    self.page = page;
                }
            }
        });
        ui.add_space(30.0);
        let me = self.me.as_mut().expect("signed in");
        match self.page {
            Page::Host => if draw_host(ui, me, ask) {
                *self.update.lock().unwrap() = Update::Installed;
            },
            Page::Network => draw_network(ui, me, ask),
            Page::Hotkeys => draw_hotkeys(ui),
            Page::Account => *leave |= draw_account(ui, me, code, &self.folder),
            Page::Client | Page::Computers => {
                let mut prefs = me.saved.lock().unwrap().prefs.clone();
                draw_client(ui, &mut prefs);
                let mut saved = me.saved.lock().unwrap();
                if saved.prefs != prefs {
                    saved.prefs = prefs;
                    saved.save();
                }
            }
        }
    }
}

fn share(me: &Me, on: bool, ask: &dyn Fn(Do)) {
    let mut saved = me.saved.lock().unwrap();
    saved.auto_host_enabled = on;
    saved.save();
    ask(Do::Share(on));
}

/// How this PC watches others.
fn draw_client(ui: &mut Ui, prefs: &mut Prefs) {
    heading(ui, "CLIENT SETTINGS");
    pick(ui, "Window mode", "How a connection opens.", &mut prefs.fullscreen, [("Full screen".into(), true), ("Window".into(), false)]);
    pick(ui, "Resolution", "Of the PC while you watch it. At the size of this screen every pixel is shown as it is. Afterwards the PC gets its own size back.", &mut prefs.size, SIZES.map(|size| (size.text(), size)));
    pick(ui, "Bandwidth limit", "More is sharper while things move. A slow line is noticed by itself.", &mut prefs.max_kbps, MBPS.map(|mbps| (format!("{mbps} Mbps"), mbps * 1000)));
    pick(ui, "Codec", "Automatic takes the best one that both computers can do.", &mut prefs.codec, CODECS.map(|(text, codec)| (text.into(), codec)));
    pick(ui, "When the line is slow", "Constant FPS makes the picture less sharp so that it stays smooth.", &mut prefs.smooth_first, [("Keep it sharp".into(), false), ("Constant FPS".into(), true)]);
    switch(ui, "Lock bitrate", "Always use the whole bandwidth limit.", &mut prefs.lock_bitrate);
    switch(ui, "Immersive mode", "Alt+Tab and the Windows key go to the PC.", &mut prefs.immersive);
    switch(ui, "Sound", "Hear what the PC plays.", &mut prefs.sound);
    switch(ui, "Shared clipboard", "Text and pictures you copy on one side can be pasted on the other.", &mut prefs.clipboard);
    switch(ui, "Overlay", "Show the Rustsec button while you are connected.", &mut prefs.button);
    switch(ui, "Stats", "Show delay, pictures per second and speed while you are connected.", &mut prefs.stats);
}

/// How others reach this PC. True if Rustsec has to start again for it.
fn draw_host(ui: &mut Ui, me: &mut Me, ask: &dyn Fn(Do)) -> bool {
    heading(ui, "HOST SETTINGS");
    let shares = me.saved.lock().unwrap().auto_host_enabled;
    let mut wanted = shares;
    switch(ui, "Hosting", "Your other devices can connect to this PC while Rustsec is open. The graphics card only works for this while somebody is connected.", &mut wanted);
    if wanted != shares {
        share(me, wanted, ask);
    }
    let starts = starts_with_windows();
    let mut wanted = starts;
    switch(ui, "Run when my computer starts", "Rustsec opens by itself after you sign in to Windows.", &mut wanted);
    if wanted != starts {
        if let Err(e) = start_with_windows(wanted) {
            me.front.set(|s| s.notice = format!("Windows did not accept that: {e:#}"));
        }
    }
    let (wish, admin) = (me.saved.lock().unwrap().as_admin, admin());
    let mut wanted = wish;
    let now = match (wish, admin == Some(true)) {
        (true, false) => " Right now it does not: Windows did not allow it.",
        (false, true) => " Right now it does, until you quit it.",
        _ => "",
    };
    switch(ui, "Control administrator windows", &format!("Your other devices can also click and type while the Task Manager, an installer or another window of an administrator is in front. For this Rustsec runs as administrator: whoever has your login can then change everything on this PC.{now}"), &mut wanted);
    if wanted != wish {
        let mut saved = me.saved.lock().unwrap();
        saved.as_admin = wanted;
        saved.save();
    }
    row(ui, "Host name", "What this PC is called on your other devices.", |ui| {
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut me.name).margin(Margin::symmetric(12, 9)).desired_width(200.0).char_limit(32));
            apply(ui, me, ask);
        });
    });
    wanted && !wish && admin == Some(false)
}

fn draw_network(ui: &mut Ui, me: &mut Me, ask: &dyn Fn(Do)) {
    heading(ui, "NETWORK SETTINGS");
    row(ui, "Host port", "The UDP port of this PC. It only matters if you open one in your router, which is hardly ever needed.", |ui| {
        ui.horizontal(|ui| {
            ui.add_sized([224.0, 36.0], egui::DragValue::new(&mut me.port).range(1024..=65535));
            apply(ui, me, ask);
        });
    });
}

/// Takes over the name and the port. Not while they are being typed: it interrupts who is connected.
fn apply(ui: &mut Ui, me: &Me, ask: &dyn Fn(Do)) {
    let mut saved = me.saved.lock().unwrap();
    let new = (me.name.trim(), me.port);
    let changed = new != (saved.host_name.as_str(), saved.host_port) && !new.0.is_empty();
    if ui.add_enabled_ui(changed, |ui| button(ui, "Apply", vec2(86.0, 36.0)).clicked()).inner {
        (saved.host_name, saved.host_port) = (new.0.into(), new.1);
        saved.save();
        ask(Do::Share(saved.auto_host_enabled));
    }
}

fn draw_hotkeys(ui: &mut Ui) {
    heading(ui, "HOTKEYS");
    for (name, text, keys) in [
        ("Menu", "Opens the menu of the connection.", "Ctrl+Shift+M"),
        ("Full screen", "Changes between full screen and a window.", "Ctrl+Shift+W"),
        ("Immersive mode", "Alt+Tab and the Windows key go to the PC, or stay here.", "Ctrl+Shift+I"),
        ("Switch display", "Shows the next monitor of the PC.", "Ctrl+Shift+D"),
        ("Disconnect", "Ends the connection.", "Ctrl+Alt+`"),
    ] {
        row(ui, name, text, |ui| {
            Frame::new().fill(DARK).stroke(Stroke::new(1.0_f32, EDGE)).corner_radius(5.0).inner_margin(Margin::symmetric(14, 9)).show(ui, |ui| {
                ui.set_width(290.0);
                ui.label(keys);
            });
        });
    }
}

/// True if the user wants to sign out.
fn draw_account(ui: &mut Ui, me: &Me, code: &str, folder: &std::path::Path) -> bool {
    heading(ui, "ACCOUNT");
    row(ui, "Username", "", |ui| ui.label(bold(&me.saved.lock().unwrap().username, 14.5)));
    row(ui, "Login code", "All your devices show the same code. Where it differs, the username or password was typed differently.", |ui| ui.label(bold(code, 14.5)));
    let leave = row(ui, "Sign out", "This PC forgets the login, and your other devices cannot reach it any more.", |ui| button(ui, "Sign out of this PC", vec2(180.0, 36.0)).clicked());
    row(ui, "Log", "What Rustsec did, for when something is wrong. It contains names and network addresses, but no password.", |ui| {
        if button(ui, "Open log", vec2(180.0, 36.0)).clicked() {
            let _ = std::process::Command::new("notepad").arg(folder.join("rustsec.log")).spawn();
        }
    });
    leave
}

fn family(name: &str) -> FontFamily {
    FontFamily::Name(name.into())
}

/// The letters and icons that come with Windows. Without one of the files, egui's own letters do.
fn fonts() -> FontDefinitions {
    let folder = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_default()).join("Fonts");
    let mut fonts = FontDefinitions::default();
    for (family, file) in [(FontFamily::Proportional, "segoeui.ttf"), (family("light"), "segoeuil.ttf"), (family("bold"), "seguisb.ttf"), (family("icons"), "segmdl2.ttf")] {
        let mut files = fonts.families[&FontFamily::Proportional].clone();
        if let Ok(data) = std::fs::read(folder.join(file)) {
            fonts.font_data.insert(file.into(), Arc::new(FontData::from_owned(data)));
            files.insert(0, file.into());
        }
        fonts.families.insert(family, files);
    }
    fonts
}

fn bold(text: &str, size: f32) -> RichText {
    RichText::new(text).family(family("bold")).size(size)
}

fn light(text: &str, size: f32) -> RichText {
    RichText::new(text).family(family("light")).size(size)
}

/// The name of a page, what it is for, and something at the right.
fn title(ui: &mut Ui, name: &str, text: &str, right: impl FnOnce(&mut Ui)) {
    ui.label(light(name, 42.0));
    ui.horizontal(|ui| {
        ui.label(text);
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
    ui.add_space(10.0);
    let line = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover()).0;
    ui.painter().rect_filled(line, 0.0, EDGE);
    ui.add_space(10.0);
}

fn heading(ui: &mut Ui, text: &str) {
    ui.label(bold(text, 16.0));
    ui.add_space(20.0);
}

/// One setting: what it is at the left, and what it is set to at the right.
fn row<R>(ui: &mut Ui, name: &str, text: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let answer = ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(310.0);
            ui.label(RichText::new(name).size(14.5));
            ui.label(RichText::new(text).small().color(GREY));
        });
        ui.add_space(20.0);
        ui.vertical(add).inner
    });
    ui.add_space(20.0);
    answer.inner
}

/// A setting that is one of several things.
fn pick<T: PartialEq, const N: usize>(ui: &mut Ui, name: &str, text: &str, now: &mut T, all: [(String, T); N]) {
    row(ui, name, text, |ui| {
        ui.spacing_mut().interact_size.y = 38.0;
        let chosen = all.iter().find(|(_, value)| value == now).map_or("", |(text, _)| text).to_owned();
        let triangle = |ui: &Ui, place: Rect, _: &egui::style::WidgetVisuals, _: bool, _: egui::AboveOrBelow| {
            let c = place.center();
            let corners = [c + vec2(-6.0, -4.5), c + vec2(6.0, -4.5), c + vec2(0.0, 5.0)];
            ui.painter().add(Shape::convex_polygon(corners.into(), WHITE, Stroke::NONE));
        };
        let list = ComboBox::from_id_salt(name).width(320.0).height(420.0).selected_text(chosen).icon(triangle).show_ui(ui, |ui| {
            ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::NONE;
            all.into_iter().for_each(|(text, value)| _ = ui.selectable_value(now, value, text));
        });
        list.response.widget_info(|| WidgetInfo::labeled(WidgetType::ComboBox, true, name));
    });
}

fn switch(ui: &mut Ui, name: &str, text: &str, on: &mut bool) {
    pick(ui, name, text, on, [("On".into(), true), ("Off".into(), false)]);
}

/// The button for what the user most likely wants here.
fn main_button(ui: &mut Ui, text: &str, size: Vec2) -> Response {
    paint_button(ui, text, size, INK, [ORANGE, rgb(0xFF8760), rgb(0xE65A2E)], Color32::TRANSPARENT)
}

fn button(ui: &mut Ui, text: &str, size: Vec2) -> Response {
    paint_button(ui, text, size, WHITE, [Color32::TRANSPARENT, EDGE, DARK], rgb(0xB9BABF))
}

/// A button with its text in the middle, at least as big as `size`. It is filled differently while
/// the mouse is over it and while it is pressed.
fn paint_button(ui: &mut Ui, text: &str, size: Vec2, colour: Color32, fills: [Color32; 3], edge: Color32) -> Response {
    let text = ui.painter().layout_no_wrap(text.into(), FontId::new(14.0, family("bold")), colour);
    let (place, response) = ui.allocate_exact_size(size.max(text.size() + vec2(32.0, 14.0)), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), text.text()));
    let fill = fills[if response.is_pointer_button_down_on() { 2 } else { response.hovered() as usize }];
    let edge = if response.has_focus() { Stroke::new(2.0_f32, WHITE) } else { Stroke::new(1.0_f32, edge) };
    ui.painter().rect(place, 5.0, fill, edge, StrokeKind::Inside);
    ui.painter().galley(place.center() - text.size() / 2.0, text, colour);
    response
}

/// A text to click on.
fn link(ui: &mut Ui, text: &str) -> bool {
    ui.add(Button::new(bold(text, 14.0).color(ORANGE)).frame(false)).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn banner(ui: &mut Ui, text: &str, add: impl FnOnce(&mut Ui)) {
    Frame::new().fill(CARD).stroke(Stroke::new(1.0_f32, ORANGE)).corner_radius(6.0).inner_margin(Margin::symmetric(16, 10)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                add(ui);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.label(text));
            });
        });
    });
    ui.add_space(14.0);
}

/// One computer, with a button at the bottom. True if that was clicked.
fn card(ui: &mut Ui, size: Vec2, name: &str, status: &str, on: bool, fill: Color32, button: impl FnOnce(&mut Ui, Vec2) -> bool) -> bool {
    let place = ui.allocate_exact_size(size, Sense::hover()).0;
    ui.painter().rect(place, 4.0, fill, Stroke::new(1.0_f32, EDGE), StrokeKind::Inside);
    draw_pc(ui.painter(), place.center_top() + vec2(0.0, 82.0), on);
    let mut inside = ui.new_child(UiBuilder::new().max_rect(place.shrink(18.0)).layout(Layout::bottom_up(Align::Min)));
    let clicked = button(&mut inside, vec2(size.x - 36.0, 36.0));
    inside.spacing_mut().item_spacing.y = 2.0;
    inside.add_space(12.0);
    inside.add(Label::new(RichText::new(status).small().color(GREY)).truncate());
    inside.add(Label::new(bold(name, 15.0)).truncate());
    clicked
}

/// A monitor and a PC around `c`. While they are on, there is a mouse pointer on the screen.
fn draw_pc(p: &Painter, c: Pos2, on: bool) {
    let (line, glass) = (Stroke::new(3.0_f32, rgb(0x77787D)), rgb(0x17181A));
    let screen = Rect::from_center_size(c - vec2(18.0, 6.0), vec2(92.0, 62.0));
    let tower = Rect::from_min_size(c + vec2(38.0, -37.0), vec2(28.0, 78.0));
    let foot = screen.center_bottom();
    p.line_segment([foot, foot + vec2(0.0, 14.0)], Stroke::new(10.0_f32, line.color));
    p.line_segment([foot + vec2(-20.0, 15.0), foot + vec2(20.0, 15.0)], line);
    p.rect(screen, 4.0, glass, line, StrokeKind::Inside);
    p.rect(tower, 3.0, glass, line, StrokeKind::Inside);
    for y in [13.0, 20.0] {
        p.line_segment([tower.left_top() + vec2(8.0, y), tower.right_top() + vec2(-8.0, y)], Stroke::new(2.0_f32, line.color));
    }
    p.circle_filled(tower.center_bottom() - vec2(0.0, 14.0), 3.0, if on { GREEN } else { line.color });
    if on {
        // The pointer of the logo. It is not convex, but it is filled from the first corner.
        let corners = [(0.0, 0.0), (24.0, 9.9), (14.0, 14.0), (9.9, 24.0)].map(|(x, y)| screen.center() + vec2(x - 9.0, y - 10.0));
        p.add(Shape::convex_polygon(corners.into(), ORANGE, Stroke::NONE));
    }
}

fn icon_button(ui: &mut Ui, icon: &str, active: bool, colour: Color32, name: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, active, name));
    if active || response.hovered() || response.has_focus() {
        ui.painter().circle_filled(rect.center(), 22.0, if active { rgb(0x101113) } else { CARD });
    }
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, FontId::new(20.0, family("icons")), if active { ORANGE } else { colour });
    response.on_hover_text(name).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::Size;
    use rustsec_net::find::Listed;
    use egui::accesskit::{Node, Role};
    use egui::{pos2, vec2, Event, PointerButton, Pos2, RawInput, Rect};
    use rustsec_protocol::wire::Codec;
    use std::cell::RefCell;

    thread_local!(static ASKED: RefCell<Option<UnboundedReceiver<Do>>> = const { RefCell::new(None) });

    /// Uses the main window without ever showing it. It reads what a screen reader would.
    struct Robot {
        ctx: Context,
        app: App,
        seen: Vec<Node>,
    }

    impl Robot {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("rustsec-window-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).unwrap();
            let ctx = Context::default();
            ctx.enable_accesskit();
            let app = App::new(&ctx, folder, |runtime, _, _, _, todo| {
                ASKED.set(Some(todo));
                runtime.spawn(async {})
            });
            let mut robot = Self { ctx, app: app.unwrap(), seen: vec![] };
            robot.frame(vec![]);
            robot
        }

        fn signed_in(name: &str) -> Self {
            let mut robot = Self::new(name);
            (robot.app.username, robot.app.password) = ("ana".into(), "kopi pahit 7 gelas".into());
            robot.click("Sign in");
            assert!(robot.app.me.is_some(), "{}", robot.text());
            assert!(matches!((robot.asked(), robot.asked()), (Some(Do::Share(true)), Some(Do::Look))));
            robot
        }

        fn frame(&mut self, events: Vec<Event>) {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1160.0, 1400.0))), events, ..Default::default() };
            let output = self.ctx.run(input, |ctx| self.app.draw(ctx));
            self.seen = output.platform_output.accesskit_update.unwrap().nodes.into_iter().map(|(_, node)| node).collect();
        }

        fn text(&self) -> String {
            self.seen.iter().filter_map(|n| n.value().or(n.label())).collect::<Vec<_>>().join("\n")
        }

        /// False if there is such a thing, but it cannot be used now.
        fn click(&mut self, name: &str) -> bool {
            self.frame(vec![]);
            let thing = self.seen.iter().find(|n| n.label() == Some(name) && n.role() != Role::Label);
            let thing = thing.unwrap_or_else(|| panic!("no {name:?} in {}", self.text())).clone();
            let place = thing.bounds().unwrap();
            let at = pos2(((place.x0 + place.x1) / 2.0) as f32, ((place.y0 + place.y1) / 2.0) as f32);
            let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            for event in [Event::PointerMoved(at), button(true), button(false)] {
                self.frame(vec![event]);
            }
            self.frame(vec![]);
            !thing.is_disabled()
        }

        /// Opens a dropdown and takes something from it.
        fn pick(&mut self, name: &str, what: &str) {
            self.click(name);
            self.click(what);
        }

        fn asked(&self) -> Option<Do> {
            ASKED.with_borrow_mut(|todo| todo.as_mut().unwrap().try_recv().ok())
        }

        fn state(&mut self, change: impl FnOnce(&mut State)) {
            self.app.me.as_ref().unwrap().front.set(change);
        }

        fn saved<T>(&self, read: impl FnOnce(&Saved) -> T) -> T {
            read(&self.app.me.as_ref().unwrap().saved.lock().unwrap())
        }
    }

    impl Drop for Robot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.app.folder);
        }
    }

    #[test]
    fn signing_in_keeps_the_login_and_signing_out_forgets_it() {
        let mut robot = Robot::new("login");
        (robot.app.username, robot.app.password) = ("ana".into(), "short".into());
        robot.click("Sign in");
        assert!(robot.app.me.is_none() && robot.text().contains("at least 10 characters"), "{}", robot.text());
        drop(robot);

        let mut robot = Robot::signed_in("login");
        let file = robot.app.folder.join("account.json");
        assert!(std::fs::read_to_string(&file).unwrap().contains("ana"));
        assert!(robot.app.password.is_empty(), "the password stays in memory");
        robot.click("Sign out");
        assert!(robot.app.me.is_none() && !file.exists());
        assert!(ASKED.with_borrow(|todo| todo.as_ref().unwrap().is_closed()), "the work goes on after signing out");
    }

    #[test]
    fn the_buttons_do_what_they_say() {
        let mut robot = Robot::signed_in("buttons");
        robot.state(|s| s.pcs = vec![Listed { id: [1; 16], name: "home".into(), online: true, near: None }]);
        robot.click("Connect");
        assert!(matches!(robot.asked(), Some(Do::Visit(pc)) if pc.name == "home"));
        robot.state(|s| s.visit = Some("Connected to home".into()));
        assert!(!robot.click("Connect"), "one PC at a time");
        assert!(robot.asked().is_none());
        robot.click("Disconnect");
        assert!(matches!(robot.asked(), Some(Do::Leave)));
        robot.click("Stop sharing");
        assert!(matches!(robot.asked(), Some(Do::Share(false))) && robot.saved(|s| !s.auto_host_enabled));
        robot.click("Share");
        assert!(matches!(robot.asked(), Some(Do::Share(true))) && robot.saved(|s| s.auto_host_enabled));
        robot.click("Reload");
        assert!(matches!(robot.asked(), Some(Do::Look)));
        robot.state(|s| s.notice = "home does not answer.".into());
        robot.click("Close");
        assert!(!robot.text().contains("home does not answer."), "{}", robot.text());
    }

    #[test]
    fn settings_are_kept() {
        let mut robot = Robot::signed_in("settings");
        robot.click("Settings");
        robot.pick("Codec", "H.264");
        robot.pick("Bandwidth limit", "50 Mbps");
        robot.pick("Resolution", "1920 x 1080");
        robot.pick("Sound", "Off");
        let prefs = robot.saved(|s| s.prefs.clone());
        assert_eq!((prefs.codec, prefs.max_kbps, prefs.size, prefs.sound), (Some(Codec::H264), 50_000, Size::Fixed(1920, 1080), false));
        let kept: Saved = serde_json::from_str(&std::fs::read_to_string(robot.app.folder.join("account.json")).unwrap()).unwrap();
        assert_eq!(kept.prefs, prefs);
    }

    #[test]
    fn every_kind_of_setting_has_its_page() {
        let mut robot = Robot::signed_in("pages");
        robot.state(|s| s.code = "K7Q2".into());
        robot.click("Settings");
        for (tab, inside) in [("Host", "Host name"), ("Network", "Host port"), ("Hotkeys", "Ctrl+Shift+W"), ("Account", "K7Q2"), ("Client", "Codec")] {
            robot.click(tab);
            assert!(robot.text().contains(inside), "{tab} shows {}", robot.text());
        }
    }

    #[test]
    fn a_new_name_counts_once_it_is_applied() {
        let mut robot = Robot::signed_in("name");
        robot.click("Settings");
        robot.click("Host");
        assert!(!robot.click("Apply"), "there is nothing new");
        robot.app.me.as_mut().unwrap().name = " attic ".into();
        assert!(robot.asked().is_none() && robot.saved(|s| s.host_name != "attic"));
        assert!(robot.click("Apply"));
        assert!(matches!(robot.asked(), Some(Do::Share(true))) && robot.saved(|s| s.host_name == "attic"));
    }

    #[test]
    fn rustsec_starts_again_to_become_administrator() {
        let mut robot = Robot::signed_in("admin");
        let again = |robot: &Robot| matches!(*robot.app.update.lock().unwrap(), Update::Installed);
        robot.click("Settings");
        robot.click("Host");
        robot.pick("Control administrator windows", "On");
        assert!(robot.saved(|s| s.as_admin));
        assert_eq!(again(&robot), admin() == Some(false), "only where it helps");
        robot.app.update = Arc::default();
        robot.pick("Control administrator windows", "Off");
        assert!(robot.saved(|s| !s.as_admin) && !again(&robot));
    }

    #[test]
    fn closing_asks_first_while_the_pc_is_shared() {
        let mut robot = Robot::signed_in("closing");
        let close = |robot: &mut Robot| {
            let mut input = RawInput::default();
            input.viewports.entry(input.viewport_id).or_default().events.push(egui::ViewportEvent::Close);
            let output = robot.ctx.run(input, |ctx| robot.app.draw(ctx));
            output.viewport_output.into_values().flat_map(|v| v.commands).any(|c| c == egui::ViewportCommand::CancelClose)
        };
        assert!(close(&mut robot), "closed without a word");
        robot.click("Cancel");
        robot.click("Stop sharing");
        assert!(!close(&mut robot), "asked although nothing is shared");
    }
}
