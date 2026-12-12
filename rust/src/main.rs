mod clipboard;
mod config;
mod input;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod session;
#[cfg(windows)]
mod windows;
mod wire;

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
}

fn args() -> Result<Option<Args>> {
    let mut config = None;
    let mut peer = None;
    let mut diagnostics = false;
    let mut probe = false;
    let mut arguments = env::args_os().skip(1);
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
            Some("--help" | "-h") => {
                println!(
                    "superflow-rust --config PATH [--peer NAME] [--diagnostics]\n\
                    Input and clipboard preview for an existing Go v2 profile.\n\
                    --probe runs a headless, loopback-only interoperability test."
                );
                return Ok(None);
            }
            _ => bail!("unknown argument; see --help"),
        }
    }
    let config = config.context("pass the existing Go profile with --config PATH")?;
    if let Some(name) = &peer {
        ensure!(config::valid_name(name), "invalid peer name");
    }
    Ok(Some(Args {
        config,
        peer,
        diagnostics,
        probe,
    }))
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
    let Some(args) = args()? else { return Ok(()) };
    let profile = config::Profile::load(&args.config)?;
    if args.probe {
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
    let input_enabled = profile.input;
    let (clipboard, clipboard_thread) = if profile.clipboard && !args.probe {
        let (bridge, thread) = clipboard::Bridge::start(shutdown.clone())?;
        (Some(bridge), Some(thread))
    } else {
        (None, None)
    };
    let (ready, started) = oneshot::channel();
    let worker = runtime.spawn({
        let input = input.clone();
        let stop = stop.clone();
        let shutdown = shutdown.clone();
        async move {
            if started.await.is_err() {
                return Ok(());
            }
            let result = session::run(profile, input, clipboard, shutdown, args.peer).await;
            stop.send_replace(true);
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
        run_native(input, shutdown, args.diagnostics, ready)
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

#[cfg(target_os = "linux")]
fn run_native(
    input: input::Shared,
    stop: watch::Receiver<bool>,
    diagnostics: bool,
    ready: oneshot::Sender<()>,
) -> Result<()> {
    linux::run(input, stop, diagnostics, ready)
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
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("SuperFlow Rust preview: {err:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
