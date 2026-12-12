#[cfg(target_os = "macos")]
use super::mac_capture as platform;
#[cfg(target_os = "linux")]
use super::x11 as platform;
use super::*;
use anyhow::bail;
use quinn::Connection;
use std::sync::Arc;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, watch},
    task::spawn_blocking,
};
#[derive(Clone)]
pub struct Service {
    capture: Arc<Semaphore>,
    input: bool,
    stop: watch::Receiver<u64>,
}

impl Service {
    pub fn new(enabled: bool, input: bool, stop: watch::Receiver<u64>) -> Option<Self> {
        (enabled && platform::available()).then(|| Self {
            capture: Arc::new(Semaphore::new(1)),
            input: input && platform::can_control(),
            stop,
        })
    }

    pub(crate) async fn browse(
        &self,
        mut send: SendStream,
        mut receive: RecvStream,
        body: Vec<u8>,
    ) -> Result<()> {
        if !platform::permitted() {
            return send_status(&mut send, "permission").await;
        }
        let kind = match serde_json::from_slice::<serde_json::Value>(&body)? {
            serde_json::Value::Bool(true) => TargetKind::All,
            serde_json::Value::String(kind) if kind == "window" => TargetKind::Window,
            serde_json::Value::String(kind) if kind == "display" => TargetKind::Display,
            _ => bail!("invalid screen sharing source type"),
        };
        let Ok(permit) = self.capture.clone().try_acquire_owned() else {
            return send_status(&mut send, "busy").await;
        };
        let (source, targets) = match spawn_blocking(move || platform::Desktop::list(kind)).await? {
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
        let opened = self.open(source, targets, request, permit).await;
        match opened {
            Ok((source, offer)) => self.stream(source, offer, send, receive).await,
            Err(error) => send_status(&mut send, error).await,
        }
    }

    pub(crate) fn list(kind: &str) -> Result<Vec<SourceInfo>> {
        ensure!(
            platform::available(),
            "screen capture is unavailable in this session"
        );
        ensure!(
            platform::permitted(),
            "allow SuperFlow in Screen & System Audio Recording"
        );
        Ok(platform::Desktop::list(target_kind(kind)?)?.1)
    }

    pub(crate) async fn push(&self, connection: &Connection, push: Push) -> Result<()> {
        ensure!(
            platform::permitted(),
            "allow SuperFlow in Screen & System Audio Recording"
        );
        let permit = self
            .capture
            .clone()
            .try_acquire_owned()
            .context("this device is already sharing")?;
        let kind = target_kind(&push.kind)?;
        let (desktop, targets) = spawn_blocking(move || platform::Desktop::list(kind)).await??;
        let (source, offer) = self
            .open(desktop, targets, push.request, permit)
            .await
            .map_err(|reason| anyhow::anyhow!("could not share the selected source ({reason})"))?;
        let (mut send, receive) =
            time::timeout(Duration::from_secs(4), connection.open_bi()).await??;
        send.write_u8(STREAM).await?;
        self.stream(source, offer, send, receive).await
    }

    async fn open(
        &self,
        desktop: platform::Desktop,
        targets: Vec<SourceInfo>,
        request: Request,
        permit: OwnedSemaphorePermit,
    ) -> Result<(platform::Source, Offer), &'static str> {
        if request.id == 0 || (request.resize && !request.control) {
            return Err("declined");
        }
        let Some(target) = targets.into_iter().find(|target| target.id == request.id) else {
            return Err("closed");
        };
        if request.resize && target.whole {
            return Err("declined");
        }
        let offer = Offer {
            title: if target.whole {
                "Entire display".into()
            } else {
                target.title.clone()
            },
            desktop: target.whole,
            control: self.input && request.control,
            resize: self.input && request.resize,
        };
        let source = spawn_blocking(move || desktop.open(target, permit))
            .await
            .map_err(|_| "closed")?
            .map_err(|_| "closed")?;
        Ok((source, offer))
    }

    async fn stream(
        &self,
        source: platform::Source,
        offer: Offer,
        send: SendStream,
        receive: RecvStream,
    ) -> Result<()> {
        let mut stop = self.stop.clone();
        stop.borrow_and_update();
        tokio::select! {
            result = Self::serve(source, offer, send, receive) => result,
            _ = stop.changed() => Ok(()),
        }
    }

    async fn serve(
        source: platform::Source,
        offer: Offer,
        mut send: SendStream,
        mut receive: RecvStream,
    ) -> Result<()> {
        use std::sync::Mutex;

        send.set_priority(-10)?;
        send_json(&mut send, OFFER, &offer).await?;
        let first = read_command(&mut receive, Duration::from_secs(50)).await?;
        let Some(initial) = first.viewport.filter(|_| first.kind == "view") else {
            return Ok(());
        };
        let (view, mut viewport) = watch::channel(initial);
        let (display, displayed) = watch::channel::<Option<(u64, platform::Bounds)>>(None);
        let source = Arc::new(Mutex::new(source));
        if offer.control {
            let source = source.clone();
            spawn_blocking(move || source.lock().expect("shared source").activate()).await??;
        }
        let input = async {
            loop {
                let command = read_command(&mut receive, Duration::from_secs(5)).await?;
                match command.kind.as_str() {
                    "view" => {
                        let viewport = command.viewport.expect("validated view");
                        if *view.borrow() != viewport {
                            display.send_replace(None);
                            let source = source.clone();
                            spawn_blocking(move || source.lock().expect("shared source").release())
                                .await?;
                            view.send_replace(viewport);
                        }
                    }
                    "release" => {
                        let source = source.clone();
                        spawn_blocking(move || source.lock().expect("shared source").release())
                            .await?;
                    }
                    "input" if offer.control => {
                        let visible = *displayed.borrow();
                        if let Some((epoch, bounds)) = visible
                            && command.epoch == epoch
                        {
                            let event = command.input.expect("validated input");
                            let source = source.clone();
                            spawn_blocking(move || {
                                source.lock().expect("shared source").inject(event, bounds)
                            })
                            .await??;
                        }
                    }
                    "decline" => return Ok(()),
                    _ => {}
                }
            }
        };
        let frames = async {
            let mut tick = time::interval(Duration::from_millis(1000 / 30));
            tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            let mut layout: Option<Layout> = None;
            let mut state = None;
            let mut last_status = time::Instant::now();
            let mut previous_view = None;
            let mut previous_bounds = None;
            loop {
                tick.tick().await;
                let view = *viewport.borrow_and_update();
                let next = source.clone();
                let viewport_changed = previous_view.replace(view) != Some(view);
                let resize = offer.resize && !view.native && viewport_changed;
                let result = spawn_blocking(move || {
                    let mut source = next.lock().expect("shared source");
                    if resize {
                        source.resize(view.width, view.height)?;
                    }
                    source.frame(view, offer.control)
                })
                .await??;
                let Some(platform::VideoFrame {
                    size,
                    picture,
                    bounds,
                    focused,
                }) = result
                else {
                    display.send_replace(None);
                    previous_bounds = None;
                    if state != Some("hidden") || last_status.elapsed() >= Duration::from_secs(1) {
                        send_json(&mut send, STATUS, &"hidden").await?;
                        state = Some("hidden");
                        last_status = time::Instant::now();
                    }
                    continue;
                };
                if viewport_changed
                    || previous_bounds != Some(bounds)
                    || layout.is_none_or(|layout| (layout.width, layout.height) != size)
                {
                    display.send_replace(None);
                    let epoch = layout.map_or(1, |previous| previous.epoch + 1);
                    let next = Layout {
                        epoch,
                        width: size.0,
                        height: size.1,
                    };
                    send_json(&mut send, LAYOUT, &next).await?;
                    layout = Some(next);
                    previous_bounds = Some(bounds);
                }
                let next_state = if focused { "active" } else { "focus" };
                if state != Some(next_state) {
                    send_json(&mut send, STATUS, &next_state).await?;
                    state = Some(next_state);
                }
                write_part(&mut send, VIDEO, &picture).await?;
                if !viewport.has_changed().unwrap_or(false) {
                    display.send_replace(Some((layout.expect("published layout").epoch, bounds)));
                }
            }
        };
        tokio::select! {
            result = input => result,
            result = frames => result,
        }
    }
}

fn target_kind(kind: &str) -> Result<TargetKind> {
    match kind {
        "window" => Ok(TargetKind::Window),
        "display" => Ok(TargetKind::Display),
        _ => bail!("invalid screen sharing source type"),
    }
}
