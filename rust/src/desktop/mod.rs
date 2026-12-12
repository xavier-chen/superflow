mod advanced;
mod engine;
mod install;
mod media;
mod preferences;
#[cfg(target_os = "linux")]
mod recovery;
mod tray;

use crate::{
    config::{Audio, AudioCodec, Mode, Profile, Screen},
    settings,
};
use anyhow::{Context, Result, anyhow, bail};
use eframe::egui::{
    self, Align, Color32, Context as UiContext, CornerRadius, FontData, FontFamily, Frame, Layout,
    Margin, RichText, Sense, Stroke, Vec2,
};
use engine::Engine;
use preferences::{Language, Legacy};
use std::{
    env,
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};
use tray::{Action, Tray};

const BACKGROUND: Color32 = Color32::from_rgb(245, 246, 243);
const PAPER: Color32 = Color32::WHITE;
const INK: Color32 = Color32::from_rgb(26, 41, 45);
const SECONDARY: Color32 = Color32::from_rgb(91, 109, 111);
const BORDER: Color32 = Color32::from_rgb(221, 229, 224);
const ACCENT: Color32 = Color32::from_rgb(34, 93, 91);
const LIVE: Color32 = Color32::from_rgb(41, 124, 100);

pub fn cli() -> Result<bool> {
    if install::cli()? {
        return Ok(true);
    }
    let mut args = env::args_os().skip(1);
    match args.next() {
        Some(command) if command != "ui" => return Ok(false),
        _ => {}
    }
    let mut path = None;
    let mut background = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") => {
                path = Some(PathBuf::from(args.next().context("missing profile path")?))
            }
            Some("--background") => background = true,
            _ => bail!("unknown SuperFlow UI option"),
        }
    }
    let path = path.map_or_else(settings::default_path, Ok)?;
    let lock_path = path.with_extension("desktop.lock");
    if let Some(parent) = lock_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        let mut directory = fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            directory.mode(0o700);
        }
        directory.create(parent)?;
    }
    let desktop_lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    match desktop_lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            #[cfg(target_os = "linux")]
            if recovery::Recovery::request(&path) {
                return Ok(true);
            }
            bail!("SuperFlow is already running. Open it from the tray.");
        }
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    let profile = match settings::load_compatible(&path) {
        Ok(profile) => Some(profile),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            None
        }
        Err(error) => return Err(error),
    };
    let icon = egui::IconData {
        rgba: tray::icon()?,
        width: 32,
        height: 32,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("io.github.xavier-chen.superflow")
            .with_inner_size([800.0, 550.0])
            .with_min_inner_size([680.0, 510.0])
            .with_icon(icon),
        renderer: eframe::Renderer::Glow,
        event_loop_builder: event_loop_options(),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "SuperFlow",
        options,
        Box::new(move |created| {
            Ok(Box::new(Desktop::new(
                path,
                profile,
                background,
                &created.egui_ctx,
            )))
        }),
    )
    .map_err(|error| anyhow!("{error}"))?;
    drop(desktop_lock);
    Ok(true)
}

fn event_loop_options() -> Option<eframe::EventLoopBuilderHook> {
    #[cfg(target_os = "macos")]
    return Some(Box::new(|builder| {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }));
    #[cfg(not(target_os = "macos"))]
    None
}

#[derive(serde::Deserialize)]
struct AudioDevice {
    kind: String,
    id: String,
    name: String,
}

#[derive(Clone, Copy)]
enum AudioPreset {
    Listen,
    Share,
    Off,
}

impl AudioPreset {
    fn apply(self, audio: &mut Audio) {
        match self {
            Self::Listen => {
                audio.send_system.clear();
                audio.play_system = vec!["@self".into(), "audio-play".into()];
            }
            Self::Share => {
                audio.send_system =
                    vec!["@self".into(), "audio-capture".into(), "--loopback".into()];
                audio.play_system.clear();
            }
            Self::Off => {
                audio.send_system.clear();
                audio.play_system.clear();
                audio.send_microphone.clear();
                audio.play_microphone.clear();
            }
        }
        audio.codec = AudioCodec::Auto;
    }
}

struct GainEditor {
    peer: String,
    gain: f64,
    before_mute: f64,
}

#[derive(PartialEq, Eq)]
enum Page {
    Workspace,
    Audio,
    Settings,
}

struct Desktop {
    path: PathBuf,
    profile: Option<Profile>,
    engine: Option<Engine>,
    tray: Option<Tray>,
    tray_events: Receiver<Action>,
    tray_ready: bool,
    #[cfg(target_os = "linux")]
    recovery: recovery::Recovery,
    hidden: bool,
    background: bool,
    quitting: bool,
    chinese: bool,
    language: Language,
    page: Page,
    join: bool,
    name: String,
    invitation: String,
    manual_server: String,
    invite: bool,
    status: Option<(bool, String)>,
    layout: Option<Vec<Screen>>,
    advanced: Option<advanced::Advanced>,
    media_picker: Option<media::Picker>,
    media_share: Option<media::Share>,
    audio_devices: Option<Vec<AudioDevice>>,
    audio_draft: Option<crate::config::Audio>,
    audio_advanced: bool,
    gain: Option<GainEditor>,
    resume: bool,
    close_to_tray: bool,
    refreshed_at: Instant,
}

impl Desktop {
    fn new(path: PathBuf, profile: Option<Profile>, background: bool, context: &UiContext) -> Self {
        let legacy = Legacy::for_profile(&path);
        let language = fs::read_to_string(path.with_extension("desktop-language"))
            .ok()
            .or(legacy.language)
            .map_or(Language::System, |code| Language::from_code(&code));
        let chinese = language.chinese();
        configure(context);
        let (send, tray_events) = mpsc::channel();
        let dispatch = {
            let context = context.clone();
            Arc::new(move |action| {
                let _ = send.send(action);
                context.request_repaint();
            })
        };
        let tray = Tray::start(dispatch, chinese).ok();
        let tray_ready = tray.is_some();
        let background = background && profile.is_some();
        let resume = saved_switch(&path, "desktop-resume", legacy.resume.unwrap_or(false));
        let close_to_tray =
            saved_switch(&path, "desktop-close", legacy.close_to_tray.unwrap_or(true));
        let mut app = Self {
            #[cfg(target_os = "linux")]
            recovery: recovery::Recovery::new(&path),
            path,
            profile,
            engine: None,
            tray,
            tray_events,
            tray_ready,
            hidden: false,
            background,
            quitting: false,
            chinese,
            language,
            page: Page::Workspace,
            join: false,
            name: String::new(),
            invitation: String::new(),
            manual_server: String::new(),
            invite: false,
            status: None,
            layout: None,
            advanced: None,
            media_picker: None,
            media_share: None,
            audio_devices: None,
            audio_draft: None,
            audio_advanced: false,
            gain: None,
            resume,
            close_to_tray,
            refreshed_at: Instant::now(),
        };
        if background || resume {
            app.toggle(context);
        }
        app
    }

    fn text(&self, en: &'static str, zh: &'static str) -> &'static str {
        if self.chinese { zh } else { en }
    }

    fn set_status(&mut self, result: Result<()>) {
        self.status = result.err().map(|error| (true, error.to_string()));
    }

    fn toggle(&mut self, context: &UiContext) {
        self.media_share = None;
        if self.engine.take().is_some() {
            return;
        }
        if self.profile.is_none() {
            self.page = Page::Workspace;
            return;
        }
        match Engine::start(&self.path, context.clone()) {
            Ok(engine) => {
                self.engine = Some(engine);
                self.status = None;
            }
            Err(error) => self.status = Some((true, error.to_string())),
        }
    }

    fn stop_screen(&mut self) {
        self.media_share = None;
        if let Some(engine) = &mut self.engine {
            let result = engine.stop_screen();
            self.set_status(result);
        }
    }

    fn reveal(&mut self, context: &UiContext) {
        self.hidden = false;
        #[cfg(target_os = "linux")]
        self.recovery.stop();
        context.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        context.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        context.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn hide(&mut self, context: &UiContext) -> bool {
        if !self.tray_ready {
            #[cfg(target_os = "linux")]
            if self.recovery.start().is_err() {
                return false;
            }
            #[cfg(not(target_os = "linux"))]
            return false;
        }
        self.hidden = true;
        context.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        true
    }

    fn invitation_window(&mut self, context: &UiContext) {
        if !self.invite {
            return;
        }
        let mut open = true;
        let mut copy = false;
        let mut placement = self
            .profile
            .as_ref()
            .is_some_and(|profile| profile.auto_layout);
        let hub = self
            .profile
            .as_ref()
            .is_some_and(|profile| profile.mode == Mode::Hub);
        egui::Window::new(self.text("Add device", "添加设备"))
            .collapsible(false).open(&mut open).show(context, |ui| {
                if !hub {
                    ui.label(self.text("Open SuperFlow on the device that created this workspace to copy its invitation.", "请在创建工作区的设备上打开 SuperFlow 并复制邀请。"));
                    return;
                }
                ui.label(self.text("Paste this invitation into SuperFlow on the device you want to add.", "在要添加的设备上打开 SuperFlow，并粘贴此邀请。"));
                ui.checkbox(&mut placement, self.text("Place new devices automatically", "自动安排新设备的位置"));
                copy = primary(ui, self.text("Copy invitation", "复制邀请")).clicked();
            });
        self.invite = open && !copy;
        if copy {
            if self
                .profile
                .as_ref()
                .is_some_and(|profile| profile.auto_layout != placement)
            {
                self.edit_profile(context, |profile| profile.auto_layout = placement);
            }
            if let Some(profile) = &self.profile {
                let result = settings::invitation_for(profile, Vec::new())
                    .map(|invitation| context.copy_text(invitation));
                match result {
                    Ok(()) => {
                        self.status =
                            Some((false, self.text("Invitation copied", "邀请已复制").into()))
                    }
                    Err(error) => self.set_status(Err(error)),
                }
            }
        }
    }

    fn create(&mut self, mode: Mode, context: &UiContext) {
        let result = (|| {
            let name = if self.name.trim().is_empty() {
                hostname::get()?
                    .to_string_lossy()
                    .trim_end_matches(".local")
                    .to_string()
            } else {
                self.name.trim().to_owned()
            };
            let mut profile = settings::new_profile(mode, name, settings::DEFAULT_LISTEN.into())?;
            profile.clipboard = true;
            profile.audio.codec = AudioCodec::Auto;
            #[cfg(target_os = "linux")]
            if env::var_os("WAYLAND_DISPLAY").is_some() {
                profile.input_devices = advanced::detect_devices();
                profile.input = !profile.input_devices.is_empty()
                    && profile
                        .input_devices
                        .iter()
                        .all(|path| fs::File::open(path).is_ok())
                    && OpenOptions::new().write(true).open("/dev/uinput").is_ok()
                    && env::var_os("DISPLAY").is_some();
            }
            if mode == Mode::Node {
                let server = self.manual_server.trim();
                settings::pair(
                    &mut profile,
                    self.invitation.trim(),
                    (!server.is_empty()).then(|| server.into()),
                )?;
            }
            settings::save_new(&self.path, &profile)?;
            self.profile = Some(profile);
            self.invitation.clear();
            fs::write(self.path.with_extension("desktop-resume"), b"enabled\n")?;
            self.resume = true;
            Ok(())
        })();
        self.set_status(result);
        if self.profile.is_some() {
            self.toggle(context);
        }
    }

    fn edit_profile(&mut self, context: &UiContext, edit: impl FnOnce(&mut Profile)) {
        let restart = self.engine.take().is_some();
        let result = (|| {
            let mut latest = Profile::load(&self.path)?;
            edit(&mut latest);
            settings::replace(&self.path, &latest)?;
            self.profile = Some(latest);
            Ok(())
        })();
        if restart {
            self.toggle(context);
        }
        self.set_status(result);
    }

    fn heading(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("SuperFlow").size(27.0).strong().color(INK));
            if self.profile.is_some() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (title, page) in [
                        (self.text("Settings", "设置"), Page::Settings),
                        (self.text("Audio", "声音"), Page::Audio),
                        (self.text("Devices", "设备"), Page::Workspace),
                    ] {
                        if ui.selectable_label(self.page == page, title).clicked() {
                            if page == Page::Audio && self.page != Page::Audio {
                                self.audio_draft =
                                    self.profile.as_ref().map(|profile| profile.audio.clone());
                            }
                            self.page = page;
                        }
                    }
                });
            }
        });
        ui.add_space(17.0);
    }

    fn setup(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.set_max_width(600.0);
            ui.heading(self.text("Set up your workspace", "创建工作区"));
            ui.add_space(8.0);
            ui.label(self.text(
                "Connect the computers you use together.",
                "连接需要一起使用的电脑。",
            ));
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.radio_value(
                    &mut self.join,
                    false,
                    if self.chinese {
                        "创建工作区"
                    } else {
                        "Create a workspace"
                    },
                );
                ui.radio_value(
                    &mut self.join,
                    true,
                    if self.chinese {
                        "通过邀请加入"
                    } else {
                        "Join with an invitation"
                    },
                );
            });
            ui.add_space(16.0);
            ui.label(self.text("Device name", "设备名称"));
            ui.add(
                egui::TextEdit::singleline(&mut self.name)
                    .hint_text(if self.chinese {
                        "自动使用本机名称"
                    } else {
                        "Uses your computer name by default"
                    })
                    .desired_width(f32::INFINITY),
            );
            if self.join {
                ui.add_space(10.0);
                ui.label(self.text("Invitation", "连接邀请"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.invitation)
                        .password(true)
                        .hint_text("superflow://connect/…")
                        .desired_width(f32::INFINITY),
                );
                if self.invitation.trim().starts_with("SF2-") {
                    ui.label(self.text("Host address and port", "主机地址及端口"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.manual_server)
                            .hint_text("192.168.1.10:42800")
                            .desired_width(f32::INFINITY),
                    );
                }
            }
            ui.add_space(17.0);
            let button = if self.join {
                self.text("Connect", "连接")
            } else {
                self.text("Start SuperFlow", "开始使用")
            };
            if primary(ui, button).clicked() {
                self.create(if self.join { Mode::Node } else { Mode::Hub }, ui.ctx());
            }
        });
    }

    fn workspace(&mut self, ui: &mut egui::Ui) {
        let Some(profile) = &self.profile else {
            self.setup(ui);
            return;
        };
        let online = self.engine.as_ref().map_or(0, |engine| engine.peers.len());
        let running = self.engine.is_some();
        let hub = profile.mode == Mode::Hub;
        let laptop = profile.name.clone();
        let traffic = self.engine.as_ref().map(|engine| {
            let (tx, rx) = engine.stats.values().fold((0.0, 0.0), |(tx, rx), peer| {
                (tx + peer.send_rate, rx + peer.receive_rate)
            });
            format!("↑ {}  ↓ {}", rate(tx), rate(rx))
        });
        card().show(ui, |ui| {
            ui.horizontal(|ui| {
                let color = if online != 0 { LIVE } else { SECONDARY };
                ui.label(RichText::new("●").color(color));
                ui.vertical(|ui| {
                    ui.label(RichText::new(&laptop).size(18.0).strong().color(INK));
                    ui.label(
                        RichText::new(if running {
                            if self.chinese {
                                format!("{online} 台设备在线")
                            } else {
                                format!("{online} devices online")
                            }
                        } else {
                            self.text("Sharing paused", "共享已暂停").to_owned()
                        })
                        .color(SECONDARY),
                    );
                    if let Some(traffic) = &traffic
                        && online > 0
                    {
                        ui.label(RichText::new(traffic).size(12.0).color(SECONDARY));
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if running {
                        self.text("Pause sharing", "暂停共享")
                    } else {
                        self.text("Start sharing", "开始共享")
                    };
                    if primary(ui, label).clicked() {
                        self.toggle(ui.ctx());
                    }
                    if hub && ui.button(self.text("Add device", "添加设备")).clicked() {
                        self.invite = true;
                    }
                });
            });
        });
        ui.add_space(14.0);
        card().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(self.text("Screen layout", "设备布局"))
                        .size(17.0)
                        .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(self.text("Adjust", "调整布局")).clicked() {
                        self.layout = self.profile.as_ref().map(|profile| profile.screens.clone());
                    }
                    if let Some(peer) = self.engine.as_ref().and_then(|engine| engine.peers.first())
                    {
                        if ui.button(self.text("Remote windows", "远端窗口")).clicked() {
                            self.media_picker = Some(media::Picker::new(peer.clone(), false));
                        }
                        if self.media_share.is_some() {
                            if ui
                                .button(self.text("Stop screen share", "停止画面共享"))
                                .clicked()
                            {
                                self.media_share = None;
                            }
                        } else if cfg!(any(target_os = "linux", target_os = "macos"))
                            && ui.button(self.text("Share screen", "共享画面")).clicked()
                        {
                            self.media_picker = Some(media::Picker::new(peer.clone(), true));
                        }
                    }
                });
            });
            ui.add_space(10.0);
            if let Some(profile) = &self.profile
                && let Some(peer) = self.board(ui, profile)
                && let Some(engine) = &mut self.engine
            {
                let result = engine.focus(&peer);
                self.set_status(result);
            }
        });
    }

    fn board(&self, ui: &mut egui::Ui, profile: &Profile) -> Option<String> {
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 174.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), BACKGROUND);
        let first = profile.screens.first()?;
        let (mut left, mut right, mut top, mut bottom) = (first.x, first.x, first.y, first.y);
        for screen in &profile.screens {
            left = left.min(screen.x);
            right = right.max(screen.x);
            top = top.min(screen.y);
            bottom = bottom.max(screen.y);
        }
        let span_x = ((i64::from(right) - i64::from(left)) as f32 + 1.0).max(1.0);
        let span_y = ((i64::from(bottom) - i64::from(top)) as f32 + 1.0).max(1.0);
        let dx = ((rect.width() - 24.0) / span_x).min(164.0);
        let dy = ((rect.height() - 16.0) / span_y).min(114.0);
        if dx < 28.0 || dy < 22.0 {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                self.text(
                    "Open Adjust to see the full layout",
                    "打开调整布局查看全部设备",
                ),
                egui::FontId::proportional(14.0),
                SECONDARY,
            );
            return None;
        }
        let mut focused = None;
        for screen in &profile.screens {
            let x = (i64::from(screen.x) - i64::from(left)) as f32 + 0.5;
            let y = (i64::from(screen.y) - i64::from(top)) as f32 + 0.5;
            let center =
                rect.center() + Vec2::new((x - span_x * 0.5) * dx, (y - span_y * 0.5) * dy);
            let local = screen.name == profile.name;
            let connected = self
                .engine
                .as_ref()
                .is_some_and(|engine| engine.peers.contains(&screen.name));
            let card =
                egui::Rect::from_center_size(center, Vec2::new(dx - 9.0, (dy - 10.0).min(74.0)));
            ui.painter().rect(
                card,
                CornerRadius::same(7),
                PAPER,
                Stroke::new(1.0, if local { ACCENT } else { BORDER }),
                egui::StrokeKind::Inside,
            );
            let count = ((dx - 18.0) / 8.0) as usize;
            let mut label: String = screen.name.chars().take(count).collect();
            if label.len() < screen.name.len() {
                label.push('…');
            }
            ui.painter().text(
                center,
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::proportional(13.0),
                INK,
            );
            if local || connected {
                ui.painter()
                    .circle_filled(card.right_bottom() - Vec2::splat(8.0), 2.8, LIVE);
            }
            let can_focus = profile.input
                && (local || connected)
                && self
                    .engine
                    .as_ref()
                    .is_some_and(|engine| engine.input_warning.is_none());
            let sense = if can_focus {
                Sense::click()
            } else {
                Sense::hover()
            };
            let tooltip = self
                .engine
                .as_ref()
                .and_then(|engine| engine.stats.get(&screen.name))
                .map_or_else(
                    || screen.name.clone(),
                    |stats| {
                        format!(
                            "{}\n{} {:.1} ms\n↑ {}  ↓ {}",
                            screen.name,
                            self.text("Round trip", "往返"),
                            stats.latency(),
                            rate(stats.send_rate),
                            rate(stats.receive_rate)
                        )
                    },
                );
            if ui
                .interact(card, ui.scope_id().with(&screen.name), sense)
                .on_hover_text(tooltip)
                .clicked()
            {
                focused = Some(screen.name.clone());
            }
        }
        focused
    }

    fn preferences(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.heading(self.text("Sharing", "共享"));
            if let Some(profile) = &self.profile {
                let (mut input, mut clipboard) = (profile.input, profile.clipboard);
                let changed_input = ui
                    .checkbox(&mut input, self.text("Keyboard and mouse", "键盘和鼠标"))
                    .changed();
                #[cfg(target_os = "macos")]
                if input && !crate::macos::input_permitted() {
                    ui.label(self.text(
                        "Allow Accessibility and Input Monitoring, then restart sharing.",
                        "请开启辅助功能和输入监控权限，再重新启动共享。",
                    ));
                }
                let changed_clipboard = ui
                    .checkbox(&mut clipboard, self.text("Text clipboard", "文本剪贴板"))
                    .changed();
                if changed_input || changed_clipboard {
                    self.edit_profile(ui.ctx(), |profile| {
                        profile.input = input;
                        profile.clipboard = clipboard;
                    });
                }
            }
            #[cfg(target_os = "linux")]
            if let Some(warning) = self
                .engine
                .as_ref()
                .and_then(|engine| engine.input_warning.as_deref())
            {
                ui.label(self.text(
                    "Keyboard and mouse need attention",
                    "键鼠权限或设备配置待检查",
                ))
                .on_hover_text(warning);
            }
            if ui
                .button(self.text("Advanced input settings", "高级输入设置"))
                .clicked()
            {
                self.advanced = self.profile.as_ref().map(advanced::Advanced::new);
            }
            if ui
                .checkbox(
                    &mut self.resume,
                    if self.chinese {
                        "打开时恢复共享"
                    } else {
                        "Restore sharing when opened"
                    },
                )
                .changed()
            {
                self.set_status(write_switch(&self.path, "desktop-resume", self.resume));
            }
            if !cfg!(target_os = "macos")
                && ui
                    .checkbox(
                        &mut self.close_to_tray,
                        if self.chinese {
                            "关闭窗口后继续共享"
                        } else {
                            "Keep sharing when the window closes"
                        },
                    )
                    .changed()
            {
                self.set_status(write_switch(
                    &self.path,
                    "desktop-close",
                    self.close_to_tray,
                ));
            }
            ui.add_space(17.0);
            self.language(ui);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .button(self.text("Install for this user", "安装到当前用户"))
                    .clicked()
                {
                    match install::install(&self.path) {
                        Ok(_) => {
                            self.status = Some((
                                false,
                                self.text("SuperFlow installed", "已安装 SuperFlow").into(),
                            ))
                        }
                        Err(error) => self.status = Some((true, error.to_string())),
                    }
                }
                let mut auto = install::autostart_enabled().unwrap_or(false);
                if ui
                    .checkbox(
                        &mut auto,
                        self.text("Start sharing at sign-in", "登录后在后台共享"),
                    )
                    .changed()
                {
                    self.set_status(install::set_autostart(&self.path, auto));
                }
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .button(self.text("Reload configuration", "重新载入配置"))
                    .clicked()
                {
                    let result = Profile::load(&self.path).map(|profile| {
                        let running = self.engine.take().is_some();
                        self.profile = Some(profile);
                        self.audio_draft = None;
                        self.layout = None;
                        if running {
                            self.toggle(ui.ctx());
                        }
                    });
                    self.set_status(result);
                }
                ui.add(egui::Label::new(self.path.display().to_string()).truncate());
            });
        });
    }

    fn language(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(self.text("Language", "语言"));
            let before = self.language;
            let system = self.text("System", "跟随系统");
            ui.selectable_value(&mut self.language, Language::System, system);
            ui.selectable_value(&mut self.language, Language::English, "English");
            ui.selectable_value(&mut self.language, Language::Chinese, "简体中文");
            if before != self.language {
                self.chinese = self.language.chinese();
                if let Some(tray) = &self.tray {
                    tray.set_language(self.chinese);
                }
                self.set_status(
                    fs::write(
                        self.path.with_extension("desktop-language"),
                        self.language.code(),
                    )
                    .map_err(Into::into),
                );
            }
        });
    }

    fn audio(&mut self, ui: &mut egui::Ui) {
        if self.audio_devices.is_none() {
            let devices = Engine::window_process("audio-devices")
                .ok()
                .and_then(|mut child| child.output().ok())
                .filter(|result| result.status.success())
                .and_then(|result| serde_json::from_slice(&result.stdout).ok());
            self.audio_devices = Some(devices.unwrap_or_default());
        }
        let (Some(profile), Some(devices)) = (&self.profile, &self.audio_devices) else {
            return;
        };
        let mut audio = self
            .audio_draft
            .take()
            .unwrap_or_else(|| profile.audio.clone());
        let mut codec = match audio.codec {
            AudioCodec::Auto => 0,
            AudioCodec::Opus => 1,
            AudioCodec::Pcm => 2,
        };
        let zh = self.chinese;
        let mut save = false;
        let mut preset = None;
        card().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(if zh {
                    "声音与麦克风"
                } else {
                    "Sound and microphone"
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(if zh { "高级" } else { "Advanced" }).clicked() {
                        self.audio_advanced = true;
                    }
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                for (action, en, chinese) in [
                    (AudioPreset::Listen, "Listen", "收听"),
                    (AudioPreset::Share, "Share system sound", "发送系统声音"),
                    (AudioPreset::Off, "Turn sound off", "关闭音频"),
                ] {
                    if ui.button(if zh { chinese } else { en }).clicked() {
                        preset = Some(action);
                    }
                }
            });
            ui.add_space(12.0);
            egui::Grid::new("audio routes")
                .num_columns(2)
                .spacing([22.0, 11.0])
                .show(ui, |ui| {
                    for (index, (label, route, capture)) in [
                        (
                            if zh {
                                "发送系统声音"
                            } else {
                                "Send system audio"
                            },
                            &mut audio.send_system,
                            true,
                        ),
                        (
                            if zh {
                                "接收系统声音"
                            } else {
                                "Play system audio"
                            },
                            &mut audio.play_system,
                            false,
                        ),
                        (
                            if zh {
                                "发送麦克风"
                            } else {
                                "Send microphone"
                            },
                            &mut audio.send_microphone,
                            true,
                        ),
                        (
                            if zh {
                                "接收麦克风"
                            } else {
                                "Play microphone"
                            },
                            &mut audio.play_microphone,
                            false,
                        ),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        ui.label(label);
                        audio_route(ui, index, route, devices, capture, zh);
                        ui.end_row();
                    }
                    ui.label(if zh { "发送到" } else { "Send to" });
                    let default = if profile.mode == Mode::Hub {
                        if zh {
                            "所有已连接设备"
                        } else {
                            "All connected devices"
                        }
                    } else if zh {
                        "配对设备"
                    } else {
                        "Paired device"
                    };
                    egui::ComboBox::from_id_salt("audio target")
                        .width(230.0)
                        .selected_text(if audio.target.is_empty() {
                            default
                        } else {
                            &audio.target
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut audio.target, String::new(), default);
                            for device in profile
                                .screens
                                .iter()
                                .filter(|device| device.name != profile.name)
                            {
                                ui.selectable_value(
                                    &mut audio.target,
                                    device.name.clone(),
                                    &device.name,
                                );
                            }
                        });
                    ui.end_row();
                });
            if primary(ui, if zh { "保存" } else { "Save" }).clicked() {
                save = true;
            }
        });
        if self.audio_advanced {
            egui::Window::new(if zh {
                "高级音频设置"
            } else {
                "Advanced audio settings"
            })
            .collapsible(false)
            .open(&mut self.audio_advanced)
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    ui.label(if zh { "编码" } else { "Codec" });
                    egui::ComboBox::from_id_salt("codec")
                        .selected_text(["Auto", "Opus", "PCM"][codec])
                        .show_ui(ui, |ui| {
                            for (index, name) in ["Auto", "Opus", "PCM"].into_iter().enumerate() {
                                ui.selectable_value(&mut codec, index, name);
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label(if zh {
                        "接收缓冲"
                    } else {
                        "Playback buffer"
                    });
                    ui.add(egui::Slider::new(&mut audio.buffer_ms, 10..=200).suffix(" ms"));
                });
                save |= primary(ui, if zh { "保存" } else { "Save" }).clicked();
            });
        }
        audio.codec = [AudioCodec::Auto, AudioCodec::Opus, AudioCodec::Pcm][codec];
        if let Some(preset) = preset {
            preset.apply(&mut audio);
            save = true;
        }
        self.audio_draft = Some(audio.clone());
        if save {
            self.edit_profile(ui.ctx(), |profile| {
                audio.gains.clone_from(&profile.audio.gains);
                profile.audio = audio;
            });
        }
        self.volume(ui);
    }

    fn volume(&mut self, ui: &mut egui::Ui) {
        let (Some(engine), Some(profile)) = (&mut self.engine, &self.profile) else {
            return;
        };
        let Some(first) = engine.peers.first() else {
            return;
        };
        let mut gain = self
            .gain
            .take()
            .filter(|gain| engine.peers.contains(&gain.peer))
            .unwrap_or_else(|| {
                let stored = profile.audio.gains.get(first).copied().unwrap_or(1.0);
                GainEditor {
                    peer: first.clone(),
                    gain: stored,
                    before_mute: stored.max(0.01),
                }
            });
        let mut result = Ok(());
        ui.add_space(12.0);
        card().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(if self.chinese {
                    "设备音量"
                } else {
                    "Device volume"
                });
                let previous = gain.peer.clone();
                egui::ComboBox::from_id_salt("gain peer")
                    .selected_text(&gain.peer)
                    .show_ui(ui, |ui| {
                        for peer in &engine.peers {
                            ui.selectable_value(&mut gain.peer, peer.clone(), peer);
                        }
                    });
                if gain.peer != previous {
                    gain.gain = profile.audio.gains.get(&gain.peer).copied().unwrap_or(1.0);
                    gain.before_mute = gain.gain.max(0.01);
                }
                let mut percent = (gain.gain * 100.0).round() as u32;
                let volume = ui.add(egui::Slider::new(&mut percent, 0..=200).suffix("%"));
                if volume.changed() || volume.drag_stopped() {
                    gain.gain = f64::from(percent) / 100.0;
                    result = engine.set_gain(
                        &gain.peer,
                        gain.gain,
                        volume.drag_stopped() || !volume.dragged(),
                    );
                }
                if ui
                    .button(match (self.chinese, gain.gain == 0.0) {
                        (true, true) => "取消静音",
                        (true, false) => "静音",
                        (false, true) => "Unmute",
                        (false, false) => "Mute",
                    })
                    .clicked()
                {
                    if gain.gain > 0.0 {
                        gain.before_mute = gain.gain;
                        gain.gain = 0.0;
                    } else {
                        gain.gain = gain.before_mute;
                    }
                    result = engine.set_gain(&gain.peer, gain.gain, true);
                }
            });
        });
        self.gain = Some(gain);
        if let Err(error) = result {
            self.status = Some((true, error.to_string()));
        }
    }

    fn layout_editor(&mut self, context: &UiContext) {
        let Some(mut layout) = self.layout.take() else {
            return;
        };
        let mut keep = true;
        let mut save = false;
        let current_id = self.profile.as_ref().map(|profile| profile.id.clone());
        egui::Window::new(self.text("Adjust screen layout", "调整设备布局"))
            .collapsible(false)
            .open(&mut keep)
            .show(context, |ui| {
                if drag_layout(ui, &mut layout) {
                    ui.label(self.text("That position is occupied", "该位置已有设备"));
                }
                ui.add_space(9.0);
                egui::ScrollArea::vertical()
                    .max_height(150.0)
                    .show(ui, |ui| {
                        egui::Grid::new("layout")
                            .num_columns(3)
                            .spacing([12.0, 8.0])
                            .show(ui, |ui| {
                                for screen in &mut layout {
                                    ui.label(&screen.name);
                                    ui.add(egui::DragValue::new(&mut screen.x).prefix("X "));
                                    ui.add(egui::DragValue::new(&mut screen.y).prefix("Y "));
                                    ui.end_row();
                                }
                            });
                    });
                if primary(ui, self.text("Save layout", "保存布局")).clicked() {
                    save = true;
                }
            });
        if save {
            self.edit_profile(context, |profile| {
                if current_id.as_deref() == Some(profile.id.as_str()) {
                    for current in &profile.screens {
                        if !layout.iter().any(|screen| screen.name == current.name) {
                            layout.push(current.clone());
                        }
                    }
                    profile.screens = layout;
                }
            });
        } else if keep {
            self.layout = Some(layout);
        }
    }
}

fn rate(bytes_per_second: f64) -> String {
    if bytes_per_second >= 1_000_000.0 {
        format!("{:.1} MB/s", bytes_per_second / 1_000_000.0)
    } else {
        format!("{:.1} kB/s", bytes_per_second / 1000.0)
    }
}

impl eframe::App for Desktop {
    fn logic(&mut self, context: &UiContext, _frame: &mut eframe::Frame) {
        if self.background {
            self.background = false;
            self.hide(context);
        }
        while let Ok(action) = self.tray_events.try_recv() {
            match action {
                Action::Open => self.reveal(context),
                Action::AddDevice => {
                    self.reveal(context);
                    self.page = Page::Workspace;
                    self.invite = self.profile.is_some();
                }
                Action::Toggle => self.toggle(context),
                Action::Local => {
                    if let (Some(engine), Some(profile)) = (&mut self.engine, &self.profile) {
                        let result = engine.focus(&profile.name);
                        self.set_status(result);
                    }
                }
                Action::StopScreen => self.stop_screen(),
                Action::Quit => {
                    self.quitting = true;
                    context.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                #[cfg(target_os = "linux")]
                Action::Available(available) => {
                    self.tray_ready = available;
                    if available {
                        self.recovery.stop();
                    } else if self.hidden && !self.hide(context) {
                        self.reveal(context);
                    }
                }
            }
        }
        if context.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Q)) {
            self.quitting = true;
            context.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.profile.is_some()
            && context
                .input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma))
        {
            self.page = Page::Settings;
        }
        if context.input(|input| input.viewport().close_requested())
            && (cfg!(target_os = "macos") || self.close_to_tray)
            && !self.quitting
            && self.hide(context)
        {
            context.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        #[cfg(target_os = "linux")]
        if self.recovery.enabled {
            if self.recovery.requested() {
                self.reveal(context);
            } else {
                context.request_repaint_after(Duration::from_millis(250));
            }
        }
        if let Some(engine) = &mut self.engine {
            match engine.update() {
                Ok(true) => {
                    if self.refreshed_at.elapsed() >= Duration::from_millis(700) {
                        if let Ok(latest) = Profile::load(&self.path) {
                            self.profile = Some(latest);
                        }
                        self.refreshed_at = Instant::now();
                    }
                    context.request_repaint_after(Duration::from_millis(700));
                }
                Ok(false) | Err(_) => {
                    let error = engine.last_error.take().unwrap_or_else(|| {
                        self.text(
                            "Sharing stopped. Check the system permissions and start it again.",
                            "共享已停止。请检查系统权限后重试。",
                        )
                        .into()
                    });
                    self.engine = None;
                    self.media_share = None;
                    self.status = Some((true, error));
                }
            }
        }
        if let Some(share) = &mut self.media_share {
            match share.finished() {
                Ok(false) => {}
                Ok(true) => self.media_share = None,
                Err(error) => {
                    self.media_share = None;
                    self.set_status(Err(error));
                }
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        Frame::new()
            .fill(BACKGROUND)
            .inner_margin(Margin::same(24))
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                self.heading(ui);
                match self.page {
                    Page::Workspace => self.workspace(ui),
                    Page::Audio => self.audio(ui),
                    Page::Settings => self.preferences(ui),
                }
                if self.profile.is_none() {
                    ui.add_space(10.0);
                    self.language(ui);
                }
                if let Some((error, status)) = &self.status {
                    ui.add_space(12.0);
                    ui.label(RichText::new(status).color(if *error {
                        Color32::from_rgb(149, 57, 37)
                    } else {
                        LIVE
                    }));
                }
            });
        self.layout_editor(ui.ctx());
        self.invitation_window(ui.ctx());
        if let Some(mut advanced) = self.advanced.take() {
            let (keep, save) = advanced.show(ui.ctx(), self.chinese);
            if save {
                self.edit_profile(ui.ctx(), |profile| advanced.apply(profile));
            } else if keep {
                self.advanced = Some(advanced);
            }
        }
        if let (Some(mut picker), Some(engine)) = (self.media_picker.take(), &self.engine)
            && picker.show(ui.ctx(), engine, self.chinese, &mut self.media_share)
        {
            self.media_picker = Some(picker);
        }
    }
}

fn saved_switch(path: &Path, setting: &str, default: bool) -> bool {
    fs::read_to_string(path.with_extension(setting))
        .map_or(default, |value| value.trim() == "enabled")
}

fn write_switch(path: &Path, setting: &str, enabled: bool) -> Result<()> {
    fs::write(
        path.with_extension(setting),
        if enabled { "enabled\n" } else { "disabled\n" },
    )?;
    Ok(())
}

fn audio_route(
    ui: &mut egui::Ui,
    index: usize,
    route: &mut Vec<String>,
    devices: &[AudioDevice],
    capture: bool,
    zh: bool,
) {
    let selected = if route.is_empty() {
        if zh { "关闭" } else { "Off" }.into()
    } else if let Some(id) = route
        .windows(2)
        .find(|part| part[0] == "--device")
        .map(|part| &part[1])
    {
        devices
            .iter()
            .find(|device| &device.id == id)
            .map(|device| device.name.clone())
            .unwrap_or_else(|| id.clone())
    } else {
        (if zh { "系统默认" } else { "System default" }).to_owned()
    };
    egui::ComboBox::from_id_salt(("route", index))
        .width(230.0)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(route.is_empty(), if zh { "关闭" } else { "Off" })
                .clicked()
            {
                route.clear();
            }
            let create = |id: Option<&str>, loopback| {
                let mut args = vec![
                    "@self".into(),
                    if capture {
                        "audio-capture"
                    } else {
                        "audio-play"
                    }
                    .into(),
                ];
                if loopback {
                    args.push("--loopback".into());
                }
                if let Some(id) = id {
                    args.extend(["--device".into(), id.into()]);
                }
                args
            };
            if !matches!(index, 3)
                && ui
                    .selectable_label(false, if zh { "系统默认" } else { "System default" })
                    .clicked()
            {
                *route = create(None, index == 0);
            }
            let kind = if capture && index != 0 {
                "capture"
            } else {
                "playback"
            };
            if index == 3 {
                let mut virtual_outputs = devices
                    .iter()
                    .filter(|device| device.kind == "playback" && virtual_device(device));
                if let Some(device) = virtual_outputs.next()
                    && virtual_outputs.next().is_none()
                    && ui
                        .selectable_label(
                            false,
                            if zh {
                                "自动选择虚拟麦克风"
                            } else {
                                "Use the virtual microphone automatically"
                            },
                        )
                        .clicked()
                {
                    *route = create(Some(&device.id), false);
                }
            }
            for device in devices.iter().filter(|device| {
                device.kind == kind
                    || (cfg!(target_os = "macos") && index == 0 && virtual_device(device))
            }) {
                if ui.selectable_label(false, &device.name).clicked() {
                    *route = create(Some(&device.id), index == 0 && device.kind == "playback");
                }
            }
        });
}

fn virtual_device(device: &AudioDevice) -> bool {
    let name = device.name.to_ascii_lowercase();
    [
        "blackhole",
        "vb-audio",
        "cable input",
        "cable output",
        "superflow virtual",
        "loopback audio",
    ]
    .iter()
    .any(|hint| name.contains(hint))
}

fn primary(ui: &mut egui::Ui, title: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(title).color(PAPER).strong())
            .fill(ACCENT)
            .corner_radius(6)
            .min_size(Vec2::new(110.0, 30.0)),
    )
}

fn card() -> Frame {
    Frame::new()
        .fill(PAPER)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(11))
        .inner_margin(Margin::same(17))
}

fn configure(context: &UiContext) {
    context.set_theme(egui::ThemePreference::Light);
    let mut style = (*context.style_of(egui::Theme::Light)).clone();
    style.visuals = egui::Visuals::light();
    style.visuals.override_text_color = Some(INK);
    style.visuals.selection.bg_fill = Color32::from_rgb(206, 231, 225);
    style.visuals.panel_fill = BACKGROUND;
    style.visuals.window_fill = PAPER;
    style.spacing.item_spacing = Vec2::new(9.0, 9.0);
    context.set_style_of(egui::Theme::Light, style);
    #[cfg(target_os = "macos")]
    let font_paths = &[
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
    ];
    #[cfg(target_os = "windows")]
    let font_paths = &[
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\simhei.ttf",
    ];
    #[cfg(target_os = "linux")]
    let font_paths = &[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    ];
    if let Some(font) = font_paths.iter().find_map(|path| fs::read(path).ok()) {
        let mut fonts = egui::FontDefinitions::default();
        fonts
            .font_data
            .insert("cjk".into(), Arc::new(FontData::from_owned(font)));
        if let Some(proportional) = fonts.families.get_mut(&FontFamily::Proportional) {
            proportional.push("cjk".into());
        }
        context.set_fonts(fonts);
    }
}

fn drag_layout(ui: &mut egui::Ui, screens: &mut [Screen]) -> bool {
    if screens.is_empty() {
        return false;
    }
    let (mut min_x, mut max_x, mut min_y, mut max_y) =
        (screens[0].x, screens[0].x, screens[0].y, screens[0].y);
    for screen in screens.iter() {
        min_x = min_x.min(screen.x);
        max_x = max_x.max(screen.x);
        min_y = min_y.min(screen.y);
        max_y = max_y.max(screen.y);
    }
    let cols = (i64::from(max_x) - i64::from(min_x) + 3) as f32;
    let rows = (i64::from(max_y) - i64::from(min_y) + 3) as f32;
    let width = (540.0 / cols).min(128.0);
    let height = (222.0 / rows).min(70.0);
    if width < 32.0 || height < 26.0 {
        return false;
    }
    let (canvas, _) =
        ui.allocate_exact_size(Vec2::new(width * cols, height * rows), Sense::hover());
    let painter = ui.painter_at(canvas);
    painter.rect_filled(canvas, 8, BACKGROUND);
    let mut candidate = None;
    for (index, screen) in screens.iter().enumerate() {
        let col = (i64::from(screen.x) - i64::from(min_x) + 1) as f32;
        let row = (i64::from(screen.y) - i64::from(min_y) + 1) as f32;
        let center = canvas.min + Vec2::new((col + 0.5) * width, (row + 0.5) * height);
        let tile = egui::Rect::from_center_size(center, Vec2::new(width - 8.0, height - 8.0));
        let id = ui.make_persistent_id(("screen drag", &screen.name));
        let response = ui.interact(tile, id, Sense::drag());
        let mut moved = Vec2::ZERO;
        if response.drag_started()
            && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        {
            ui.ctx().data_mut(|data| data.insert_temp(id, origin));
        }
        if (response.dragged() || response.drag_stopped())
            && let (Some(pointer), Some(origin)) = (
                response.interact_pointer_pos(),
                ui.ctx().data(|data| data.get_temp::<egui::Pos2>(id)),
            )
        {
            let delta = pointer - origin;
            let (x, y) = (
                (delta.x / width).round() as i32,
                (delta.y / height).round() as i32,
            );
            moved = Vec2::new(x as f32 * width, y as f32 * height);
            if response.drag_stopped() {
                candidate = Some((
                    index,
                    screen.x.saturating_add(x),
                    screen.y.saturating_add(y),
                ));
                ui.ctx().data_mut(|data| data.remove::<egui::Pos2>(id));
            }
        }
        painter.rect(
            tile.translate(moved),
            7,
            PAPER,
            Stroke::new(1.0, ACCENT),
            egui::StrokeKind::Inside,
        );
        let count = ((width - 14.0) / 8.0) as usize;
        let label: String = screen.name.chars().take(count).collect();
        painter.text(
            center + moved,
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(12.0),
            INK,
        );
    }
    if let Some((index, x, y)) = candidate {
        if screens
            .iter()
            .enumerate()
            .any(|(other, screen)| other != index && (screen.x, screen.y) == (x, y))
        {
            return true;
        }
        screens[index].x = x;
        screens[index].y = y;
    }
    false
}
