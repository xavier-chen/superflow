#![cfg_attr(
    all(windows, feature = "desktop", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod audio;
mod clipboard;
mod config;
#[cfg(feature = "desktop")]
mod desktop;
mod discovery;
mod input;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod relay;
mod session;
mod settings;
#[cfg(windows)]
mod windows;
mod windowshare;
mod wire;
#[cfg(all(target_os = "linux", feature = "desktop"))]
mod x11_runtime;

use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{oneshot, watch};

struct Args {
    config: PathBuf,
    peer: Option<String>,
    diagnostics: bool,
    probe: bool,
    no_input: bool,
    no_clipboard: bool,
    parent_watch: bool,
}

fn args() -> Result<Option<Args>> {
    let mut config = None;
    let mut peer = None;
    let mut diagnostics = false;
    let mut probe = false;
    let mut no_input = false;
    let mut no_clipboard = false;
    let mut parent_watch = false;
    let mut arguments = env::args_os().skip(1).peekable();
    if arguments.peek().is_some_and(|arg| arg == "run") {
        arguments.next();
    }
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--config") => {
                config = Some(PathBuf::from(
                    arguments.next().context("missing --config path")?,
                ))
            }
            Some("--peer") => {
                peer = Some(
                    arguments
                        .next()
                        .context("missing --peer name")?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("peer name must be UTF-8"))?,
                )
            }
            Some("--diagnostics") => diagnostics = true,
            Some("--probe") => probe = true,
            Some("--no-input") => no_input = true,
            Some("--no-clipboard") => no_clipboard = true,
            Some("--parent-watch") => parent_watch = true,
            Some("help" | "--help" | "-h") => {
                println!(
                    "SuperFlow Rust preview\n\
                    superflow-rust run [--config PATH] [--peer NAME] [--no-input] [--no-clipboard]\n\
                    superflow-rust ui [--config PATH] [--background]\n\
                    superflow-rust install [--config PATH]\n\
                    superflow-rust autostart [enable|disable] [--config PATH]\n\
                    superflow-rust init [--config PATH] [--name NAME] [--listen HOST:PORT]\n\
                    superflow-rust pair [--config PATH] [--name NAME] [--server HOST:PORT]\n\
                    superflow-rust invitation [--config PATH] [--address HOST:PORT]\n\
                    superflow-rust code [--config PATH]\n\
                    superflow-rust doctor [--config PATH]\n\
                    superflow-rust discover\n\
                    superflow-rust window-list [--config PATH] [--kind window|display]\n\
                    superflow-rust window-view --id ID [--config PATH] [--control] [--resize]\n\
                    superflow-rust version\n\
                    superflow-rust audio-devices\n\
                    superflow-rust audio-capture [--device ID] [--loopback]\n\
                    superflow-rust audio-play [--device ID]\n\
                    --probe runs a headless, loopback-only interoperability test."
                );
                return Ok(None);
            }
            _ => bail!("unknown argument; see --help"),
        }
    }
    let config = config.map_or_else(settings::default_path, Ok)?;
    if let Some(name) = &peer {
        ensure!(config::valid_name(name), "invalid peer name");
    }
    Ok(Some(Args {
        config,
        peer,
        diagnostics,
        probe,
        no_input,
        no_clipboard,
        parent_watch,
    }))
}

fn audio_command() -> Result<bool> {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    let capture = match command.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("audio-devices") => {
            ensure!(args.next().is_none(), "audio-devices takes no arguments");
            audio::native::list()?;
            return Ok(true);
        }
        Some("audio-capture") => true,
        Some("audio-play") => false,
        _ => return Ok(false),
    };
    let mut id = String::new();
    let mut loopback = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--device") => {
                id = args
                    .next()
                    .context("missing audio device ID")?
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("audio device ID must be UTF-8"))?;
            }
            Some(arg) if arg.starts_with("--device=") => id = arg["--device=".len()..].into(),
            Some("--loopback") if capture => loopback = true,
            _ => bail!("unknown audio command argument"),
        }
    }
    if capture {
        audio::native::capture(&id, loopback)?;
    } else {
        audio::native::play(&id)?;
    }
    Ok(true)
}

fn loopback(address: &str) -> bool {
    address
        .parse::<SocketAddr>()
        .is_ok_and(|addr| addr.ip().is_loopback())
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminate.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn run() -> Result<()> {
    #[cfg(feature = "desktop")]
    if desktop::cli()? {
        return Ok(());
    }
    if settings::cli()? || audio_command()? || windowshare::cli()? {
        return Ok(());
    }
    let Some(args) = args()? else { return Ok(()) };
    let mut profile = settings::load_compatible(&args.config)?;
    ensure!(
        profile.mode == config::Mode::Hub || !profile.server.is_empty(),
        "pair this device before starting SuperFlow"
    );
    profile.input &= !args.no_input;
    profile.clipboard &= !args.no_clipboard;
    let window_input = profile.input;
    #[cfg(target_os = "macos")]
    if profile.input && !args.probe && !macos::input_permitted() {
        profile.input = false;
        eprintln!(
            "input unavailable: Allow SuperFlow in Accessibility and Input Monitoring, then restart sharing."
        );
    }
    #[cfg(target_os = "linux")]
    if profile.input
        && !args.probe
        && args.parent_watch
        && let Err(error) = linux::input_status(
            &profile.input_devices,
            (profile.screen_width, profile.screen_height),
        )
    {
        profile.input = false;
        eprintln!("input unavailable: {error:#}");
    }
    if args.probe {
        profile.storage_path = None;
        match profile.mode {
            config::Mode::Hub => ensure!(
                loopback(&profile.listen),
                "the probe requires a loopback listener"
            ),
            config::Mode::Node => ensure!(
                loopback(&profile.server)
                    && profile.server_alternates.iter().all(|addr| loopback(addr)),
                "the probe only dials loopback addresses"
            ),
        }
    }
    let input = Arc::new(Mutex::new(input::Input::new(
        profile.name.clone(),
        profile.screens.clone(),
        args.diagnostics,
    )));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (stop, shutdown) = watch::channel(false);
    let (stop_screen, screen_cancellation) = watch::channel(0u64);
    let live_audio: Arc<Mutex<Option<Arc<audio::Router>>>> = Arc::new(Mutex::new(None));
    if args.parent_watch {
        let stop = stop.clone();
        let input = input.clone();
        let profile_path = args.config.clone();
        let profile_id = profile.id.clone();
        let live_audio = live_audio.clone();
        std::thread::Builder::new()
            .name("superflow-parent".into())
            .spawn(move || {
                use std::io::{BufRead, BufReader, Read};
                #[derive(serde::Deserialize)]
                #[serde(untagged)]
                enum DesktopRequest {
                    Focus {
                        focus: String,
                    },
                    Volume {
                        device: String,
                        gain: f64,
                        save: bool,
                    },
                    StopScreen {
                        stop_screen: bool,
                    },
                }
                let mut input_pipe = BufReader::new(std::io::stdin().lock());
                loop {
                    let mut request = Vec::new();
                    let mut frame = (&mut input_pipe).take(1024);
                    match frame.read_until(b'\n', &mut request) {
                        Ok(1..=1023) => {}
                        _ => break,
                    }
                    match serde_json::from_slice::<DesktopRequest>(&request) {
                        Ok(DesktopRequest::Focus { focus }) => {
                            input.lock().expect("input state").focus_desktop(&focus);
                        }
                        Ok(DesktopRequest::StopScreen { stop_screen: true }) => {
                            stop_screen
                                .send_modify(|generation| *generation = generation.wrapping_add(1));
                        }
                        Ok(DesktopRequest::Volume { device, gain, save })
                            if config::valid_name(&device) && (0.0..=2.0).contains(&gain) =>
                        {
                            if let Some(audio) = live_audio.lock().expect("audio router").as_ref() {
                                audio.set_gain(device.clone(), gain);
                            }
                            if save
                                && let Err(error) = settings::remember_gain(
                                    &profile_path,
                                    &profile_id,
                                    &device,
                                    gain,
                                )
                            {
                                eprintln!("could not save device volume: {error}");
                            }
                        }
                        _ => {}
                    }
                }
                stop.send_replace(true);
            })?;
    }
    let input_enabled = profile.input;
    #[cfg(target_os = "linux")]
    let native_options = (
        profile.input_devices.clone(),
        (profile.screen_width, profile.screen_height),
    );
    let (clipboard, clipboard_thread) = if profile.clipboard && !args.probe {
        let (bridge, thread) = clipboard::Bridge::start(shutdown.clone())?;
        (Some(bridge), Some(thread))
    } else {
        (None, None)
    };
    let (ready, started) = oneshot::channel();
    let probe = args.probe;
    let worker = runtime.spawn({
        let input = input.clone();
        let stop = stop.clone();
        let shutdown = shutdown.clone();
        async move {
            if started.await.is_err() {
                return Ok(());
            }
            let (audio, mut audio_workers) = if probe {
                (None, tokio::task::JoinSet::new())
            } else {
                let (audio, workers) =
                    audio::Router::start(profile.audio.clone(), shutdown.clone());
                (Some(audio), workers)
            };
            if args.parent_watch {
                *live_audio.lock().expect("audio router") = audio.clone();
            }
            let result = session::run(
                profile,
                input,
                clipboard,
                audio,
                shutdown,
                args.peer,
                session::RunOptions {
                    discover: !probe,
                    desktop: args.parent_watch,
                    window_input,
                    screen_cancellation,
                },
            )
            .await;
            stop.send_replace(true);
            while audio_workers.join_next().await.is_some() {}
            result
        }
    });
    let signals = runtime.spawn({
        let stop = stop.clone();
        async move {
            wait_for_signal().await;
            stop.send_replace(true);
        }
    });
    let native_result = if args.probe || !input_enabled {
        let _ = ready.send(());
        runtime.block_on(async {
            let mut shutdown = shutdown;
            let mut ticker = tokio::time::interval(Duration::from_millis(20));
            let mut keys = std::collections::BTreeSet::new();
            loop {
                tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    _ = ticker.tick() => {
                        for action in input.lock().expect("input state").take_native_actions() {
                            match action {
                                input::NativeAction::ReleaseAll => {
                                    if !keys.is_empty() {
                                        eprintln!("probe released {} held keys", keys.len());
                                        keys.clear();
                                    }
                                }
                                input::NativeAction::Inject(event) if event.kind == wire::Kind::Key => {
                                    if event.down { keys.insert(event.key); }
                                    else { keys.remove(&event.key); }
                                    if args.diagnostics && matches!(event.key, 225 | 229) {
                                        input::log_shift("probe", event);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        });
        Ok(())
    } else {
        #[cfg(target_os = "linux")]
        let result = linux::run(input, shutdown, args.diagnostics, ready, native_options);
        #[cfg(not(target_os = "linux"))]
        let result = run_native(input, shutdown, args.diagnostics, ready);
        result
    };
    stop.send_replace(true);
    signals.abort();
    let network_result =
        runtime.block_on(async { tokio::time::timeout(Duration::from_secs(6), worker).await?? });
    if let Some(thread) = clipboard_thread {
        let _ = thread.join();
    }
    native_result?;
    network_result
}

#[cfg(target_os = "macos")]
fn run_native(
    input: input::Shared,
    stop: watch::Receiver<bool>,
    diagnostics: bool,
    ready: oneshot::Sender<()>,
) -> Result<()> {
    macos::run(input, stop, diagnostics, ready)
}

#[cfg(windows)]
fn run_native(
    input: input::Shared,
    stop: watch::Receiver<bool>,
    diagnostics: bool,
    ready: oneshot::Sender<()>,
) -> Result<()> {
    windows::run(input, stop, diagnostics, ready)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn run_native(
    _: input::Shared,
    _: watch::Receiver<bool>,
    _: bool,
    _: oneshot::Sender<()>,
) -> Result<()> {
    bail!("this Rust preview supports macOS, Linux X11, and Windows input")
}

fn main() -> std::process::ExitCode {
    #[cfg(all(windows, feature = "desktop", not(debug_assertions)))]
    if env::args_os().nth(1).is_some() {
        use windows_sys::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
        };
        // GUI launches stay in the tray. CLI launches can still write to
        // their existing console or to output pipes supplied by the caller.
        unsafe {
            if GetStdHandle(STD_OUTPUT_HANDLE).is_null() {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("SuperFlow Rust preview: {err:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
