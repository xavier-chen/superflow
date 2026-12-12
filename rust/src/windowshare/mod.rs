use anyhow::{Context, Result, bail, ensure};
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use tokio::{io::AsyncReadExt, sync::Semaphore, task::JoinSet, time};

mod x11;

const STREAM: u8 = 3;
const OFFER: u8 = 1;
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

#[derive(Clone)]
pub struct Service {
    capture: Arc<Semaphore>,
}

impl Service {
    pub fn new(enabled: bool) -> Option<Self> {
        (enabled && x11::available()).then(|| Self {
            capture: Arc::new(Semaphore::new(1)),
        })
    }

    pub async fn accept(&self, connection: &Connection) -> Result<()> {
        let mut streams = JoinSet::new();
        loop {
            let (send, receive) = tokio::select! {
                _ = streams.join_next(), if !streams.is_empty() => continue,
                stream = connection.accept_bi() => stream?,
            };
            if streams.len() < 4 {
                let service = self.clone();
                streams.spawn(async move {
                    if let Err(error) = service.handle(send, receive).await {
                        eprintln!("window share ended: {error}");
                    }
                });
            }
        }
    }

    async fn handle(&self, mut send: SendStream, mut receive: RecvStream) -> Result<()> {
        ensure!(
            time::timeout(Duration::from_secs(4), receive.read_u8()).await?? == STREAM,
            "unknown feature stream"
        );
        let (part, body) = read_part(&mut receive, Duration::from_secs(4)).await?;
        if part != BROWSE {
            return send_status(&mut send, "unavailable").await;
        }
        let kind = match serde_json::from_slice::<serde_json::Value>(&body)? {
            serde_json::Value::Bool(true) => TargetKind::All,
            serde_json::Value::String(kind) if kind == "window" => TargetKind::Window,
            serde_json::Value::String(kind) if kind == "display" => TargetKind::Display,
            _ => bail!("invalid screen sharing source type"),
        };
        let Ok(_permit) = self.capture.try_acquire() else {
            return send_status(&mut send, "busy").await;
        };
        self.share_x11(kind, send, receive).await
    }

    async fn share_x11(
        &self,
        kind: TargetKind,
        mut send: SendStream,
        mut receive: RecvStream,
    ) -> Result<()> {
        use std::sync::Mutex;
        use tokio::{sync::watch, task::spawn_blocking};

        let (source, targets) = match spawn_blocking(move || x11::Desktop::list(kind)).await? {
            Ok(desktop) => desktop,
            Err(_) => return send_status(&mut send, "unavailable").await,
        };
        send_json(&mut send, TARGETS, &targets).await?;
        if targets.is_empty() {
            send.finish()?;
            return Ok(());
        }
        let (part, body) = read_part(&mut receive, Duration::from_secs(75)).await?;
        ensure!(part == TARGET, "expected selected screen sharing target");
        let request: Request = serde_json::from_slice(&body)?;
        ensure!(
            request.id != 0 && (!request.resize || request.control),
            "invalid screen sharing selection"
        );
        let Some(target) = targets.into_iter().find(|target| target.id == request.id) else {
            return send_status(&mut send, "closed").await;
        };
        if request.resize && target.whole {
            return send_status(&mut send, "declined").await;
        }
        let offer = Offer {
            title: if target.whole {
                "Entire display".into()
            } else {
                target.title.clone()
            },
            desktop: target.whole,
            control: false,
            resize: false,
        };
        let source = match spawn_blocking(move || source.open(target)).await? {
            Ok(source) => source,
            Err(_) => return send_status(&mut send, "closed").await,
        };
        send_json(&mut send, OFFER, &offer).await?;
        let first = read_command(&mut receive, Duration::from_secs(50)).await?;
        let Some(initial) = first.viewport.filter(|_| first.kind == "view") else {
            return Ok(());
        };
        let (view, mut viewport) = watch::channel(initial);
        let input = async {
            loop {
                let command = read_command(&mut receive, Duration::from_secs(5)).await?;
                match command.kind.as_str() {
                    "view" => {
                        view.send_replace(command.viewport.expect("validated view"));
                    }
                    "decline" => return Ok(()),
                    _ => {}
                }
            }
        };
        let frames = async {
            let source = Arc::new(Mutex::new(source));
            let mut tick = time::interval(Duration::from_millis(1000 / 30));
            tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            let mut layout: Option<Layout> = None;
            let mut state = None;
            let mut last_status = time::Instant::now();
            loop {
                tick.tick().await;
                let view = *viewport.borrow_and_update();
                let next = source.clone();
                let result =
                    spawn_blocking(move || next.lock().expect("X11 capture").frame(view)).await??;
                let Some(x11::VideoFrame { size, picture }) = result else {
                    if state != Some("hidden") || last_status.elapsed() >= Duration::from_secs(1) {
                        send_json(&mut send, STATUS, &"hidden").await?;
                        state = Some("hidden");
                        last_status = time::Instant::now();
                    }
                    continue;
                };
                if layout.is_none_or(|layout| (layout.width, layout.height) != size) {
                    let epoch = layout.map_or(1, |previous| previous.epoch + 1);
                    let next = Layout {
                        epoch,
                        width: size.0,
                        height: size.1,
                    };
                    send_json(&mut send, LAYOUT, &next).await?;
                    layout = Some(next);
                }
                if state != Some("active") {
                    send_json(&mut send, STATUS, &"active").await?;
                    state = Some("active");
                }
                write_part(&mut send, VIDEO, &picture).await?;
            }
        };
        tokio::select! {
            result = input => result,
            result = frames => result,
        }
    }
}

#[derive(Clone, Copy)]
enum TargetKind {
    All,
    Window,
    Display,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SourceInfo {
    #[serde(rename = "ID")]
    id: u32,
    title: String,
    whole: bool,
    #[serde(skip)]
    pid: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Request {
    #[serde(rename = "ID")]
    id: u32,
    #[serde(default)]
    control: bool,
    #[serde(default)]
    resize: bool,
}

#[derive(Serialize)]
struct Offer {
    title: String,
    desktop: bool,
    control: bool,
    resize: bool,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Layout {
    epoch: u64,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Viewport {
    width: u32,
    height: u32,
    pixel_width: u32,
    pixel_height: u32,
    native: bool,
}

impl Viewport {
    fn valid(self) -> bool {
        (64..=8192).contains(&self.width)
            && (64..=8192).contains(&self.height)
            && (64..=16384).contains(&self.pixel_width)
            && (64..=16384).contains(&self.pixel_height)
    }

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

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Command {
    kind: String,
    // Go includes a zero-value Viewport with non-view commands.
    viewport: Option<Viewport>,
}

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
    Ok(command)
}

fn limit(kind: u8) -> usize {
    match kind {
        VIDEO => MAX_VIDEO,
        TARGETS => 64 << 10,
        _ => 4096,
    }
}

async fn read_part(stream: &mut RecvStream, timeout: Duration) -> Result<(u8, Vec<u8>)> {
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

async fn write_part(stream: &mut SendStream, kind: u8, body: &[u8]) -> Result<()> {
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

async fn send_json<T: Serialize>(stream: &mut SendStream, kind: u8, value: &T) -> Result<()> {
    write_part(stream, kind, &serde_json::to_vec(value)?).await
}

async fn send_status(stream: &mut SendStream, status: &str) -> Result<()> {
    send_json(stream, STATUS, &status).await?;
    stream.finish()?;
    Ok(())
}
