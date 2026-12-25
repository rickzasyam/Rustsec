//! The main window: signing in, this PC, the user's other PCs, and the settings.

use crate::home::{live, login, Do, Front, State, World};
use crate::host::this_pc;
use crate::saved::{device_id, folder, starts_with_windows, start_with_windows, Prefs, Saved, CODECS, MBPS, SIZES};
use crate::updater::{self, Update, CURRENT_VERSION_NAME};
use crate::viewer::Order;
use anyhow::{anyhow, Result};
use egui::load::SizedTexture;
use egui::{pos2, vec2, Align, Button, Color32, Context, Frame, Layout, Margin, Rect, RichText, Stroke, StrokeKind, TextEdit, Ui, ViewportCommand, WidgetInfo, WidgetType};
use rustsec_net::link::Reach;
use rustsec_protocol::account::DeviceId;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const WHITE: Color32 = Color32::WHITE;
const GREY: Color32 = rgb(0x9CA3AF);
const BLUE: Color32 = rgb(0x0284C7);
const SKY: Color32 = rgb(0x38BDF8);
const GREEN: Color32 = rgb(0x4ADE80);
const RED: Color32 = rgb(0xF87171);
const DARK: Color32 = rgb(0x121419);
const BAR: Color32 = rgb(0x161920);
const PANEL: Color32 = rgb(0x1B1E25);
const EDGE: Color32 = rgb(0x2F3645);

const fn rgb(code: u32) -> Color32 {
    Color32::from_rgb((code >> 16) as u8, (code >> 8) as u8, code as u8)
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Computers,
    Watching,
    Sharing,
}

#[derive(Clone, Copy)]
enum Icon {
    Computers,
    Settings,
    Leave,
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

/// Shows the window until the user quits. True if a new version waits to be started.
pub fn run(minimized: bool) -> Result<bool> {
    let icon = egui::IconData { rgba: include_bytes!("../assets/icon_64.rgba").to_vec(), width: 64, height: 64 };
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
        let mut look = egui::Visuals::dark();
        (look.panel_fill, look.window_fill, look.extreme_bg_color, look.faint_bg_color) = (PANEL, BAR, DARK, rgb(0x222630));
        let widgets = &mut look.widgets;
        (widgets.noninteractive.bg_fill, widgets.inactive.bg_fill) = (PANEL, rgb(0x262B36));
        (widgets.hovered.bg_fill, widgets.active.bg_fill) = (rgb(0x313847), rgb(0x0EA5E9));
        for state in [&mut widgets.inactive, &mut widgets.hovered, &mut widgets.active] {
            state.weak_bg_fill = state.bg_fill;
        }
        // Fields and buttons stand out from the dark cards.
        widgets.inactive.bg_stroke = Stroke::new(1.0_f32, EDGE);
        look.selection.bg_fill = BLUE;
        ctx.set_visuals(look);
        ctx.all_styles_mut(|style| {
            use egui::{FontId, TextStyle::*};
            for (kind, size) in [(Small, 11.5), (Body, 13.5), (Button, 13.5), (Monospace, 13.0)] {
                let family = style.text_styles.get(&kind).map_or(egui::FontFamily::Proportional, |f| f.family.clone());
                style.text_styles.insert(kind, FontId::new(size, family));
            }
            style.spacing.button_padding = vec2(10.0, 5.0);
        });
        let logo = egui::ColorImage::from_rgba_unmultiplied([64, 64], include_bytes!("../assets/icon_64.rgba"));
        Ok(Self {
            device: device_id(&folder)?,
            folder,
            runtime: Runtime::new()?,
            live,
            work: None,
            logo: ctx.load_texture("logo", logo, egui::TextureOptions::LINEAR),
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

        let bar = |sides| Frame::new().fill(BAR).inner_margin(Margin::symmetric(sides, 8));
        let mut leave = false;
        egui::SidePanel::left("pages").resizable(false).exact_width(68.0).frame(Frame::new().fill(DARK).inner_margin(Margin::symmetric(8, 16))).show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.image(SizedTexture::new(self.logo.id(), vec2(34.0, 34.0)));
                ui.add_space(28.0);
                if icon_button(ui, Icon::Computers, self.page == Page::Computers, "Computers") {
                    self.page = Page::Computers;
                }
                ui.add_space(12.0);
                if icon_button(ui, Icon::Settings, self.page != Page::Computers, "Settings") {
                    self.page = Page::Watching;
                }
                ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                    ui.add_space(8.0);
                    leave = icon_button(ui, Icon::Leave, false, "Sign out");
                });
            });
        });
        egui::TopBottomPanel::top("account").exact_height(46.0).frame(bar(20)).show(ctx, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(username).strong().size(14.0).color(WHITE));
                ui.label(RichText::new(format!("Login code {}", state.code)).small().color(GREY))
                    .on_hover_text("All your devices show the same code. Where it differs, the username or password was typed differently.");
                ui.add_space(12.0);
                if ui.small_button(format!("v{CURRENT_VERSION_NAME} | Update")).clicked() {
                    self.look_for_update(ctx, false);
                }
            });
        });
        if let Some(visit) = &state.visit {
            egui::TopBottomPanel::bottom("visit").exact_height(48.0).frame(bar(20)).show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new(visit).color(GREEN));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Disconnect").clicked() {
                            ask(Do::Leave);
                        }
                    });
                });
            });
        }
        egui::CentralPanel::default().frame(Frame::new().fill(PANEL).inner_margin(Margin::symmetric(34, 24))).show(ctx, |ui| {
            self.draw_update(ui);
            if !state.notice.is_empty() {
                banner(ui, &state.notice, |ui| {
                    if ui.button("Close").clicked() {
                        self.me.as_ref().expect("signed in").front.set(|s| s.notice.clear());
                    }
                });
            }
            match self.page {
                Page::Computers => self.draw_computers(ui, &state, shares, &ask),
                _ => self.draw_settings(ui, &ask),
            }
        });
        if leave {
            self.sign_out();
        }
    }

    fn draw_login(&mut self, ctx: &Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(72.0);
                ui.image(SizedTexture::new(self.logo.id(), vec2(64.0, 64.0)));
                ui.add_space(10.0);
                ui.label(RichText::new("RUSTSEC").size(32.0).strong().color(WHITE));
                ui.label(RichText::new("Sign in with the same username and password on all your devices.").color(GREY));
                ui.add_space(24.0);
                Frame::new().fill(BAR).stroke(Stroke::new(1.0_f32, EDGE)).corner_radius(10.0).inner_margin(24.0).show(ui, |ui| {
                    ui.set_width(340.0);
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        let field = |ui: &mut Ui, name, text, hidden| {
                            let label = ui.label(RichText::new(name).color(WHITE));
                            let field = ui.add(TextEdit::singleline(text).password(hidden).margin(Margin::symmetric(8, 7)).desired_width(324.0)).labelled_by(label.id);
                            ui.add_space(12.0);
                            field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        };
                        let enter = field(ui, "Username", &mut self.username, false) | field(ui, "Password", &mut self.password, true);
                        if !self.trouble.is_empty() {
                            ui.label(RichText::new(&self.trouble).color(RED));
                            ui.add_space(8.0);
                        }
                        let button = Button::new(RichText::new("Sign in").strong().size(15.0).color(WHITE)).fill(BLUE);
                        if ui.add_sized([340.0, 40.0], button).clicked() || enter {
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
                });
                ui.add_space(16.0);
                let hint = "New here? Make up a username and a password. No server knows them, so nobody can reset them for you.\nA few unrelated words are easy to remember and hard to guess.";
                ui.label(RichText::new(hint).small().color(GREY));
            });
        });
    }

    fn draw_question(&mut self, ctx: &Context) {
        egui::Modal::new("quit".into()).frame(Frame::popup(&ctx.style()).inner_margin(20.0)).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("Quit Rustsec?").size(18.0).color(WHITE));
            ui.add_space(6.0);
            ui.label("Your other devices cannot reach this PC while Rustsec is closed. Minimized, it goes on working.");
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui.add(Button::new(RichText::new("Minimize").color(WHITE)).fill(BLUE)).clicked() {
                    self.asking = false;
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
                if ui.button("Quit").clicked() {
                    self.quit = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                if ui.button("Cancel").clicked() {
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
            Update::Loading(_) => "Downloading the update...".into(),
            Update::Installed => "Restarting...".into(),
            Update::Failed(why) => why.clone(),
        };
        banner(ui, &text, |ui| match update {
            Update::Ready(release) => {
                if ui.add(Button::new(RichText::new("Update and restart").strong().color(WHITE)).fill(BLUE)).clicked() {
                    self.install(release, ui.ctx());
                }
            }
            Update::Loading(part) => _ = ui.add(egui::ProgressBar::new(part).desired_width(150.0).show_percentage()),
            Update::Latest | Update::Failed(_) => {
                if ui.button("Close").clicked() {
                    *self.update.lock().unwrap() = Update::Nothing;
                }
            }
            _ => _ = ui.spinner(),
        });
    }

    fn draw_computers(&mut self, ui: &mut Ui, state: &State, shares: bool, ask: &dyn Fn(Do)) {
        title(ui, "Computers", "Connect to your computers, for work and for games.");
        ui.horizontal(|ui| {
            ui.label(RichText::new("YOUR COMPUTERS").small().strong().color(GREY));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if state.looking {
                    ui.spinner();
                } else if ui.add(Button::new(RichText::new("Reload").strong().color(SKY)).frame(false)).clicked() {
                    ask(Do::Look);
                }
            });
        });
        ui.add_space(10.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            Frame::new().fill(BAR).corner_radius(10.0).inner_margin(18.0).show(ui, |ui| {
                ui.set_min_size(vec2(ui.available_width(), 260.0));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(16.0, 16.0);
                    let me = self.me.as_ref().expect("signed in");
                    let name = me.saved.lock().unwrap().host_name.clone();
                    let status = if state.sharing.is_empty() { "Your other devices cannot reach it" } else { &state.sharing };
                    let button = if shares { Button::new("Stop sharing") } else { Button::new(RichText::new("Share this PC").color(WHITE)).fill(BLUE) };
                    if card(ui, &self.logo, &name, &format!("This computer\n{status}"), if shares { GREEN } else { GREY }, true, button) {
                        share(me, !shares, ask);
                    }
                    for pc in &state.pcs {
                        let (status, colour) = match (pc.near, pc.online) {
                            (Some(_), _) => ("On, in this network", GREEN),
                            (None, true) => ("On", GREEN),
                            _ => ("Off, or Rustsec is closed there", GREY),
                        };
                        let button = Button::new(RichText::new("Connect").strong().color(WHITE)).fill(BLUE);
                        if card(ui, &self.logo, &pc.name, status, colour, state.visit.is_none(), button) {
                            ask(Do::Visit(pc.clone()));
                        }
                    }
                });
                if state.pcs.is_empty() && !state.looking {
                    ui.add_space(12.0);
                    ui.label(RichText::new(format!("No other computer yet. Open Rustsec there and sign in with the same username and password; it must show the login code {}.", state.code)).color(GREY));
                }
            });
        });
    }

    fn draw_settings(&mut self, ui: &mut Ui, ask: &dyn Fn(Do)) {
        title(ui, "Settings", "Changes take effect at once, even while you are connected.");
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 18.0;
            for (page, name) in [(Page::Watching, "Client"), (Page::Sharing, "Host")] {
                let colour = if self.page == page { SKY } else { GREY };
                if ui.add(Button::new(RichText::new(name).size(14.0).strong().color(colour)).frame(false)).clicked() {
                    self.page = page;
                }
            }
        });
        ui.add_space(18.0);
        let me = self.me.as_mut().expect("signed in");
        egui::ScrollArea::vertical().show(ui, |ui| match self.page {
            Page::Sharing => draw_host(ui, me, &self.folder, ask),
            _ => {
                let mut prefs = me.saved.lock().unwrap().prefs.clone();
                draw_client(ui, &mut prefs);
                let mut saved = me.saved.lock().unwrap();
                if saved.prefs != prefs {
                    saved.prefs = prefs;
                    saved.save();
                }
            }
        });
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
    fn choose<T: PartialEq>(ui: &mut Ui, now: &mut T, all: impl IntoIterator<Item = (String, T)>) {
        ui.horizontal_wrapped(|ui| all.into_iter().for_each(|(text, value)| _ = ui.selectable_value(now, value, text)));
    }
    row(ui, "Speed limit", "More is sharper while things move. A slow line is noticed by itself.", |ui| {
        choose(ui, &mut prefs.max_kbps, MBPS.map(|mbps| (format!("{mbps} Mbps"), mbps * 1000)));
    });
    row(ui, "Resolution of the PC", "At the size of this screen every pixel is shown as it is. The PC gets its own size back afterwards.", |ui| {
        choose(ui, &mut prefs.size, SIZES.map(|size| (size.text(), size)));
    });
    row(ui, "When the line is slow", "Normally the picture stays sharp and shows fewer frames.", |ui| {
        ui.checkbox(&mut prefs.smooth_first, "Constant FPS: rather less sharp than less smooth");
        ui.checkbox(&mut prefs.lock_bitrate, "Lock bitrate: always use the whole speed limit");
    });
    row(ui, "Video codec", "Automatic takes the best one that both computers can do.", |ui| {
        choose(ui, &mut prefs.codec, CODECS.map(|(text, codec)| (text.into(), codec)));
    });
    row(ui, "Window", "", |ui| {
        ui.checkbox(&mut prefs.fullscreen, "Start in full screen");
        ui.checkbox(&mut prefs.immersive, "Alt+Tab and Windows key go to the PC");
        ui.checkbox(&mut prefs.button, "Menu button");
        ui.checkbox(&mut prefs.stats, "Show stats");
    });
    row(ui, "Sound and clipboard", "Text and pictures you copy on one side can be pasted on the other.", |ui| {
        ui.checkbox(&mut prefs.sound, "Sound");
        ui.checkbox(&mut prefs.clipboard, "Shared clipboard");
    });
    row(ui, "Shortcuts", "While you are connected.", |ui| {
        for (keys, what) in [
            ("Ctrl+Shift+M", "Menu"),
            ("Ctrl+Shift+W", "Full screen or window"),
            ("Ctrl+Shift+I", "Alt+Tab and Windows key go to the PC, or stay here"),
            ("Ctrl+Shift+D", "Next monitor"),
            ("Ctrl+Alt+`", "Disconnect"),
        ] {
            ui.horizontal(|ui| {
                ui.add_sized([110.0, 18.0], egui::Label::new(RichText::new(keys).monospace().color(WHITE)));
                ui.label(what);
            });
        }
    });
}

/// How others reach this PC.
fn draw_host(ui: &mut Ui, me: &mut Me, folder: &std::path::Path, ask: &dyn Fn(Do)) {
    row(ui, "Sharing", "The graphics card only works for this while somebody is connected.", |ui| {
        let mut shares = me.saved.lock().unwrap().auto_host_enabled;
        if ui.checkbox(&mut shares, "Share this PC while Rustsec is open").changed() {
            share(me, shares, ask);
        }
        let mut autostart = starts_with_windows();
        if ui.checkbox(&mut autostart, "Start Rustsec when I sign in to Windows").changed() {
            if let Err(e) = start_with_windows(autostart) {
                me.front.set(|s| s.notice = format!("Windows did not accept that: {e:#}"));
            }
        }
    });
    row(ui, "Name and port", "The UDP port only matters if you open one in your router, which is hardly ever needed.", |ui| {
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut me.name).margin(Margin::symmetric(8, 5)).desired_width(220.0).char_limit(32));
            ui.add(egui::DragValue::new(&mut me.port).range(1024..=65535));
            let mut saved = me.saved.lock().unwrap();
            let new = (me.name.trim(), me.port);
            let changed = new != (saved.host_name.as_str(), saved.host_port) && !new.0.is_empty();
            if ui.add_enabled(changed, Button::new("Apply")).clicked() {
                (saved.host_name, saved.host_port) = (new.0.into(), new.1);
                saved.save();
                ask(Do::Share(saved.auto_host_enabled));
            }
        });
    });
    row(ui, "Something wrong?", "The log says what Rustsec did. It contains names and network addresses, but no password.", |ui| {
        if ui.button("Open log").clicked() {
            let _ = std::process::Command::new("notepad").arg(folder.join("rustsec.log")).spawn();
        }
    });
}

fn title(ui: &mut Ui, name: &str, text: &str) {
    ui.label(RichText::new(name).size(34.0).color(WHITE));
    ui.label(RichText::new(text).size(13.5).color(GREY));
    ui.add_space(10.0);
    ui.separator();
    ui.add_space(10.0);
}

fn row(ui: &mut Ui, name: &str, text: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(300.0);
            ui.label(RichText::new(name).strong().color(WHITE));
            ui.label(RichText::new(text).small().color(GREY));
        });
        ui.add_space(24.0);
        ui.vertical(add);
    });
    ui.add_space(18.0);
}

fn banner(ui: &mut Ui, text: &str, add: impl FnOnce(&mut Ui)) {
    Frame::new().fill(rgb(0x0F2438)).stroke(Stroke::new(1.0_f32, BLUE)).corner_radius(6.0).inner_margin(Margin::symmetric(14, 9)).show(ui, |ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            add(ui);
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.label(RichText::new(text).color(WHITE)));
        });
    });
    ui.add_space(12.0);
}

/// One computer. True if its button was clicked.
fn card(ui: &mut Ui, logo: &egui::TextureHandle, name: &str, status: &str, colour: Color32, usable: bool, button: Button) -> bool {
    let frame = Frame::new().fill(rgb(0x1E222B)).stroke(Stroke::new(1.0_f32, EDGE)).corner_radius(8.0).inner_margin(14.0);
    let inside = |ui: &mut Ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            ui.image(SizedTexture::new(logo.id(), vec2(54.0, 54.0)));
        });
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.add_space(12.0);
        ui.label(RichText::new(name.to_uppercase()).strong().size(13.5).color(WHITE));
        ui.label(RichText::new(status).small().color(colour));
        let button = button.min_size(vec2(196.0, 34.0));
        ui.with_layout(Layout::bottom_up(Align::Center), |ui| ui.add_enabled(usable, button).clicked()).inner
    };
    frame.show(ui, |ui| ui.allocate_ui_with_layout(vec2(196.0, 204.0), Layout::top_down(Align::Min), inside).inner).inner
}

fn icon_button(ui: &mut Ui, icon: Icon, active: bool, name: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(44.0, 44.0), egui::Sense::click());
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, active, name));
    let lit = response.hovered() || response.has_focus();
    let (back, fg) = match icon {
        Icon::Leave => (rgb(if lit { 0x3B1D24 } else { 0x21171C }), RED),
        _ if active => (BLUE, WHITE),
        _ if lit => (rgb(0x262B36), WHITE),
        _ => (rgb(0x1B1F28), GREY),
    };
    let (p, c) = (ui.painter(), rect.center());
    p.circle_filled(c, 21.0, back);
    let stroke = Stroke::new(1.8_f32, fg);
    match icon {
        Icon::Computers => {
            let screen = Rect::from_center_size(c - vec2(0.0, 2.0), vec2(18.0, 12.0));
            p.rect_stroke(screen, 2.0, stroke, StrokeKind::Middle);
            p.line_segment([c + vec2(0.0, 4.0), c + vec2(0.0, 8.0)], stroke);
            p.line_segment([c + vec2(-5.5, 8.0), c + vec2(5.5, 8.0)], stroke);
        }
        Icon::Settings => {
            p.circle_stroke(c, 5.2, stroke);
            p.circle_filled(c, 1.8, fg);
            for i in 0..8 {
                let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                let dir = vec2(a.cos(), a.sin());
                p.line_segment(
                    [c + dir * 6.0, c + dir * 8.6],
                    Stroke::new(2.2_f32, fg),
                );
            }
        }
        Icon::Leave => {
            let x0 = c.x - 7.5;
            let x1 = c.x - 1.5;
            let y0 = c.y - 7.0;
            let y1 = c.y + 7.0;
            p.line_segment([pos2(x1, y0), pos2(x0, y0)], stroke);
            p.line_segment([pos2(x0, y0), pos2(x0, y1)], stroke);
            p.line_segment([pos2(x0, y1), pos2(x1, y1)], stroke);
            p.line_segment([c + vec2(-2.0, 0.0), c + vec2(7.5, 0.0)], stroke);
            p.line_segment([c + vec2(3.8, -3.6), c + vec2(7.5, 0.0)], stroke);
            p.line_segment([c + vec2(3.8, 3.6), c + vec2(7.5, 0.0)], stroke);
        }
    }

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
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1160.0, 740.0))), events, ..Default::default() };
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
        robot.click("Share this PC");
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
        robot.click("H.264");
        robot.click("50 Mbps");
        robot.click("1920 x 1080");
        robot.click("Sound");
        let prefs = robot.saved(|s| s.prefs.clone());
        assert_eq!((prefs.codec, prefs.max_kbps, prefs.size, prefs.sound), (Some(Codec::H264), 50_000, Size::Fixed(1920, 1080), false));
        let kept: Saved = serde_json::from_str(&std::fs::read_to_string(robot.app.folder.join("account.json")).unwrap()).unwrap();
        assert_eq!(kept.prefs, prefs);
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
