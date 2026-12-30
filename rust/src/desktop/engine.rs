use crate::{config::Screen, relay};
use anyhow::{Context, Result};
use eframe::egui;
use std::{
    collections::{BTreeSet, HashMap},
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

pub struct Engine {
    process: Child,
    incoming: Receiver<String>,
    pub peers: BTreeSet<String>,
    pub node_layout: Option<[Screen; 2]>,
    pub last_error: Option<String>,
    pub input_warning: Option<String>,
    viewer: Option<relay::Access>,
    viewer_access: Receiver<relay::Access>,
    offers: Receiver<u64>,
    stats_updates: Receiver<relay::PeerStats>,
    pub stats: HashMap<String, Counters>,
}

pub struct Counters {
    sampled: Instant,
    report: relay::PeerStats,
    pub send_rate: f64,
    pub receive_rate: f64,
}

impl Counters {
    pub fn latency(&self) -> f64 {
        self.report.rtt_ms
    }
}

impl Engine {
    pub fn start(path: &Path, context: egui::Context) -> Result<Self> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("run")
            .arg("--config")
            .arg(path)
            .arg("--parent-watch")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut process = command.spawn().context("start SuperFlow sharing")?;
        let output = process.stderr.take().context("read SuperFlow status")?;
        let viewer_output = process
            .stdout
            .take()
            .context("read local viewer settings")?;
        let (send, incoming) = mpsc::sync_channel(128);
        let (access, viewer_access) = mpsc::sync_channel(1);
        let (stats, stats_updates) = mpsc::sync_channel(128);
        let (offer, offers) = mpsc::sync_channel(4);
        let viewer_context = context.clone();
        std::thread::Builder::new()
            .name("superflow-viewer-access".into())
            .spawn(move || {
                for line in BufReader::new(viewer_output)
                    .lines()
                    .map_while(std::result::Result::ok)
                {
                    if let Some(json) = line.strip_prefix("viewer ")
                        && let Ok(settings) = serde_json::from_str(json)
                    {
                        let _ = access.try_send(settings);
                        viewer_context.request_repaint();
                    } else if let Some(json) = line.strip_prefix("peer ")
                        && let Ok(report) = serde_json::from_str(json)
                    {
                        let _ = stats.try_send(report);
                        viewer_context.request_repaint();
                    } else if let Some(id) = line
                        .strip_prefix("window ")
                        .and_then(|id| id.parse::<u64>().ok())
                    {
                        let _ = offer.try_send(id);
                        viewer_context.request_repaint();
                    }
                }
            })?;
        std::thread::Builder::new()
            .name("superflow-status".into())
            .spawn(move || {
                for line in BufReader::new(output).lines() {
                    let Ok(line) = line else { break };
                    if send.send(line).is_err() {
                        break;
                    }
                    context.request_repaint();
                }
                context.request_repaint();
            })?;
        Ok(Self {
            process,
            incoming,
            peers: BTreeSet::new(),
            node_layout: None,
            last_error: None,
            input_warning: None,
            viewer: None,
            viewer_access,
            offers,
            stats_updates,
            stats: HashMap::new(),
        })
    }

    pub fn update(&mut self) -> Result<bool> {
        if let Ok(access) = self.viewer_access.try_recv() {
            self.viewer = Some(access);
        }
        for id in self.offers.try_iter() {
            let result = (|| {
                let viewer = self
                    .viewer
                    .as_ref()
                    .context("incoming viewer is starting")?;
                let mut child = Self::window_process("window-accept")?;
                child.env(
                    relay::REQUEST_ENV,
                    serde_json::to_string(&viewer.accept(id))?,
                );
                start_viewer(&mut child)
            })();
            if let Err(error) = result {
                self.last_error = Some(error.to_string());
            }
        }
        for report in self.stats_updates.try_iter() {
            let sampled = Instant::now();
            let (send_rate, receive_rate) =
                self.stats.get(&report.name).map_or((0.0, 0.0), |before| {
                    let span = sampled
                        .duration_since(before.sampled)
                        .as_secs_f64()
                        .max(0.1);
                    (
                        report.sent.saturating_sub(before.report.sent) as f64 / span,
                        report.received.saturating_sub(before.report.received) as f64 / span,
                    )
                });
            self.stats.insert(
                report.name.clone(),
                Counters {
                    sampled,
                    report,
                    send_rate,
                    receive_rate,
                },
            );
        }
        for line in self.incoming.try_iter() {
            if let Some(rest) = line.strip_prefix("peer connected: ")
                && let Some((name, _)) = rest.rsplit_once("; layout: ")
            {
                self.peers.insert(name.to_owned());
            } else if let Some(json) = line.strip_prefix("node layout: ") {
                self.node_layout = serde_json::from_str(json).ok();
            } else if let Some(name) = line.strip_prefix("peer disconnected: ") {
                self.peers.remove(name);
                self.stats.remove(name);
                self.node_layout = None;
            } else if let Some(message) = line.strip_prefix("SuperFlow: ") {
                self.last_error = Some(message.to_owned());
            } else if let Some(message) = line.strip_prefix("input unavailable: ") {
                self.input_warning = Some(message.to_owned());
            }
        }
        Ok(self.process.try_wait()?.is_none())
    }

    pub fn focus(&mut self, name: &str) -> Result<()> {
        self.send(&serde_json::json!({ "focus": name }))
    }

    pub fn set_gain(&mut self, device: &str, gain: f64, save: bool) -> Result<()> {
        self.send(&serde_json::json!({ "device": device, "gain": gain, "save": save }))
    }

    pub fn stop_screen(&mut self) -> Result<()> {
        self.send(&serde_json::json!({ "stop_screen": true }))
    }

    fn send(&mut self, message: &impl serde::Serialize) -> Result<()> {
        let input = self
            .process
            .stdin
            .as_mut()
            .context("sharing process is unavailable")?;
        serde_json::to_writer(&mut *input, message)?;
        input.write_all(b"\n")?;
        Ok(())
    }

    pub fn window_command(&self, peer: &str, command: &str, kind: &str) -> Result<Command> {
        let access = self
            .viewer
            .as_ref()
            .context("the local window viewer is starting")?;
        let mut child = Self::window_process(command)?;
        child.arg("--kind").arg(kind).env(
            relay::REQUEST_ENV,
            serde_json::to_string(&access.request(peer.to_owned()))?,
        );
        Ok(child)
    }

    pub fn window_process(command: &str) -> Result<Command> {
        let mut child = Command::new(std::env::current_exe()?);
        child.arg(command).stdin(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt as _;
            child.creation_flags(0x0800_0000);
        }
        Ok(child)
    }
}

pub fn start_viewer(command: &mut Command) -> Result<()> {
    let mut child = command.spawn()?;
    std::thread::Builder::new()
        .name("superflow-viewer".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

impl Drop for Engine {
    fn drop(&mut self) {
        // Closing stdin asks the engine to release forwarded input and stop.
        self.process.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if self.process.try_wait().is_ok_and(|status| status.is_some()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
