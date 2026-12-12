use super::primary;
use crate::config::Profile;
use eframe::egui;
#[cfg(target_os = "linux")]
use std::fs;
use std::path::PathBuf;

pub struct Advanced {
    devices: String,
    width: i32,
    height: i32,
}

impl Advanced {
    pub fn new(profile: &Profile) -> Self {
        Self {
            devices: profile
                .input_devices
                .iter()
                .map(|path| path.to_string_lossy())
                .collect::<Vec<_>>()
                .join("\n"),
            width: profile.screen_width,
            height: profile.screen_height,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, zh: bool) -> (bool, bool) {
        let mut open = true;
        let mut save = false;
        egui::Window::new(if zh {
            "高级输入设置"
        } else {
            "Advanced input settings"
        })
        .collapsible(false)
        .open(&mut open)
        .show(ctx, |ui| {
            ui.set_min_width(380.0);
            ui.label(if zh {
                "桌面尺寸"
            } else {
                "Desktop dimensions"
            });
            ui.horizontal(|ui| {
                ui.add(
                    egui::DragValue::new(&mut self.width)
                        .prefix("W ")
                        .range(0..=32768),
                );
                ui.add(
                    egui::DragValue::new(&mut self.height)
                        .prefix("H ")
                        .range(0..=32768),
                );
            });
            #[cfg(target_os = "linux")]
            {
                ui.add_space(8.0);
                ui.label(if zh {
                    "Wayland 输入设备（每行一个路径）"
                } else {
                    "Wayland input devices, one path per line"
                });
                ui.add(
                    egui::TextEdit::multiline(&mut self.devices)
                        .desired_width(f32::INFINITY)
                        .desired_rows(4),
                );
                if ui
                    .button(if zh {
                        "检测键盘和鼠标"
                    } else {
                        "Detect keyboard and mouse"
                    })
                    .clicked()
                {
                    self.devices = detect_devices()
                        .iter()
                        .map(|p| p.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("\n");
                }
            }
            ui.add_space(12.0);
            save = primary(ui, if zh { "保存" } else { "Save" }).clicked();
        });
        (open, save)
    }

    pub fn apply(self, profile: &mut Profile) {
        profile.screen_width = self.width;
        profile.screen_height = self.height;
        profile.input_devices = self
            .devices
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect();
    }
}

#[cfg(target_os = "linux")]
pub fn detect_devices() -> Vec<PathBuf> {
    let mut known = std::collections::HashSet::new();
    let mut paths = Vec::new();
    for directory in ["/dev/input/by-id", "/dev/input/by-path"] {
        let mut candidates: Vec<_> = fs::read_dir(directory)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|name| {
                        name.ends_with("-event-kbd") || name.ends_with("-event-mouse")
                    })
            })
            .collect();
        candidates.sort();
        paths.extend(
            candidates
                .into_iter()
                .filter(|path| path.canonicalize().is_ok_and(|device| known.insert(device))),
        );
    }
    paths.truncate(16);
    paths
}
