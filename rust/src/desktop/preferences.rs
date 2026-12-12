use crate::settings;
use serde::Deserialize;
use std::{fs::File, io::Read, path::Path};

#[derive(Clone, Copy, Default, PartialEq)]
pub enum Language {
    #[default]
    System,
    English,
    Chinese,
}

impl Language {
    pub fn from_code(code: &str) -> Self {
        match code.trim() {
            "en" => Self::English,
            "zh-CN" | "zh-Hans" => Self::Chinese,
            _ => Self::System,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::English => "en",
            Self::Chinese => "zh-Hans",
        }
    }

    pub fn chinese(self) -> bool {
        match self {
            Self::System => sys_locale::get_locale().is_some_and(|locale| locale.starts_with("zh")),
            Self::English => false,
            Self::Chinese => true,
        }
    }
}

#[derive(Default, Deserialize)]
pub struct Legacy {
    #[serde(rename = "interface-language")]
    pub language: Option<String>,
    #[serde(rename = "start-sharing")]
    pub resume: Option<bool>,
    #[serde(rename = "close-to-tray")]
    pub close_to_tray: Option<bool>,
}

impl Legacy {
    pub fn for_profile(path: &Path) -> Self {
        if !settings::default_path().is_ok_and(|default| path == default) {
            return Self::default();
        }
        #[cfg(target_os = "macos")]
        let base = path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(|base| base.join("Preferences"));
        #[cfg(not(target_os = "macos"))]
        let base = path.parent().and_then(Path::parent).map(Path::to_path_buf);
        base.and_then(|base| {
            File::open(base.join("fyne/app.superflow.desktop/preferences.json")).ok()
        })
        .and_then(|file| serde_json::from_reader(file.take(65536)).ok())
        .unwrap_or_default()
    }
}
