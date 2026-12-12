use super::{
    BROWSE, COMMAND, LAYOUT, Layout, MAX_PIXELS, MAX_SIDE, Offer, Push, Request, STATUS, STREAM,
    Service, SourceInfo, TARGET, TARGETS, VIDEO, Viewport,
    decoder::{Pixels, VideoDecoder},
    read_offer, read_part, send_json,
};
use crate::{
    config::Profile,
    relay, session, settings,
    wire::{self, Event, Kind},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;
use std::{
    env,
    num::NonZeroU32,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, watch},
    time,
};
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event::{MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy, OwnedDisplayHandle},
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
    window::{Fullscreen, Window, WindowId},
};

type ViewerSend = Box<dyn AsyncWrite + Send + Unpin>;
type ViewerReceive = Box<dyn AsyncRead + Send + Unpin>;

pub fn cli() -> Result<bool> {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    let command = match command.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some(
            name @ ("window-list" | "window-view" | "window-list-local" | "window-share"
            | "window-accept"),
        ) => name,
        _ => return Ok(false),
    };
    let select = matches!(command, "window-view" | "window-share");
    let mut path = None;
    let mut kind = String::from("window");
    let mut id = None;
    let mut control = false;
    let mut resize = false;
    let mut native = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") => {
                path = Some(PathBuf::from(args.next().context("missing profile path")?))
            }
            Some("--kind") => kind = option(&mut args, "source type")?,
            Some("--id") if select => id = Some(option(&mut args, "window ID")?.parse::<u32>()?),
            Some("--control") if select => control = true,
            Some("--resize") if select => resize = true,
            Some("--native") if command == "window-view" => native = true,
            _ => bail!("unknown window viewer option"),
        }
    }
    ensure!(
        matches!(kind.as_str(), "window" | "display" | "all"),
        "source type must be window, display, or all"
    );
    ensure!(!resize || control, "resizing requires --control");
    if command == "window-list-local" {
        println!("{}", serde_json::to_string(&Service::list(&kind)?)?);
        return Ok(true);
    }
    let local = env::var(relay::REQUEST_ENV)
        .ok()
        .map(|json| serde_json::from_str::<relay::LocalRequest>(&json))
        .transpose()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    if command == "window-share" {
        let local = local.context("open SuperFlow to share a local window")?;
        let request = Request {
            id: id.context("select a local source")?,
            control,
            resize,
        };
        return runtime.block_on(async move {
            let mut stream = local.open(Some(Push { kind, request })).await?;
            let result: Option<String> = wire::read(&mut stream).await?;
            if let Some(error) = result {
                bail!("{error}");
            }
            Ok(true)
        });
    }
    if command == "window-accept" {
        let local = local.context("open SuperFlow to view the incoming share")?;
        let (offer, send, receive) = runtime.block_on(async {
            let (mut receive, send) = local.open(None).await?.into_split();
            let offer = read_offer(&mut receive).await?;
            Ok::<_, anyhow::Error>((
                offer,
                Box::new(send) as ViewerSend,
                Box::new(receive) as ViewerReceive,
            ))
        })?;
        play(runtime, offer, send, receive, false)?;
        return Ok(true);
    }
    let (connection, mut send, mut receive) = runtime.block_on(async {
        if let Some(local) = local {
            let (receive, send) = local.open(None).await?.into_split();
            return Ok::<_, anyhow::Error>((
                None,
                Box::new(send) as ViewerSend,
                Box::new(receive) as ViewerReceive,
            ));
        }
        let profile = Profile::load(&path.map_or_else(settings::default_path, Ok)?)?;
        let connection = session::connect_viewer(profile).await?;
        let (mut send, receive) = connection.connection.open_bi().await?;
        send.write_all(&[STREAM]).await?;
        Ok((Some(connection), Box::new(send), Box::new(receive)))
    })?;
    let targets = runtime.block_on(browse(&kind, &mut send, &mut receive))?;
    if command == "window-view" {
        let id = id.context("select an ID from window-list")?;
        ensure!(
            targets.iter().any(|target| target.id == id),
            "selected source is unavailable"
        );
        let offer = runtime.block_on(async {
            send_json(
                &mut send,
                TARGET,
                &Request {
                    id,
                    control,
                    resize,
                },
            )
            .await?;
            read_offer(&mut receive).await
        })?;
        let _connection = connection;
        play(runtime, offer, send, receive, native)?;
        return Ok(true);
    }
    println!("{}", serde_json::to_string_pretty(&targets)?);
    Ok(true)
}

fn option(args: &mut impl Iterator<Item = std::ffi::OsString>, name: &str) -> Result<String> {
    args.next()
        .with_context(|| format!("missing {name}"))?
        .into_string()
        .map_err(|_| anyhow!("{name} must be UTF-8"))
}

async fn browse(
    kind: &str,
    send: &mut ViewerSend,
    receive: &mut ViewerReceive,
) -> Result<Vec<SourceInfo>> {
    if kind == "all" {
        send_json(send, BROWSE, &true).await?;
    } else {
        send_json(send, BROWSE, &kind).await?;
    }
    let (part, body) = read_part(receive, Duration::from_secs(12)).await?;
    if part == STATUS {
        return Err(remote_status(&body));
    }
    ensure!(
        part == TARGETS,
        "the paired desktop could not list shared sources"
    );
    let targets: Vec<SourceInfo> = serde_json::from_slice(&body)?;
    let mut ids = std::collections::HashSet::new();
    ensure!(
        targets.len() <= 64
            && targets.iter().all(|target| {
                target.id != 0
                    && ids.insert(target.id)
                    && target.title.len() <= 384
                    && (target.whole || !target.title.is_empty())
                    && (kind == "all" || target.whole == (kind == "display"))
            }),
        "invalid shared window list"
    );
    Ok(targets)
}

pub(super) fn remote_status(body: &[u8]) -> anyhow::Error {
    let status = serde_json::from_slice::<String>(body).unwrap_or_default();
    let message = match status.as_str() {
        "permission" => "Allow SuperFlow in Screen & System Audio Recording on the remote Mac.",
        "busy" => "The remote device is already sharing a window or display.",
        "closed" => "The selected window or display is no longer available.",
        "unavailable" => "Screen sharing is unavailable on the paired device.",
        _ => "The paired desktop declined the selected source.",
    };
    anyhow!("{message}")
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
struct RemoteAction {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<Event>,
    #[serde(skip_serializing_if = "Option::is_none")]
    viewport: Option<Viewport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    epoch: Option<u64>,
}

impl RemoteAction {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            input: None,
            viewport: None,
            epoch: None,
        }
    }
}

enum Update {
    Frame,
    Status(String),
    Error(String),
}

type PendingFrame = Arc<Mutex<Option<Pixels>>>;

struct Viewer {
    title: String,
    controlled: bool,
    current: Option<Pixels>,
    pending: PendingFrame,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<OwnedDisplayHandle, Rc<Window>>>,
    graphics: softbuffer::Context<OwnedDisplayHandle>,
    viewport: watch::Sender<Option<Viewport>>,
    actions: mpsc::Sender<RemoteAction>,
    motion: watch::Sender<Option<RemoteAction>>,
    cursor: Option<PhysicalPosition<f64>>,
    error: Option<String>,
    active: bool,
    native: bool,
    modifiers: ModifiersState,
    shortcut_held: [bool; 2],
}

fn play(
    runtime: tokio::runtime::Runtime,
    offer: Offer,
    send: ViewerSend,
    receive: ViewerReceive,
    native: bool,
) -> Result<()> {
    let mut builder = EventLoop::<Update>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = builder.build()?;
    let graphics = softbuffer::Context::new(event_loop.owned_display_handle())
        .map_err(|err| anyhow!("{err}"))?;
    let proxy = event_loop.create_proxy();
    let pending = PendingFrame::default();
    let (viewport, sizes) = watch::channel(None);
    let (actions, commands) = mpsc::channel(128);
    let (motion, pointer) = watch::channel(None);
    let worker = runtime.spawn({
        let pending = pending.clone();
        async move {
            if let Err(error) =
                stream(send, receive, sizes, commands, pointer, pending, &proxy).await
            {
                let _ = proxy.send_event(Update::Error(error.to_string()));
            }
        }
    });
    let mut viewer = Viewer {
        title: offer.title,
        controlled: offer.control,
        current: None,
        pending,
        window: None,
        surface: None,
        graphics,
        viewport,
        actions,
        motion,
        cursor: None,
        error: None,
        active: false,
        native,
        modifiers: ModifiersState::default(),
        shortcut_held: [false; 2],
    };
    event_loop.run_app(&mut viewer)?;
    worker.abort();
    if let Some(error) = viewer.error {
        bail!("{error}");
    }
    Ok(())
}

async fn stream(
    mut send: ViewerSend,
    mut receive: ViewerReceive,
    mut sizes: watch::Receiver<Option<Viewport>>,
    mut commands: mpsc::Receiver<RemoteAction>,
    mut pointer: watch::Receiver<Option<RemoteAction>>,
    pending: PendingFrame,
    proxy: &EventLoopProxy<Update>,
) -> Result<()> {
    let initial = *sizes.wait_for(Option::is_some).await?;
    send_json(
        &mut send,
        COMMAND,
        &RemoteAction {
            viewport: initial,
            ..RemoteAction::new("view")
        },
    )
    .await?;
    let writing = async {
        let mut ping = time::interval(Duration::from_secs(2));
        let mut update = time::interval(Duration::from_millis(32));
        update.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        loop {
            let command = tokio::select! {
                _ = ping.tick() => RemoteAction::new("ping"),
                command = commands.recv() => {
                    let Some(command) = command else { return Ok(()) };
                    command
                }
                _ = update.tick() => {
                    if sizes.has_changed()? {
                        let viewport = *sizes.borrow_and_update();
                        RemoteAction { viewport, ..RemoteAction::new("view") }
                    } else if pointer.has_changed()? {
                        let Some(motion) = pointer.borrow_and_update().clone() else { continue };
                        motion
                    } else {
                        continue;
                    }
                }
            };
            send_json(&mut send, COMMAND, &command).await?;
        }
    };
    let reading = async {
        let mut decoder = None;
        let mut epoch = 0;
        loop {
            let (part, body) = read_part(&mut receive, Duration::from_secs(8)).await?;
            match part {
                LAYOUT => {
                    let layout: Layout = serde_json::from_slice(&body)?;
                    ensure!(
                        layout.epoch > epoch
                            && (2..=MAX_SIDE).contains(&layout.width)
                            && (2..=MAX_SIDE).contains(&layout.height)
                            && layout.width.is_multiple_of(2)
                            && layout.height.is_multiple_of(2)
                            && layout.width * layout.height <= MAX_PIXELS,
                        "invalid shared window dimensions"
                    );
                    epoch = layout.epoch;
                    decoder = Some(VideoDecoder::new(layout));
                }
                VIDEO => {
                    let mut codec = decoder.take().context("missing video layout")?;
                    let (codec, output) = tokio::task::spawn_blocking(move || {
                        let output = codec.decode(&body);
                        (codec, output)
                    })
                    .await?;
                    decoder = Some(codec);
                    if let Some(pixels) = output? {
                        let mut latest = pending.lock().expect("video frame");
                        let notify = latest.replace(pixels).is_none();
                        drop(latest);
                        if notify && proxy.send_event(Update::Frame).is_err() {
                            return Ok(());
                        }
                    }
                }
                STATUS => {
                    let status: String = serde_json::from_slice(&body)?;
                    if proxy.send_event(Update::Status(status)).is_err() {
                        return Ok(());
                    }
                }
                _ => bail!("unexpected window stream frame"),
            }
        }
    };
    tokio::select! {
        result = reading => result,
        result = writing => result,
    }
}

impl Viewer {
    fn viewport(&self, size: PhysicalSize<u32>, scale: f64) -> Viewport {
        let logical = size.to_logical::<u32>(scale);
        Viewport {
            width: logical.width.clamp(64, 8192),
            height: logical.height.clamp(64, 8192),
            pixel_width: size.width.clamp(64, 16384),
            pixel_height: size.height.clamp(64, 16384),
            native: self.native,
        }
    }

    fn emit(&self, event: Event, event_loop: &ActiveEventLoop) {
        if !self.controlled || !self.active {
            return;
        }
        let Some(frame) = &self.current else { return };
        let action = RemoteAction {
            input: Some(event),
            epoch: Some(frame.layout.epoch),
            ..RemoteAction::new("input")
        };
        if event.kind == Kind::Move {
            self.motion.send_replace(Some(action));
        } else if self.actions.try_send(action).is_err() {
            event_loop.exit();
        }
    }

    fn rect(&self, size: PhysicalSize<u32>) -> Option<(i64, i64, u32, u32)> {
        if size.width == 0 || size.height == 0 {
            return None;
        }
        let frame = self.current.as_ref()?;
        let (w, h) = (frame.layout.width, frame.layout.height);
        let (width, height) = if self.native {
            (w, h)
        } else {
            let scale =
                (f64::from(size.width) / f64::from(w)).min(f64::from(size.height) / f64::from(h));
            (
                ((f64::from(w) * scale) as u32).max(1),
                ((f64::from(h) * scale) as u32).max(1),
            )
        };
        Some((
            (i64::from(size.width) - i64::from(width)) / 2,
            (i64::from(size.height) - i64::from(height)) / 2,
            width,
            height,
        ))
    }

    fn pointer(&self) -> Option<(f64, f64)> {
        let cursor = self.cursor?;
        let (left, top, width, height) = self.rect(self.window.as_ref()?.inner_size())?;
        let x = (cursor.x - left as f64) / f64::from(width);
        let y = (cursor.y - top as f64) / f64::from(height);
        ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some((x, y))
    }

    fn redraw(&mut self) -> Result<()> {
        let size = self.window.as_ref().expect("viewer window").inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return Ok(());
        };
        let rect = self.rect(size);
        let surface = self.surface.as_mut().expect("viewer surface");
        surface
            .resize(width, height)
            .map_err(|err| anyhow!("{err}"))?;
        let mut target = surface.buffer_mut().map_err(|err| anyhow!("{err}"))?;
        target.fill(0x191b1d);
        if let (Some((left, top, width, height)), Some(frame)) = (rect, &self.current) {
            let src_width = frame.layout.width as usize;
            let start_x = left.max(0) as usize;
            let end_x = (left + i64::from(width)).min(i64::from(size.width)) as usize;
            let end_y = (top + i64::from(height)).min(i64::from(size.height));
            for row in top.max(0)..end_y {
                let y = (row - top) as usize * frame.layout.height as usize / height as usize;
                let offset = row as usize * size.width as usize;
                let src_x = (start_x as i64 - left) as usize;
                for (x, pixel) in target[offset + start_x..offset + end_x]
                    .iter_mut()
                    .enumerate()
                {
                    *pixel = frame.image[y * src_width + (src_x + x) * src_width / width as usize];
                }
            }
        }
        target.present().map_err(|err| anyhow!("{err}"))
    }
}

impl ApplicationHandler<Update> for Viewer {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let result = (|| {
            let window = Rc::new(
                event_loop.create_window(
                    Window::default_attributes()
                        .with_title(format!("{} · SuperFlow", self.title))
                        .with_inner_size(LogicalSize::new(960, 640))
                        .with_min_inner_size(LogicalSize::new(320, 220)),
                )?,
            );
            self.surface = Some(
                softbuffer::Surface::new(&self.graphics, window.clone())
                    .map_err(|err| anyhow!("{err}"))?,
            );
            self.viewport.send_replace(Some(
                self.viewport(window.inner_size(), window.scale_factor()),
            ));
            self.window = Some(window);
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(err) = result {
            self.error = Some(err.to_string());
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Update) {
        match event {
            Update::Frame => {
                self.current = self.pending.lock().expect("video frame").take();
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            Update::Status(status) => {
                self.active = status == "active";
                if let Some(window) = &self.window {
                    let suffix = match status.as_str() {
                        "hidden" => " · Waiting for the shared window",
                        "focus" => " · Waiting for remote focus",
                        _ => "",
                    };
                    window.set_title(&format!("{} · SuperFlow{suffix}", self.title));
                }
            }
            Update::Error(error) => {
                self.error = Some(error);
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(window) = &self.window else { return };
        if id != window.id() {
            return;
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if size.width != 0 && size.height != 0 {
                    self.viewport
                        .send_replace(Some(self.viewport(size, window.scale_factor())));
                    window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                if let Err(err) = self.redraw() {
                    self.error = Some(err.to_string());
                    event_loop.exit();
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::Focused(false) | WindowEvent::CursorLeft { .. } => {
                self.cursor = None;
                self.motion.send_replace(None);
                if self.actions.try_send(RemoteAction::new("release")).is_err() {
                    event_loop.exit();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = Some(position);
                if let Some((x, y)) = self.pointer() {
                    self.emit(Event::new(Kind::Move).at(x, y), event_loop);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => 1,
                    MouseButton::Right => 2,
                    MouseButton::Middle => 3,
                    MouseButton::Back => 4,
                    MouseButton::Forward => 5,
                    _ => return,
                };
                if let Some((x, y)) = self.pointer() {
                    self.emit(
                        Event {
                            button,
                            down: state.is_pressed(),
                            ..Event::new(Kind::Button).at(x, y)
                        },
                        event_loop,
                    );
                } else if !state.is_pressed()
                    && self.actions.try_send(RemoteAction::new("release")).is_err()
                {
                    event_loop.exit();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (f64::from(x), f64::from(y)),
                    MouseScrollDelta::PixelDelta(position) => {
                        (position.x / 24.0, position.y / 24.0)
                    }
                };
                if let Some((x, y)) = self.pointer() {
                    self.emit(
                        Event {
                            dx: dx.clamp(-120.0, 120.0),
                            dy: dy.clamp(-120.0, 120.0),
                            ..Event::new(Kind::Scroll).at(x, y)
                        },
                        event_loop,
                    );
                }
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => {
                let PhysicalKey::Code(code) = event.physical_key else {
                    return;
                };
                let shortcut = match code {
                    KeyCode::F10 => Some(0),
                    KeyCode::F11 => Some(1),
                    _ => None,
                };
                if let Some(index) = shortcut {
                    if self.shortcut_held[index] {
                        self.shortcut_held[index] = event.state.is_pressed();
                        return;
                    }
                    if self.modifiers.control_key()
                        && self.modifiers.alt_key()
                        && event.state.is_pressed()
                        && !event.repeat
                    {
                        self.shortcut_held[index] = true;
                        if code == KeyCode::F10 {
                            self.native = !self.native;
                            self.viewport.send_replace(Some(
                                self.viewport(window.inner_size(), window.scale_factor()),
                            ));
                            window.request_redraw();
                        } else {
                            window.set_fullscreen(
                                window
                                    .fullscreen()
                                    .is_none()
                                    .then_some(Fullscreen::Borderless(None)),
                            );
                        }
                        return;
                    }
                }
                if let Some(key) = hid(code) {
                    self.emit(
                        Event {
                            key,
                            down: event.state.is_pressed(),
                            ..Event::new(Kind::Key)
                        },
                        event_loop,
                    );
                }
            }
            _ => {}
        }
    }
}

fn hid(code: KeyCode) -> Option<u16> {
    use KeyCode::*;
    let key = match code {
        KeyA => 4,
        KeyB => 5,
        KeyC => 6,
        KeyD => 7,
        KeyE => 8,
        KeyF => 9,
        KeyG => 10,
        KeyH => 11,
        KeyI => 12,
        KeyJ => 13,
        KeyK => 14,
        KeyL => 15,
        KeyM => 16,
        KeyN => 17,
        KeyO => 18,
        KeyP => 19,
        KeyQ => 20,
        KeyR => 21,
        KeyS => 22,
        KeyT => 23,
        KeyU => 24,
        KeyV => 25,
        KeyW => 26,
        KeyX => 27,
        KeyY => 28,
        KeyZ => 29,
        Digit1 => 30,
        Digit2 => 31,
        Digit3 => 32,
        Digit4 => 33,
        Digit5 => 34,
        Digit6 => 35,
        Digit7 => 36,
        Digit8 => 37,
        Digit9 => 38,
        Digit0 => 39,
        Enter => 40,
        Escape => 41,
        Backspace => 42,
        Tab => 43,
        Space => 44,
        Minus => 45,
        Equal => 46,
        BracketLeft => 47,
        BracketRight => 48,
        Backslash => 49,
        Semicolon => 51,
        Quote => 52,
        Backquote => 53,
        Comma => 54,
        Period => 55,
        Slash => 56,
        CapsLock => 57,
        F1 => 58,
        F2 => 59,
        F3 => 60,
        F4 => 61,
        F5 => 62,
        F6 => 63,
        F7 => 64,
        F8 => 65,
        F9 => 66,
        F10 => 67,
        F11 => 68,
        F12 => 69,
        PrintScreen => 70,
        ScrollLock => 71,
        Pause => 72,
        Insert => 73,
        Home => 74,
        PageUp => 75,
        Delete => 76,
        End => 77,
        PageDown => 78,
        ArrowRight => 79,
        ArrowLeft => 80,
        ArrowDown => 81,
        ArrowUp => 82,
        NumLock => 83,
        NumpadDivide => 84,
        NumpadMultiply => 85,
        NumpadSubtract => 86,
        NumpadAdd => 87,
        NumpadEnter => 88,
        Numpad1 => 89,
        Numpad2 => 90,
        Numpad3 => 91,
        Numpad4 => 92,
        Numpad5 => 93,
        Numpad6 => 94,
        Numpad7 => 95,
        Numpad8 => 96,
        Numpad9 => 97,
        Numpad0 => 98,
        NumpadDecimal => 99,
        IntlBackslash => 100,
        ContextMenu => 101,
        ControlLeft => 224,
        ShiftLeft => 225,
        AltLeft => 226,
        SuperLeft => 227,
        ControlRight => 228,
        ShiftRight => 229,
        AltRight => 230,
        SuperRight => 231,
        _ => return None,
    };
    Some(key)
}
