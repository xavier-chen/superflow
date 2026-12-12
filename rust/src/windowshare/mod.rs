#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::wire::{Event, Kind};
use anyhow::{Context, Result, ensure};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use quinn::RecvStream;
use quinn::{Connection, SendStream};
use serde::{Deserialize, Serialize};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use serde::{Deserializer, de};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time,
};

mod decoder;
mod viewer;
pub use viewer::cli;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod encoder;
#[cfg(target_os = "macos")]
mod mac_capture;
#[cfg(target_os = "macos")]
mod mac_control;
#[cfg(target_os = "macos")]
mod mac_video;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod sender;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
mod x11_image;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use sender::Service;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod unsupported;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub use unsupported::Service;

pub(crate) const STREAM: u8 = 3;
pub(crate) const OFFER: u8 = 1;
const COMMAND: u8 = 2;
const LAYOUT: u8 = 3;
const VIDEO: u8 = 4;
const STATUS: u8 = 5;
const BROWSE: u8 = 6;
const TARGETS: u8 = 7;
const TARGET: u8 = 8;
const MAX_VIDEO: usize = 4 << 20;
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u32 = 3840 * 2160;

#[derive(Clone, Copy)]
#[cfg(any(target_os = "linux", target_os = "macos"))]
enum TargetKind {
    All,
    Window,
    Display,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct SourceInfo {
    #[serde(rename = "ID")]
    id: u32,
    title: String,
    whole: bool,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[serde(skip)]
    pid: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct Request {
    #[serde(rename = "ID")]
    id: u32,
    #[serde(default)]
    control: bool,
    #[serde(default)]
    resize: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Push {
    pub kind: String,
    pub request: Request,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Offer {
    title: String,
    #[serde(default)]
    desktop: bool,
    #[serde(default)]
    control: bool,
    #[serde(default)]
    resize: bool,
}

impl Offer {
    fn validate(self) -> Result<Self> {
        ensure!(
            !self.title.trim().is_empty()
                && self.title.len() <= 512
                && (!self.resize || (self.control && !self.desktop)),
            "invalid screen sharing offer"
        );
        Ok(self)
    }
}

pub(crate) async fn read_offer(stream: &mut (impl AsyncRead + Unpin)) -> Result<Offer> {
    let (kind, body) = read_part(stream, Duration::from_secs(45)).await?;
    if kind == STATUS {
        return Err(viewer::remote_status(&body));
    }
    ensure!(kind == OFFER, "expected a screen sharing offer");
    serde_json::from_slice::<Offer>(&body)?.validate()
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Layout {
    epoch: u64,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
struct Viewport {
    width: u32,
    height: u32,
    pixel_width: u32,
    pixel_height: u32,
    native: bool,
}

impl Viewport {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn valid(self) -> bool {
        (64..=8192).contains(&self.width)
            && (64..=8192).contains(&self.height)
            && (64..=16384).contains(&self.pixel_width)
            && (64..=16384).contains(&self.pixel_height)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn fit(self, width: u16, height: u16) -> (u32, u32) {
        let (w, h) = (f64::from(width), f64::from(height));
        let mut scale = 1.0_f64;
        if !self.native {
            scale = scale
                .min(f64::from(self.pixel_width) / w)
                .min(f64::from(self.pixel_height) / h);
        }
        scale = scale
            .min(f64::from(MAX_SIDE) / w)
            .min(f64::from(MAX_SIDE) / h)
            .min((f64::from(MAX_PIXELS) / (w * h)).sqrt());
        (
            ((w * scale) as u32 & !1).max(2),
            ((h * scale) as u32 & !1).max(2),
        )
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Command {
    kind: String,
    // Go includes a zero-value Viewport with non-view commands.
    viewport: Option<Viewport>,
    #[serde(default)]
    epoch: u64,
    #[serde(default, deserialize_with = "window_input")]
    input: Option<Event>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn window_input<'de, D: Deserializer<'de>>(decoder: D) -> Result<Option<Event>, D::Error> {
    let input = Option::<serde_json::Value>::deserialize(decoder)?;
    input
        .filter(|input| input.get("type").and_then(|kind| kind.as_str()) != Some(""))
        .map(|input| serde_json::from_value(input).map_err(de::Error::custom))
        .transpose()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn read_command(stream: &mut RecvStream, timeout: Duration) -> Result<Command> {
    let (part, body) = read_part(stream, timeout).await?;
    ensure!(part == COMMAND, "expected screen sharing command");
    let command: Command = serde_json::from_slice(&body)?;
    ensure!(
        matches!(
            command.kind.as_str(),
            "view" | "ping" | "release" | "decline" | "input"
        ),
        "invalid screen sharing command"
    );
    ensure!(
        command.kind != "view" || command.viewport.is_some_and(Viewport::valid),
        "invalid viewport"
    );
    if command.kind == "input" {
        ensure!(command.epoch != 0, "invalid screen input epoch");
        let event = command
            .input
            .context("missing screen input event")?
            .validate()?;
        ensure!(
            matches!(
                event.kind,
                Kind::Move | Kind::Key | Kind::Button | Kind::Scroll
            ),
            "invalid screen input type"
        );
    }
    Ok(command)
}

fn limit(kind: u8) -> usize {
    match kind {
        VIDEO => MAX_VIDEO,
        TARGETS => 64 << 10,
        _ => 4096,
    }
}

async fn read_part(
    stream: &mut (impl AsyncRead + Unpin),
    timeout: Duration,
) -> Result<(u8, Vec<u8>)> {
    time::timeout(timeout, async {
        let kind = stream.read_u8().await?;
        let size = stream.read_u32().await? as usize;
        ensure!(
            (1..=limit(kind)).contains(&size),
            "invalid screen sharing frame size"
        );
        let mut body = vec![0; size];
        stream.read_exact(&mut body).await?;
        Ok((kind, body))
    })
    .await
    .context("screen sharing read timed out")?
}

async fn write_part(stream: &mut (impl AsyncWrite + Unpin), kind: u8, body: &[u8]) -> Result<()> {
    ensure!(
        (1..=limit(kind)).contains(&body.len()),
        "invalid screen sharing frame size"
    );
    let mut header = [0; 5];
    header[0] = kind;
    header[1..].copy_from_slice(&(body.len() as u32).to_be_bytes());
    time::timeout(Duration::from_secs(2), async {
        stream.write_all(&header).await?;
        stream.write_all(body).await
    })
    .await
    .context("screen sharing write timed out")??;
    Ok(())
}

pub(crate) async fn send_json<T: Serialize>(
    stream: &mut (impl AsyncWrite + Unpin),
    kind: u8,
    value: &T,
) -> Result<()> {
    write_part(stream, kind, &serde_json::to_vec(value)?).await
}

async fn send_status(stream: &mut SendStream, status: &str) -> Result<()> {
    send_json(stream, STATUS, &status).await?;
    stream.finish()?;
    Ok(())
}

pub(crate) async fn accept(
    connection: &Connection,
    capture: Option<&Service>,
    registry: Option<&crate::relay::Registry>,
) -> Result<()> {
    let mut streams = tokio::task::JoinSet::new();
    loop {
        let (mut send, mut receive) = tokio::select! {
            _ = streams.join_next(), if !streams.is_empty() => continue,
            stream = connection.accept_bi() => stream?,
        };
        if streams.len() >= 4 {
            continue;
        }
        let capture = capture.cloned();
        let registry = registry.cloned();
        streams.spawn(async move {
            let result: Result<()> = async {
                ensure!(
                    time::timeout(Duration::from_secs(4), receive.read_u8()).await?? == STREAM,
                    "unknown feature stream"
                );
                let (part, body) = read_part(&mut receive, Duration::from_secs(4)).await?;
                match (part, capture, registry) {
                    (BROWSE, Some(capture), _) => capture.browse(send, receive, body).await,
                    (OFFER, _, Some(registry)) => {
                        let offer = serde_json::from_slice::<Offer>(&body)?.validate()?;
                        registry.incoming(send, receive, offer).await
                    }
                    _ => send_status(&mut send, "unavailable").await,
                }
            }
            .await;
            if let Err(error) = result {
                eprintln!("window share ended: {error}");
            }
        });
    }
}
