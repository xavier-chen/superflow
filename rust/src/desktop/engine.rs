use anyhow::{Context, Result};
use eframe::egui;
use std::{
    collections::BTreeSet,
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
    pub last_error: Option<String>,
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
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut process = command.spawn().context("start SuperFlow sharing")?;
        let output = process.stderr.take().context("read SuperFlow status")?;
        let (send, incoming) = mpsc::sync_channel(128);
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
            last_error: None,
        })
    }

    pub fn update(&mut self) -> Result<bool> {
        for line in self.incoming.try_iter() {
            if let Some(rest) = line.strip_prefix("peer connected: ")
                && let Some((name, _)) = rest.rsplit_once("; layout: ")
            {
                self.peers.insert(name.to_owned());
            } else if let Some(name) = line.strip_prefix("peer disconnected: ") {
                self.peers.remove(name);
            } else if let Some(message) = line.strip_prefix("SuperFlow Rust preview: ") {
                self.last_error = Some(message.to_owned());
            }
        }
        Ok(self.process.try_wait()?.is_none())
    }

    pub fn focus(&mut self, name: &str) -> Result<()> {
        let input = self
            .process
            .stdin
            .as_mut()
            .context("sharing process is unavailable")?;
        serde_json::to_writer(&mut *input, &serde_json::json!({ "focus": name }))?;
        input.write_all(b"\n")?;
        Ok(())
    }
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
