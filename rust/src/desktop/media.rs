use super::{
    engine::{Engine, start_viewer},
    primary,
};
use anyhow::{Context, Result, ensure};
use eframe::egui;
use serde::Deserialize;
use std::{
    process::{Child, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    #[serde(rename = "ID")]
    id: u32,
    title: String,
}

pub struct Picker {
    peer: String,
    sending: bool,
    control: bool,
    resize: bool,
    display: bool,
    pending: Option<Receiver<Result<Vec<Item>>>>,
    items: Vec<Item>,
    status: Option<String>,
}

impl Picker {
    pub fn new(peer: String, sending: bool) -> Self {
        Self {
            peer,
            sending,
            control: !sending,
            resize: !sending,
            display: false,
            pending: None,
            items: Vec::new(),
            status: None,
        }
    }

    fn refresh(&mut self, engine: &Engine, context: &egui::Context) -> Result<()> {
        let mut command = if self.sending {
            let mut command = Engine::window_process("window-list-local")?;
            command.arg("--kind").arg(self.kind());
            command
        } else {
            engine.window_command(&self.peer, "window-list", self.kind())?
        };
        let context = context.clone();
        let (send, pending) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("superflow-window-list".into())
            .spawn(move || {
                let result = (|| {
                    let output = command.output().context("query remote windows")?;
                    ensure!(
                        output.status.success(),
                        "{}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                    Ok(serde_json::from_slice::<Vec<Item>>(&output.stdout)?)
                })();
                let _ = send.send(result);
                context.request_repaint();
            })?;
        self.items.clear();
        self.status = None;
        self.pending = Some(pending);
        Ok(())
    }

    fn kind(&self) -> &'static str {
        if self.display { "display" } else { "window" }
    }

    pub fn show(
        &mut self,
        context: &egui::Context,
        engine: &Engine,
        zh: bool,
        active: &mut Option<Share>,
    ) -> bool {
        if let Some(pending) = &self.pending {
            match pending.try_recv() {
                Ok(Ok(items)) => {
                    self.items = items;
                    self.pending = None;
                    if self.items.is_empty() {
                        self.status = Some(
                            if zh {
                                "没有可共享的窗口或显示器"
                            } else {
                                "No sources available"
                            }
                            .into(),
                        );
                    }
                }
                Ok(Err(error)) => {
                    self.status = Some(error.to_string());
                    self.pending = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.status = Some(
                        if zh {
                            "无法读取远端窗口"
                        } else {
                            "Could not load remote windows"
                        }
                        .into(),
                    );
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let mut open = true;
        let mut refresh = self.pending.is_none() && self.items.is_empty() && self.status.is_none();
        let mut launch = None;
        let title = match (self.sending, zh) {
            (true, true) => "共享本机画面",
            (true, false) => "Share this screen",
            (false, true) => "远端窗口",
            (false, false) => "Remote windows",
        };
        egui::Window::new(title)
            .collapsible(false)
            .open(&mut open)
            .show(context, |ui| {
                ui.horizontal(|ui| {
                    let previous = self.peer.clone();
                    egui::ComboBox::from_id_salt("media peer")
                        .selected_text(&self.peer)
                        .show_ui(ui, |ui| {
                            for peer in &engine.peers {
                                ui.selectable_value(&mut self.peer, peer.clone(), peer);
                            }
                        });
                    refresh |= !self.sending && self.peer != previous;
                    refresh |= ui
                        .selectable_value(
                            &mut self.display,
                            false,
                            if zh { "窗口" } else { "Windows" },
                        )
                        .changed();
                    refresh |= ui
                        .selectable_value(
                            &mut self.display,
                            true,
                            if zh { "桌面" } else { "Displays" },
                        )
                        .changed();
                    refresh |= ui.button(if zh { "刷新" } else { "Refresh" }).clicked();
                });
                ui.checkbox(
                    &mut self.control,
                    if zh { "允许操作" } else { "Allow control" },
                );
                if !self.display {
                    ui.add_enabled(
                        self.control,
                        egui::Checkbox::new(
                            &mut self.resize,
                            if zh {
                                "让源窗口匹配查看尺寸"
                            } else {
                                "Match the source window to the viewer size"
                            },
                        ),
                    );
                }
                ui.add_space(10.0);
                if let Some(status) = &self.status {
                    ui.label(status);
                } else if self.pending.is_some() {
                    ui.spinner();
                }
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        for target in &self.items {
                            ui.horizontal(|ui| {
                                let name = if target.title.is_empty() {
                                    if zh { "整个桌面" } else { "Entire desktop" }
                                } else {
                                    &target.title
                                };
                                ui.label(name);
                                let label = match (self.sending, zh) {
                                    (true, true) => "共享",
                                    (true, false) => "Share",
                                    (false, true) => "打开",
                                    (false, false) => "Open",
                                };
                                if primary(ui, label).clicked() {
                                    launch = Some(target.id);
                                }
                            });
                        }
                    });
            });
        if refresh
            && open
            && let Err(error) = self.refresh(engine, context)
        {
            self.status = Some(error.to_string());
        }
        if let Some(id) = launch {
            let result = (|| {
                let action = if self.sending {
                    "window-share"
                } else {
                    "window-view"
                };
                let mut command = engine.window_command(&self.peer, action, self.kind())?;
                command.arg("--id").arg(id.to_string());
                if self.control {
                    command.arg("--control");
                    if !self.display && self.resize {
                        command.arg("--resize");
                    }
                }
                if self.sending {
                    ensure!(active.is_none(), "stop the current share first");
                    let child = command.stderr(Stdio::piped()).spawn()?;
                    *active = Some(Share(Some(child)));
                } else {
                    start_viewer(&mut command)?;
                }
                Ok::<_, anyhow::Error>(())
            })();
            match result {
                Ok(()) => return false,
                Err(error) => self.status = Some(error.to_string()),
            }
        }
        open
    }
}

pub struct Share(Option<Child>);

impl Share {
    pub fn finished(&mut self) -> Result<bool> {
        let Some(child) = &mut self.0 else {
            return Ok(true);
        };
        if child.try_wait()?.is_none() {
            return Ok(false);
        }
        let output = self.0.take().expect("finished share").wait_with_output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(true)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
