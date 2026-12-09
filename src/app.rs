//! Desktop window: nearby peers, the allow prompt, the remote view, and the
//! sharing indicator that stays visible for the whole session.

use reach::geom::{map_pointer, place_image, Rect};
use reach::keys::{hid_from_egui, modifier_bits, modifier_hid};
use reach::proto::{KeyEvent, Pointer, StreamSettings, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, MAX_LONG_SIDE};
use reach::quality::StreamQuality;
use reach::service::{AppLaunch, Command, UiEvent};
use eframe::egui::{
    self, Align, Align2, Button, Color32, CornerRadius, FontId, Frame, Id, Key, Layout, Margin,
    Modal, RichText, Stroke, TextEdit, TextureHandle, TextureOptions, Vec2, ViewportBuilder,
    ViewportCommand, ViewportId,
};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct PeerCheck {
    name: String,
    fingerprint: String,
    known: bool,
}

enum Mode {
    Home,
    Connecting,
    Viewing { name: String },
    Sharing { name: String },
}

pub struct ReachApp {
    cmd: tokio::sync::mpsc::UnboundedSender<Command>,
    events: tokio::sync::mpsc::UnboundedReceiver<UiEvent>,
    frames: std::sync::Arc<reach::service::FrameSlot>,
    fingerprint: String,
    short_fingerprint: String,
    name_edit: String,
    mode: Mode,
    peers: Vec<reach::discover::PeerView>,
    incoming: Option<(String, String)>,
    status: String,
    error: Option<String>,
    peer_check: Option<PeerCheck>,
    port: Option<u16>,
    lan: Vec<String>,
    connect_text: String,
    texture: Option<TextureHandle>,
    remote_w: u32,
    remote_h: u32,
    buttons: u8,
    last_sent: Option<(i32, i32, u8, i32)>,
    mod_bits: u8,
    wheel_acc: f32,
    frames_seen: u64,
    bytes_seen: u64,
    stats_at: Instant,
    fps: f32,
    kbps: f32,
    stop_sent: bool,
    quality: StreamQuality,
    sent_stream: Option<StreamSettings>,
    want_nearest: bool,
    fullscreen: bool,
    enter_fullscreen: bool,
}

impl ReachApp {
    pub fn new(launch: AppLaunch) -> Self {
        Self {
            cmd: launch.cmd_tx,
            events: launch.event_rx,
            frames: launch.frames,
            fingerprint: launch.fingerprint,
            short_fingerprint: launch.short_fingerprint,
            name_edit: launch.name,
            mode: Mode::Home,
            peers: Vec::new(),
            incoming: None,
            status: "Starting".into(),
            error: None,
            peer_check: None,
            port: None,
            lan: Vec::new(),
            connect_text: String::new(),
            texture: None,
            remote_w: 0,
            remote_h: 0,
            buttons: 0,
            last_sent: None,
            mod_bits: 0,
            wheel_acc: 0.0,
            frames_seen: 0,
            bytes_seen: 0,
            stats_at: Instant::now(),
            fps: 0.0,
            kbps: 0.0,
            stop_sent: false,
            quality: StreamQuality::Match,
            sent_stream: None,
            want_nearest: true,
            fullscreen: false,
            enter_fullscreen: false,
        }
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, on: bool) {
        if self.fullscreen == on {
            return;
        }
        self.fullscreen = on;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(on));
        // Also clear window chrome so the remote surface can use the real
        // display edges on macOS, not a decorated "fullscreen" gap.
        ctx.send_viewport_cmd(ViewportCommand::Decorations(!on));
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.set_fullscreen(ctx, !self.fullscreen);
    }

    fn sync_fullscreen_from_viewport(&mut self, ctx: &egui::Context) {
        if let Some(os_fullscreen) = ctx.input(|input| input.viewport().fullscreen) {
            if os_fullscreen != self.fullscreen {
                self.fullscreen = os_fullscreen;
                ctx.send_viewport_cmd(ViewportCommand::Decorations(!os_fullscreen));
            }
        }
    }

    fn listening_status(&self) -> String {
        if let Some(addr) = self.lan.first() {
            format!("Listening at {addr}")
        } else if let Some(port) = self.port {
            format!("Listening on port {port}")
        } else {
            "Starting".into()
        }
    }

    fn send(&mut self, command: Command) {
        let _ = self.cmd.send(command);
    }

    fn request_stop(&mut self) {
        if self.stop_sent {
            return;
        }
        self.stop_sent = true;
        self.release_remote_buttons();
        self.send(Command::Stop);
    }

    fn release_remote_buttons(&mut self) {
        if self.buttons != 0 {
            if let Some((x, y, _, _)) = self.last_sent {
                self.send(Command::Pointer(Pointer {
                    x,
                    y,
                    buttons: 0,
                    wheel: 0,
                }));
            }
            self.buttons = 0;
        }
        self.sync_modifier_bits(0);
    }

    fn pump(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                UiEvent::Listening { port, addresses } => {
                    self.port = Some(port);
                    self.lan = addresses.iter().map(|addr| addr.to_string()).collect();
                    self.status = self.listening_status();
                }
                UiEvent::Status(text) => self.status = text,
                UiEvent::Peers(peers) => self.peers = peers,
                UiEvent::Incoming { name, fingerprint } => {
                    self.incoming = Some((name, fingerprint));
                }
                UiEvent::IncomingClosed => self.incoming = None,
                UiEvent::Authenticating { name, fingerprint, known } => {
                    self.peer_check = Some(PeerCheck { name, fingerprint, known });
                }
                UiEvent::Sharing { peer_name } => {
                    self.mode = Mode::Sharing { name: peer_name.clone() };
                    self.status = format!("Sharing with {peer_name}");
                    self.stop_sent = false;
                    self.error = None;
                }
                UiEvent::Viewing { peer_name, width, height } => {
                    self.mode = Mode::Viewing { name: peer_name.clone() };
                    self.remote_w = width;
                    self.remote_h = height;
                    self.status = format!("Viewing {peer_name}");
                    self.stop_sent = false;
                    self.error = None;
                    self.stats_at = Instant::now();
                    self.frames_seen = 0;
                    self.bytes_seen = 0;
                    // Home-screen layout underestimates the viewer surface.
                    // Force Match to re-request against the real viewer surface.
                    self.sent_stream = None;
                    self.enter_fullscreen = true;
                }
                UiEvent::SessionEnded { reason } => {
                    self.mode = Mode::Home;
                    self.incoming = None;
                    self.texture = None;
                    self.remote_w = 0;
                    self.remote_h = 0;
                    self.stop_sent = false;
                    self.mod_bits = 0;
                    self.buttons = 0;
                    self.peer_check = None;
                    *reach::lock(&self.frames.latest) = None;
                    if reason != "disconnected" {
                        self.status = reason;
                    } else if self.port.is_some() {
                        self.status = self.listening_status();
                    }
                }
                UiEvent::Error(text) => {
                    self.error = Some(text);
                    self.peer_check = None;
                    if matches!(self.mode, Mode::Connecting) {
                        self.mode = Mode::Home;
                    }
                    if self.port.is_some() {
                        self.status = self.listening_status();
                    }
                }
            }
        }
    }

    fn take_frame(&mut self, ctx: &egui::Context) {
        let decoded = reach::lock(&self.frames.latest).take();
        let Some(frame) = decoded else {
            return;
        };
        if frame.rgba.len() < frame.width as usize * frame.height as usize * 4 {
            return;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &frame.rgba,
        );
        let options = TextureOptions::NEAREST;
        if let Some(texture) = &mut self.texture {
            texture.set(image, options);
        } else {
            self.texture = Some(ctx.load_texture("remote", image, options));
        }
        self.remote_w = frame.width;
        self.remote_h = frame.height;
        self.frames_seen += 1;
        self.bytes_seen += frame.byte_len as u64;
        let elapsed = self.stats_at.elapsed().as_secs_f32();
        if elapsed >= 0.5 {
            self.fps = self.frames_seen as f32 / elapsed;
            self.kbps = (self.bytes_seen as f32 * 8.0 / 1000.0) / elapsed;
            self.frames_seen = 0;
            self.bytes_seen = 0;
            self.stats_at = Instant::now();
        }
    }

    fn sync_modifier_bits(&mut self, bits: u8) {
        for bit in [1u8, 2, 4, 8] {
            let now = bits & bit != 0;
            let was = self.mod_bits & bit != 0;
            if now != was {
                if let Some(hid) = modifier_hid(bit) {
                    self.send(Command::Key(KeyEvent {
                        hid,
                        down: now,
                        modifiers: bits,
                    }));
                }
            }
        }
        self.mod_bits = bits;
    }

    fn capture_keys(&mut self, ctx: &egui::Context) {
        if !matches!(self.mode, Mode::Viewing { .. }) || ctx.wants_keyboard_input() {
            return;
        }
        let mods = ctx.input(|input| input.modifiers);
        self.sync_modifier_bits(modifier_bits(mods));
        let mut keys = Vec::new();
        ctx.input_mut(|input| {
            input.events.retain(|event| match event {
                egui::Event::Key {
                    key,
                    physical_key,
                    pressed,
                    repeat,
                    modifiers,
                    ..
                } => {
                    if !repeat {
                        keys.push((*physical_key, *key, *pressed, *modifiers));
                    }
                    false
                }
                egui::Event::Text(_) => false,
                _ => true,
            });
        });
        for (physical, key, pressed, modifiers) in keys {
            let key = physical.unwrap_or(key);
            if let Some(hid) = hid_from_egui(key) {
                self.send(Command::Key(KeyEvent {
                    hid,
                    down: pressed,
                    modifiers: modifier_bits(modifiers),
                }));
            }
        }
    }

    fn send_pointer(&mut self, x: i32, y: i32, buttons: u8, wheel: i32) {
        let changed = self
            .last_sent
            .map(|(px, py, pb, pw)| px != x || py != y || pb != buttons || pw != wheel || wheel != 0)
            .unwrap_or(true);
        if !changed {
            return;
        }
        self.last_sent = Some((x, y, buttons, wheel));
        self.buttons = buttons;
        self.send(Command::Pointer(Pointer { x, y, buttons, wheel }));
    }
}

impl eframe::App for ReachApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        apply_style(ctx);
        self.pump();
        self.sync_fullscreen_from_viewport(ctx);
        let viewing_name = match &self.mode {
            Mode::Viewing { name } => Some(name.clone()),
            _ => None,
        };
        let viewing = viewing_name.is_some();
        let sharing_name = match &self.mode {
            Mode::Sharing { name } => Some(name.clone()),
            _ => None,
        };
        let indicator_name = sharing_name.clone();
        let bar_stop = matches!(self.mode, Mode::Sharing { .. });
        let bar_disconnect = matches!(self.mode, Mode::Viewing { .. } | Mode::Connecting);
        if !viewing {
            self.enter_fullscreen = false;
            self.set_fullscreen(ctx, false);
        } else if self.enter_fullscreen {
            self.enter_fullscreen = false;
            self.set_fullscreen(ctx, true);
        }
        let toggle_fullscreen = ctx.input(|input| {
            input.key_pressed(Key::F11)
                || (input.modifiers.mac_cmd && input.modifiers.ctrl && input.key_pressed(Key::F))
        });
        let escape_fullscreen =
            self.fullscreen && ctx.input(|input| input.key_pressed(Key::Escape));
        if toggle_fullscreen {
            self.toggle_fullscreen(ctx);
        } else if escape_fullscreen {
            self.set_fullscreen(ctx, false);
        }
        if viewing {
            self.take_frame(ctx);
            self.capture_keys(ctx);
        }
        let hide_chrome = viewing && self.fullscreen;
        if !hide_chrome {
            let bar = Frame::new()
                .fill(colors().card)
                .inner_margin(Margin::symmetric(20, 12))
                .stroke(Stroke::new(1.0_f32, colors().line));
            egui::TopBottomPanel::top("status").frame(bar).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Reach").strong().size(18.0).color(colors().ink));
                    let status = viewing_name
                        .as_ref()
                        .map(|name| format!("Viewing {name}"))
                        .unwrap_or_else(|| self.status.clone());
                    ui.label(RichText::new(status).color(colors().muted));
                    if viewing {
                        if self.remote_w > 0 && self.remote_h > 0 {
                            ui.label(
                                RichText::new(format!("{}×{}", self.remote_w, self.remote_h))
                                    .color(colors().muted),
                            );
                        }
                        ui.label(
                            RichText::new(format!("{:.0} fps", self.fps)).color(colors().muted),
                        );
                        ui.label(
                            RichText::new(format!("{:.0} kbps", self.kbps)).color(colors().muted),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if bar_stop && danger_button(ui, "Stop").clicked() {
                            self.request_stop();
                        } else if bar_disconnect && quiet_button(ui, "Disconnect").clicked() {
                            self.request_stop();
                        }
                        if viewing {
                            let label = if self.fullscreen {
                                "Exit Full Screen"
                            } else {
                                "Full Screen"
                            };
                            if quiet_button(ui, label).clicked() {
                                self.toggle_fullscreen(ui.ctx());
                            }
                            self.quality_combo(ui);
                        }
                    });
                });
            });
        }
        let canvas = if viewing { colors().stage } else { colors().bg };
        let pad = if viewing { 0 } else { 20 };
        egui::CentralPanel::default()
            .frame(Frame::new().fill(canvas).inner_margin(Margin::same(pad)))
            .show(ctx, |ui| {
                if viewing {
                    self.paint_remote(ui, ctx);
                } else if let Some(name) = sharing_name {
                    self.sharing(ui, name);
                } else {
                    self.home(ui);
                }
            });
        if let Some((name, fingerprint)) = self.incoming.clone() {
            self.incoming_modal(ctx, &name, &fingerprint);
        }
        if let Some(name) = indicator_name {
            let mut stop = false;
            ctx.show_viewport_immediate(
                ViewportId::from_hash_of("reach-sharing"),
                ViewportBuilder::default()
                    .with_title("Reach is sharing your screen")
                    .with_inner_size([400.0, 78.0])
                    .with_always_on_top()
                    .with_resizable(false)
                    .with_position([24.0, 24.0]),
                |ctx, _class| {
                    apply_style(ctx);
                    if ctx.input(|input| input.viewport().close_requested()) {
                        stop = true;
                    }
                    egui::CentralPanel::default()
                        .frame(
                            Frame::new()
                                .fill(colors().card)
                                .inner_margin(Margin::symmetric(14, 12)),
                        )
                        .show(ctx, |ui| {
                            ui.horizontal(|ui| {
                                let (dot, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), egui::Sense::hover());
                                ui.painter().circle_filled(dot.center(), 4.0, colors().danger);
                                ui.add_space(4.0);
                                ui.vertical(|ui| {
                                    ui.set_width(ui.available_width() - 88.0);
                                    ui.label(RichText::new("Reach is sharing your screen").strong().color(colors().ink));
                                    ui.label(RichText::new(format!("with {name}")).small().color(colors().muted));
                                });
                                if danger_button(ui, "Stop").clicked() {
                                    stop = true;
                                }
                            });
                        });
                },
            );
            if stop {
                self.request_stop();
            }
        }
        self.push_stream(ctx, false);
        let interval = if viewing { 16 } else { 200 };
        ctx.request_repaint_after(Duration::from_millis(interval));
    }
}

impl ReachApp {
    fn home(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            let width = ui.available_width().min(680.0);
            let pad = ((ui.available_width() - width) * 0.5).max(0.0);
            ui.horizontal(|ui| {
                ui.add_space(pad);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    self.home_column(ui);
                });
            });
        });
    }

    fn home_column(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        if let Some(error) = self.error.clone() {
            banner(ui, colors().danger_bg, colors().danger, &error);
            ui.add_space(12.0);
        }
        if matches!(self.mode, Mode::Connecting) {
            self.connecting_card(ui);
            ui.add_space(12.0);
        }

        section_label(ui, "This computer");
        card(ui, |ui| {
            ui.label(RichText::new("Name").small().color(colors().muted));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let edit_width = (ui.available_width() - 84.0).max(120.0);
                ui.add(
                    TextEdit::singleline(&mut self.name_edit)
                        .desired_width(edit_width)
                        .hint_text("Name shown to other computers"),
                );
                if quiet_button(ui, "Save").clicked() {
                    self.send(Command::SetName(self.name_edit.clone()));
                    self.status = format!("Name saved as {}", self.name_edit);
                }
            });
            ui.add_space(12.0);
            ui.label(RichText::new("On this network").small().color(colors().muted));
            if self.lan.is_empty() {
                ui.label(RichText::new("Waiting for an address").color(colors().ink));
            } else {
                for addr in &self.lan {
                    ui.label(RichText::new(addr).strong().color(colors().ink));
                }
            }
            ui.label(
                RichText::new("Use this address if the other computer does not list this one under Nearby.")
                    .small()
                    .color(colors().muted),
            );
            ui.add_space(12.0);
            ui.label(RichText::new("Fingerprint").small().color(colors().muted));
            ui.label(RichText::new(&self.short_fingerprint).size(20.0).strong().color(colors().ink));
            ui.add(
                egui::Label::new(RichText::new(&self.fingerprint).small().monospace().color(colors().muted)).wrap(),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new("No password. The first time someone connects, this computer must choose Allow after comparing fingerprints. Reach then remembers that certificate.")
                    .small()
                    .color(colors().muted),
            );
        });

        ui.add_space(18.0);
        section_label(ui, "Stream");
        card(ui, |ui| {
            ui.label(
                RichText::new("Quality applies to the next connection and to a session already open. Match window makes the host encode to this window’s size so it fills edge to edge.")
                    .small()
                    .color(colors().muted),
            );
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                for quality in StreamQuality::ALL {
                    let selected = self.quality == quality;
                    if quality_choice(ui, quality.label(), selected).clicked() {
                        self.quality = quality;
                        self.push_stream(ui.ctx(), true);
                    }
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new(self.quality.detail()).small().color(colors().muted));
        });

        ui.add_space(18.0);
        section_label(ui, "Nearby");
        card(ui, |ui| {
            if self.peers.is_empty() {
                ui.label(RichText::new("No other Reach computers on this network yet.").color(colors().muted));
                ui.label(
                    RichText::new("Leave Reach open on the other machine, or connect by address below.")
                        .small()
                        .color(colors().muted),
                );
            }
            let mut connect = None;
            for (index, peer) in self.peers.iter().enumerate() {
                if index > 0 {
                    ui.add_space(8.0);
                }
                let row = Frame::new()
                    .fill(colors().well)
                    .corner_radius(8)
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width((ui.available_width() - 110.0).max(80.0));
                                ui.label(RichText::new(&peer.name).strong().color(colors().ink));
                                ui.label(RichText::new(peer.addr.to_string()).small().color(colors().muted));
                            });
                            primary_button(ui, "Connect").clicked()
                        })
                        .inner
                    })
                    .inner;
                if row {
                    connect = Some(peer.clone());
                }
            }
                if let Some(peer) = connect {
                    self.mode = Mode::Connecting;
                    self.error = None;
                    self.peer_check = None;
                    self.push_stream(ui.ctx(), true);
                    self.send(Command::Connect(peer));
                }
        });

        ui.add_space(18.0);
        section_label(ui, "Direct connection");
        card(ui, |ui| {
            ui.label(
                RichText::new("Use an address when the other computer does not appear above.")
                    .small()
                    .color(colors().muted),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let edit_width = (ui.available_width() - 108.0).max(160.0);
                ui.add(
                    TextEdit::singleline(&mut self.connect_text)
                        .desired_width(edit_width)
                        .hint_text("192.168.1.20:51900"),
                );
                if primary_button(ui, "Connect").clicked() {
                    if let Some(addr) = parse_addr(&self.connect_text) {
                        self.mode = Mode::Connecting;
                        self.error = None;
                        self.peer_check = None;
                        self.push_stream(ui.ctx(), true);
                        self.send(Command::ConnectAddr {
                            addr,
                            name: addr.to_string(),
                        });
                    } else {
                        self.error = Some("Enter an address like 192.168.1.20:51900".into());
                    }
                }
            });
        });
        ui.add_space(12.0);
    }

    fn connecting_card(&mut self, ui: &mut egui::Ui) {
        let check = self.peer_check.clone();
        card(ui, |ui| {
            let p = Palette::get(&ui.ctx());
            match check {
                Some(check) => {
                    let title = if check.known {
                        format!("{} is a remembered computer", check.name)
                    } else {
                        format!("New computer: {}", check.name)
                    };
                    ui.label(RichText::new(title).strong().color(p.ink));
                    ui.add_space(4.0);
                    let detail = if check.known {
                        "The encrypted connection presented the certificate Reach already trusts. The other computer still has to be available."
                    } else {
                        "Compare this fingerprint with the one on the other Reach window. They must choose Allow. There is no password."
                    };
                    ui.label(RichText::new(detail).small().color(p.muted));
                    ui.add_space(10.0);
                    Frame::new()
                        .fill(p.well)
                        .corner_radius(8)
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.label(RichText::new("Their certificate").small().color(p.muted));
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&check.fingerprint).monospace().color(p.ink),
                                )
                                .wrap(),
                            );
                        });
                }
                None => {
                    ui.label(RichText::new("Opening an encrypted connection").strong().color(p.ink));
                    ui.label(
                        RichText::new("Reach is checking the other computer's certificate.")
                            .small()
                            .color(p.muted),
                    );
                }
            }
        });
    }

    fn sharing(&mut self, ui: &mut egui::Ui, name: String) {
        let width = ui.available_width().min(520.0);
        let pad = ((ui.available_width() - width) * 0.5).max(0.0);
        ui.add_space(28.0);
        ui.horizontal(|ui| {
            ui.add_space(pad);
            ui.vertical(|ui| {
                ui.set_width(width);
                card(ui, |ui| {
                    ui.label(RichText::new("Reach is sharing your screen").size(22.0).strong().color(colors().ink));
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("with {name}")).color(colors().muted));
                    ui.add_space(8.0);
                    ui.label(RichText::new("This notice stays visible until you stop sharing.").small().color(colors().muted));
                    ui.add_space(14.0);
                    if danger_button(ui, "Stop sharing").clicked() {
                        self.request_stop();
                    }
                });
            });
        });
    }

    fn incoming_modal(&mut self, ctx: &egui::Context, name: &str, fingerprint: &str) {
        Modal::new(Id::new("incoming"))
            .backdrop_color(Color32::from_black_alpha(80))
            .frame(
                Frame::new()
                    .fill(colors().card)
                    .stroke(Stroke::new(1.0_f32, colors().line))
                    .corner_radius(14)
                    .inner_margin(Margin::same(22))
                    .shadow(egui::Shadow {
                        offset: [0, 12],
                        blur: 28,
                        spread: 0,
                        color: Color32::from_black_alpha(28),
                    }),
            )
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.label(RichText::new("Allow this computer?").size(20.0).strong().color(colors().ink));
                ui.add_space(6.0);
                ui.label(RichText::new(name).size(16.0).color(colors().ink));
                ui.label(
                    RichText::new("They will see this screen and control the mouse and keyboard.")
                        .color(colors().muted),
                );
                ui.label(
                    RichText::new("Allow only if this fingerprint matches the one on their Reach window.")
                        .small()
                        .color(colors().muted),
                );
                ui.add_space(12.0);
                Frame::new()
                    .fill(colors().well)
                    .corner_radius(8)
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.label(RichText::new("Fingerprint").small().color(colors().muted));
                        ui.label(RichText::new(fingerprint).monospace().color(colors().ink));
                    });
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    if quiet_button(ui, "Deny").clicked() {
                        self.send(Command::Deny);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if primary_button(ui, "Allow").clicked() {
                            self.send(Command::Allow);
                        }
                    });
                });
            });
    }

    fn surface_pixels(&self, ctx: &egui::Context) -> (u32, u32) {
        let ppp = ctx.pixels_per_point().max(1.0);
        // Prefer the live viewer surface. Full screen uses the display; a normal
        // session uses the window so the host can cover-scale into it exactly.
        let rect = if self.fullscreen {
            ctx.input(|input| input.screen_rect())
        } else {
            ctx.input(|input| input.viewport().inner_rect.unwrap_or_else(|| input.screen_rect()))
        };
        let width = (rect.width() * ppp).round();
        let height = (rect.height() * ppp).round();
        (
            (width as u32).clamp(16, MAX_LONG_SIDE),
            (height as u32).clamp(16, MAX_LONG_SIDE),
        )
    }

    fn push_stream(&mut self, ctx: &egui::Context, force: bool) {
        let (width, height) = self.surface_pixels(ctx);
        let settings = self.quality.settings(width, height);
        if !force {
            if let Some(sent) = self.sent_stream {
                if sent == settings {
                    return;
                }
                // Match tracks the window. Ignore small resizes so a drag does
                // not restart capture on every pixel.
                if self.quality == StreamQuality::Match
                    && sent.max_width.abs_diff(settings.max_width) < 64
                    && sent.max_height.abs_diff(settings.max_height) < 64
                {
                    return;
                }
            }
        }
        self.sent_stream = Some(settings);
        self.send(Command::SetStream(settings));
    }

    fn quality_combo(&mut self, ui: &mut egui::Ui) {
        let mut next = self.quality;
        egui::ComboBox::from_id_salt("stream-quality")
            .selected_text(self.quality.label())
            .width(108.0)
            .show_ui(ui, |ui| {
                for quality in StreamQuality::ALL {
                    ui.selectable_value(&mut next, quality, quality.label());
                }
            });
        if next != self.quality {
            self.quality = next;
            self.push_stream(ui.ctx(), true);
        }
    }

    fn paint_remote(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Match-window streams are encoded to this surface, so draw edge to edge.
        let bounds = if self.fullscreen {
            let screen = ctx.input(|input| input.screen_rect());
            egui::Rect::from_min_size(screen.min, screen.size())
        } else {
            ui.available_rect_before_wrap()
        };
        let area = Rect {
            x: bounds.left(),
            y: bounds.top(),
            w: bounds.width(),
            h: bounds.height(),
        };
        let dest = if self.remote_w > 0 && self.remote_h > 0 {
            let placed = place_image(area, self.remote_w as f32, self.remote_h as f32);
            self.want_nearest = placed.nearest;
            egui::Rect::from_min_size(
                egui::pos2(placed.rect.x, placed.rect.y),
                egui::vec2(placed.rect.w, placed.rect.h),
            )
        } else {
            self.want_nearest = true;
            bounds
        };
        if let Some(texture) = &self.texture {
            ui.painter().image(
                texture.id(),
                dest,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            ui.painter().text(
                bounds.center(),
                Align2::CENTER_CENTER,
                "Waiting for the first frame",
                FontId::proportional(15.0),
                Color32::from_rgb(176, 180, 188),
            );
        }
        let response = ui.interact(dest, egui::Id::new("remote-surface"), egui::Sense::click_and_drag());
        let pointer = ctx.input(|input| input.pointer.clone());
        let scroll = ctx.input(|input| input.smooth_scroll_delta.y);
        self.wheel_acc += scroll;
        let mut wheel = 0;
        let notches = (self.wheel_acc / 40.0) as i32;
        if notches != 0 {
            self.wheel_acc -= notches as f32 * 40.0;
            wheel = notches * 120;
        }
        let over = response.hover_pos().filter(|pos| dest.contains(*pos));
        if let Some(pos) = over {
            if let Some((x, y)) = map_pointer(
                pos.x,
                pos.y,
                Rect {
                    x: dest.left(),
                    y: dest.top(),
                    w: dest.width(),
                    h: dest.height(),
                },
                self.remote_w,
                self.remote_h,
            ) {
                let mut buttons = 0u8;
                if pointer.button_down(egui::PointerButton::Primary) {
                    buttons |= BTN_LEFT;
                }
                if pointer.button_down(egui::PointerButton::Secondary) {
                    buttons |= BTN_RIGHT;
                }
                if pointer.button_down(egui::PointerButton::Middle) {
                    buttons |= BTN_MIDDLE;
                }
                self.send_pointer(x, y, buttons, wheel);
                return;
            }
        }
        if self.buttons != 0 {
            if let Some((x, y, _, _)) = self.last_sent {
                self.send_pointer(x, y, 0, 0);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    bg: Color32,
    card: Color32,
    ink: Color32,
    muted: Color32,
    line: Color32,
    well: Color32,
    accent: Color32,
    danger: Color32,
    danger_bg: Color32,
    stage: Color32,
    hover: Color32,
    pressed: Color32,
}

impl Palette {
    fn light() -> Self {
        Self {
            bg: Color32::from_rgb(244, 245, 247),
            card: Color32::from_rgb(255, 255, 255),
            ink: Color32::from_rgb(24, 26, 31),
            muted: Color32::from_rgb(108, 114, 128),
            line: Color32::from_rgb(226, 228, 234),
            well: Color32::from_rgb(246, 247, 249),
            accent: Color32::from_rgb(32, 78, 168),
            danger: Color32::from_rgb(168, 48, 40),
            danger_bg: Color32::from_rgb(252, 236, 234),
            stage: Color32::from_rgb(22, 24, 28),
            hover: Color32::from_rgb(248, 249, 251),
            pressed: Color32::from_rgb(236, 238, 242),
        }
    }

    fn dark() -> Self {
        Self {
            bg: Color32::from_rgb(24, 26, 31),
            card: Color32::from_rgb(36, 38, 44),
            ink: Color32::from_rgb(236, 237, 240),
            muted: Color32::from_rgb(164, 170, 182),
            line: Color32::from_rgb(58, 62, 72),
            well: Color32::from_rgb(28, 30, 36),
            accent: Color32::from_rgb(96, 146, 224),
            danger: Color32::from_rgb(224, 112, 104),
            danger_bg: Color32::from_rgb(68, 36, 36),
            stage: Color32::from_rgb(12, 13, 16),
            hover: Color32::from_rgb(48, 51, 60),
            pressed: Color32::from_rgb(42, 45, 52),
        }
    }

    fn get(ctx: &egui::Context) -> Self {
        match ctx.theme() {
            egui::Theme::Dark => Self::dark(),
            egui::Theme::Light => Self::light(),
        }
    }
}

fn colors() -> Palette {
    PALETTE.with(|cell| cell.get())
}

std::thread_local! {
    static PALETTE: std::cell::Cell<Palette> = std::cell::Cell::new(Palette::light());
}

fn apply_style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::System);
    PALETTE.with(|cell| cell.set(Palette::get(ctx)));
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(14.0, 7.0);
        style.spacing.window_margin = Margin::same(12);
        style.spacing.interact_size = Vec2::new(40.0, 32.0);
        style.text_styles.insert(egui::TextStyle::Heading, FontId::proportional(22.0));
        style.text_styles.insert(egui::TextStyle::Body, FontId::proportional(14.5));
        style.text_styles.insert(egui::TextStyle::Button, FontId::proportional(14.0));
        style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(12.0));
        style.text_styles.insert(egui::TextStyle::Monospace, FontId::monospace(12.5));
    });
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        let palette = match theme {
            egui::Theme::Dark => Palette::dark(),
            egui::Theme::Light => Palette::light(),
        };
        ctx.style_mut_of(theme, |style| style.visuals = visuals_for(&palette, theme));
    }
}

fn visuals_for(p: &Palette, theme: egui::Theme) -> egui::Visuals {
    let mut visuals = match theme {
        egui::Theme::Dark => egui::Visuals::dark(),
        egui::Theme::Light => egui::Visuals::light(),
    };
    visuals.override_text_color = Some(p.ink);
    visuals.panel_fill = p.bg;
    visuals.window_fill = p.card;
    visuals.extreme_bg_color = p.well;
    visuals.faint_bg_color = p.well;
    visuals.code_bg_color = p.well;
    visuals.window_stroke = Stroke::new(1.0_f32, p.line);
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.selection.bg_fill = p.accent;
    visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);
    visuals.error_fg_color = p.danger;
    let radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.ink);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.line);
    visuals.widgets.noninteractive.corner_radius = radius;
    visuals.widgets.inactive.weak_bg_fill = p.card;
    visuals.widgets.inactive.bg_fill = p.well;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.line);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, p.ink);
    visuals.widgets.inactive.corner_radius = radius;
    visuals.widgets.inactive.expansion = 0.0;
    visuals.widgets.hovered.weak_bg_fill = p.hover;
    visuals.widgets.hovered.bg_fill = p.hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.line);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, p.ink);
    visuals.widgets.hovered.corner_radius = radius;
    visuals.widgets.hovered.expansion = 0.0;
    visuals.widgets.active.weak_bg_fill = p.pressed;
    visuals.widgets.active.bg_fill = p.pressed;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, p.line);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, p.ink);
    visuals.widgets.active.corner_radius = radius;
    visuals.widgets.active.expansion = 0.0;
    visuals.widgets.open.corner_radius = radius;
    visuals
}

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width();
    Frame::new()
        .fill(colors().card)
        .stroke(Stroke::new(1.0_f32, colors().line))
        .corner_radius(12)
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_min_width((width - 34.0).max(0.0));
            add(ui);
        });
}

fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().strong().color(colors().muted));
    ui.add_space(6.0);
}

fn banner(ui: &mut egui::Ui, fill: Color32, ink: Color32, text: &str) {
    Frame::new()
        .fill(fill)
        .corner_radius(8)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(ink));
        });
}

fn primary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        Button::new(RichText::new(label).color(Color32::WHITE).strong())
            .fill(colors().accent)
            .stroke(Stroke::NONE)
            .corner_radius(8)
            .min_size(Vec2::new(96.0, 32.0)),
    )
}

fn quality_choice(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    if selected {
        ui.add(
            Button::new(RichText::new(label).color(Color32::WHITE).strong())
                .fill(colors().accent)
                .stroke(Stroke::NONE)
                .corner_radius(8)
                .min_size(Vec2::new(88.0, 32.0)),
        )
    } else {
        ui.add(
            Button::new(RichText::new(label).color(colors().ink))
                .fill(colors().card)
                .stroke(Stroke::new(1.0_f32, colors().line))
                .corner_radius(8)
                .min_size(Vec2::new(88.0, 32.0)),
        )
    }
}

fn quiet_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        Button::new(RichText::new(label).color(colors().ink))
            .fill(colors().card)
            .stroke(Stroke::new(1.0_f32, colors().line))
            .corner_radius(8)
            .min_size(Vec2::new(72.0, 32.0)),
    )
}

fn danger_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        Button::new(RichText::new(label).color(Color32::WHITE).strong())
            .fill(colors().danger)
            .stroke(Stroke::NONE)
            .corner_radius(8)
            .min_size(Vec2::new(72.0, 32.0)),
    )
}

fn parse_addr(text: &str) -> Option<std::net::SocketAddr> {
    let text = text.trim();
    if let Ok(addr) = text.parse() {
        return Some(addr);
    }
    let (host, port) = text.rsplit_once(':')?;
    let port = port.parse().ok()?;
    let ip = host.parse().ok()?;
    Some(std::net::SocketAddr::new(ip, port))
}
