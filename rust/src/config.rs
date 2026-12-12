use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Screen {
    pub name: String,
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Hub,
    Node,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioCodec {
    Auto,
    Pcm,
    #[default]
    Opus,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Audio {
    pub codec: AudioCodec,
    pub send_system: Vec<String>,
    pub send_microphone: Vec<String>,
    pub play_system: Vec<String>,
    pub play_microphone: Vec<String>,
    pub target: String,
    pub buffer_ms: u64,
    pub gains: HashMap<String, f64>,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            codec: AudioCodec::Opus,
            send_system: Vec::new(),
            send_microphone: Vec::new(),
            play_system: Vec::new(),
            play_microphone: Vec::new(),
            target: String::new(),
            buffer_ms: 40,
            gains: HashMap::new(),
        }
    }
}

// Keep transport credentials in the private profile and preserve extra Go settings.
#[derive(Deserialize, Serialize)]
pub struct Profile {
    #[serde(skip)]
    pub storage_path: Option<PathBuf>,
    pub version: u8,
    pub id: String,
    pub name: String,
    pub mode: Mode,
    pub listen: String,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub server_alternates: Vec<String>,
    pub secret: String,
    #[serde(rename = "server_certificate_sha256")]
    pub pin: String,
    #[serde(default, rename = "certificate_pem")]
    pub certificate: String,
    #[serde(default, rename = "private_key_pem")]
    pub private_key: String,
    pub input: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_devices: Vec<PathBuf>,
    #[serde(default)]
    pub screen_width: i32,
    #[serde(default)]
    pub screen_height: i32,
    #[serde(default)]
    pub clipboard: bool,
    #[serde(default)]
    pub auto_layout: bool,
    pub screens: Vec<Screen>,
    #[serde(default)]
    pub audio: Audio,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Profile {
    pub fn load(path: &Path) -> Result<Self> {
        let mut json = Vec::new();
        File::open(path)
            .with_context(|| format!("read profile {}", path.display()))?
            .take((1 << 20) + 1)
            .read_to_end(&mut json)?;
        ensure!(json.len() <= 1 << 20, "profile exceeds 1 MiB");
        let mut profile: Self = serde_json::from_slice(&json).context("invalid v2 profile")?;
        profile.validate()?;
        profile.storage_path = Some(path.into());
        Ok(profile)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(self.version == 2, "the preview requires a v2 Go profile");
        ensure!(
            valid_id(&self.id) && valid_name(&self.name),
            "invalid local identity"
        );
        ensure!(
            URL_SAFE_NO_PAD.decode(&self.secret)?.len() == 32,
            "invalid pairing secret"
        );
        if self.mode == Mode::Hub || !self.server.is_empty() {
            self.fingerprint()?;
        }
        ensure!(
            self.server_alternates.len() <= 15,
            "too many alternate addresses"
        );
        match self.mode {
            Mode::Hub => ensure!(
                valid_address(&self.listen, true)
                    && !self.certificate.is_empty()
                    && !self.private_key.is_empty(),
                "missing hub address or TLS identity"
            ),
            Mode::Node if !self.server.is_empty() => {
                ensure!(
                    valid_address(&self.server, false),
                    "invalid paired hub address"
                );
            }
            Mode::Node => {}
        }
        ensure!(
            self.server_alternates
                .iter()
                .all(|address| valid_address(address, false)),
            "invalid alternate hub address"
        );
        let mut names = HashSet::new();
        let mut positions = HashSet::new();
        for screen in &self.screens {
            ensure!(
                valid_name(&screen.name)
                    && names.insert(&screen.name)
                    && positions.insert((screen.x, screen.y)),
                "invalid screen layout"
            );
        }
        ensure!(
            names.contains(&self.name),
            "screen layout is missing the local computer"
        );
        ensure!(
            (10..=200).contains(&self.audio.buffer_ms),
            "invalid audio buffer"
        );
        ensure!(
            self.audio.gains.len() <= 64
                && self
                    .audio
                    .gains
                    .iter()
                    .all(|(name, gain)| valid_name(name) && (0.0..=2.0).contains(gain)),
            "invalid audio volume"
        );
        ensure!(
            self.mode != Mode::Hub
                || self.audio.send_microphone.is_empty()
                || !self.audio.target.is_empty(),
            "choose the paired device for the microphone before enabling it"
        );
        Ok(())
    }

    pub fn fingerprint(&self) -> Result<[u8; 32]> {
        hex::decode(&self.pin)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid pinned certificate fingerprint"))
    }
}

pub fn valid_address(address: &str, listener: bool) -> bool {
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    let host_valid =
        if let Some(bracketed) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            let ip = bracketed.split_once('%').map_or(bracketed, |(ip, _)| ip);
            ip.parse::<std::net::Ipv6Addr>().is_ok()
        } else {
            (listener || !host.is_empty())
                && host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        };
    host_valid && port.parse::<u16>().is_ok_and(|port| listener || port != 0)
}

pub fn valid_name(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 80 && !s.chars().any(char::is_control)
}

pub fn valid_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|byte| byte.is_ascii_hexdigit())
}
