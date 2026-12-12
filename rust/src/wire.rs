use crate::config::{Screen, valid_id, valid_name};
use anyhow::{Result, ensure};
use bytes::{BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u8 = 2;
pub const ALPN: &[u8] = b"superflow/2";
pub const CLIPBOARD_STREAM: u8 = 2;
pub const MAX_FRAME: usize = 1 << 20;
const MOTION: u8 = 1;
const AUDIO: u8 = 2;
const AUDIO_HEADER: usize = 11;
pub const PCM_SAMPLES: usize = 240 * 2;
pub const PCM_BYTES: usize = PCM_SAMPLES * 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioChannel {
    System = 1,
    Microphone = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCodec {
    Pcm = 1,
    Opus = 2,
}

impl AudioCodec {
    pub fn samples(self) -> usize {
        match self {
            Self::Pcm => PCM_SAMPLES,
            Self::Opus => PCM_SAMPLES * 2,
        }
    }

    fn valid_payload(self, length: usize) -> bool {
        match self {
            Self::Pcm => length == PCM_BYTES,
            Self::Opus => (1..=1000).contains(&length),
        }
    }
}

pub struct AudioPacket {
    pub channel: AudioChannel,
    pub codec: AudioCodec,
    pub sequence: u64,
    pub payload: Bytes,
}

impl AudioPacket {
    pub fn read(packet: Bytes) -> Option<Self> {
        if packet.len() < AUDIO_HEADER || packet[0] != AUDIO {
            return None;
        }
        let channel = match packet[1] {
            1 => AudioChannel::System,
            2 => AudioChannel::Microphone,
            _ => return None,
        };
        let codec = match packet[2] {
            1 => AudioCodec::Pcm,
            2 => AudioCodec::Opus,
            _ => return None,
        };
        codec
            .valid_payload(packet.len() - AUDIO_HEADER)
            .then(|| Self {
                channel,
                codec,
                sequence: u64::from_be_bytes(
                    packet[3..AUDIO_HEADER].try_into().expect("audio header"),
                ),
                payload: packet.slice(AUDIO_HEADER..),
            })
    }

    pub fn encode(
        channel: AudioChannel,
        codec: AudioCodec,
        sequence: u64,
        payload: &[u8],
    ) -> Result<Bytes> {
        ensure!(
            codec.valid_payload(payload.len()),
            "invalid audio payload length"
        );
        let mut packet = BytesMut::with_capacity(AUDIO_HEADER + payload.len());
        packet.put_u8(AUDIO);
        packet.put_u8(channel as u8);
        packet.put_u8(codec as u8);
        packet.put_u64(sequence);
        packet.extend_from_slice(payload);
        Ok(packet.freeze())
    }
}

#[derive(Serialize, Deserialize)]
pub struct Hello {
    pub version: u8,
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token: String,
    #[serde(default)]
    pub codecs: Vec<String>,
    #[serde(default)]
    pub focus_ack: bool,
    #[serde(default)]
    pub peer_input: bool,
    #[serde(default)]
    pub window: bool,
    #[serde(default)]
    pub window_browser: bool,
    #[serde(default)]
    pub window_scopes: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub screen_pair: Vec<Screen>,
}

impl Hello {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == VERSION
                && valid_id(&self.id)
                && valid_name(&self.name)
                && self.codecs.len() <= 2
                && self
                    .codecs
                    .iter()
                    .all(|c| matches!(c.as_str(), "pcm" | "opus")),
            "invalid SuperFlow v2 hello"
        );
        Ok(())
    }
}

pub const MAX_CLIPBOARD_TEXT: usize = MAX_FRAME - 128;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClipboardText {
    pub text: String,
}

impl ClipboardText {
    pub fn checked(text: String) -> Option<Self> {
        if text.len() > MAX_CLIPBOARD_TEXT {
            return None;
        }
        let value = Self { text };
        (serde_json::to_vec(&value).ok()?.len() <= MAX_FRAME).then_some(value)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Focus,
    Blur,
    Move,
    FocusAck,
    FocusDenied,
    Key,
    Button,
    Scroll,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: Kind,
    #[serde(default)]
    pub epoch: u64,
    #[serde(default)]
    pub sequence: u64,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub key: u16,
    #[serde(default)]
    pub button: u8,
    #[serde(default)]
    pub down: bool,
    #[serde(default)]
    pub dx: f64,
    #[serde(default)]
    pub dy: f64,
}

impl Event {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            epoch: 0,
            sequence: 0,
            x: 0.0,
            y: 0.0,
            key: 0,
            button: 0,
            down: false,
            dx: 0.0,
            dy: 0.0,
        }
    }

    pub fn at(mut self, x: f64, y: f64) -> Self {
        self.x = x;
        self.y = y;
        self
    }

    pub fn validate(self) -> Result<Self> {
        ensure!(
            (0.0..=1.0).contains(&self.x) && (0.0..=1.0).contains(&self.y),
            "invalid pointer position"
        );
        match self.kind {
            Kind::Key => ensure!((4..=231).contains(&self.key), "invalid HID usage"),
            Kind::Button => ensure!((1..=5).contains(&self.button), "invalid button"),
            Kind::Scroll => ensure!(
                self.dx.abs() <= 120.0 && self.dy.abs() <= 120.0,
                "invalid scroll"
            ),
            Kind::FocusAck | Kind::FocusDenied => ensure!(self.epoch != 0, "invalid focus reply"),
            _ => {}
        }
        Ok(self)
    }

    pub fn motion(self) -> [u8; 21] {
        let mut b = [0; 21];
        b[0] = MOTION;
        b[1..9].copy_from_slice(&self.epoch.to_be_bytes());
        b[9..17].copy_from_slice(&self.sequence.to_be_bytes());
        b[17..19].copy_from_slice(&((self.x * 65535.0).round() as u16).to_be_bytes());
        b[19..21].copy_from_slice(&((self.y * 65535.0).round() as u16).to_be_bytes());
        b
    }

    pub fn read_motion(b: &[u8]) -> Option<Self> {
        if b.len() != 21 || b[0] != MOTION {
            return None;
        }
        let mut e = Self::new(Kind::Move);
        e.epoch = u64::from_be_bytes(b[1..9].try_into().ok()?);
        e.sequence = u64::from_be_bytes(b[9..17].try_into().ok()?);
        e.x = f64::from(u16::from_be_bytes(b[17..19].try_into().ok()?)) / 65535.0;
        e.y = f64::from(u16::from_be_bytes(b[19..21].try_into().ok()?)) / 65535.0;
        Some(e)
    }
}

pub async fn read<T: DeserializeOwned>(r: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let size = r.read_u32().await? as usize;
    ensure!((1..=MAX_FRAME).contains(&size), "invalid frame length");
    let mut bytes = vec![0; size];
    r.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub async fn write(w: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_FRAME, "frame too large");
    w.write_u32(bytes.len() as u32).await?;
    w.write_all(&bytes).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_go_motion_datagram() {
        let bytes = [
            1, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 6, 128, 0, 255, 255,
        ];
        let e = Event::read_motion(&bytes).unwrap();
        assert_eq!((e.epoch, e.sequence, e.y), (5, 6, 1.0));
        assert_eq!(e.motion(), bytes);
    }
}
