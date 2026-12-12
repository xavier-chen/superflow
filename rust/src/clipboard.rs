use crate::wire::ClipboardText;
use std::{
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::sync::{broadcast, watch};

#[derive(Clone)]
pub struct Bridge {
    incoming: watch::Sender<Option<Change>>,
    changes: broadcast::Sender<Change>,
}

#[derive(Clone)]
pub struct Change {
    pub source: Option<Arc<str>>,
    pub text: Arc<ClipboardText>,
}

impl Bridge {
    pub fn start(stop: watch::Receiver<bool>) -> std::io::Result<(Self, JoinHandle<()>)> {
        let (incoming, receive) = watch::channel(None);
        let (changes, _) = broadcast::channel(4);
        let monitor = changes.clone();
        let handle = thread::Builder::new()
            .name("superflow-clipboard".into())
            .spawn(|| run(stop, receive, monitor))?;
        Ok((Self { incoming, changes }, handle))
    }

    pub fn apply(&self, source: Arc<str>, text: ClipboardText) {
        self.incoming.send_replace(Some(Change {
            source: Some(source),
            text: Arc::new(text),
        }));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        // A new session sees changes from the moment it connects. There is no
        // retained clipboard snapshot to send as part of the handshake.
        self.changes.subscribe()
    }
}

#[derive(Default)]
struct Observed {
    last: Option<Arc<ClipboardText>>,
    initialized: bool,
}

impl Observed {
    fn local(&mut self, next: Option<Arc<ClipboardText>>) -> Option<Arc<ClipboardText>> {
        let notify = self.initialized && self.last != next;
        self.initialized = true;
        self.last.clone_from(&next);
        next.filter(|_| notify)
    }

    fn received(&mut self, text: Arc<ClipboardText>) {
        self.last = Some(text);
        self.initialized = true;
    }
}

fn clipboard_text(board: &mut arboard::Clipboard) -> Option<Option<Arc<ClipboardText>>> {
    match board.get_text() {
        Ok(text) => Some(ClipboardText::checked(text).map(Arc::new)),
        Err(arboard::Error::ContentNotAvailable) => Some(None),
        Err(_) => None,
    }
}

fn run(
    stop: watch::Receiver<bool>,
    mut incoming: watch::Receiver<Option<Change>>,
    changes: broadcast::Sender<Change>,
) {
    let mut board = match arboard::Clipboard::new() {
        Ok(board) => board,
        Err(err) => {
            eprintln!("clipboard connection unavailable: {err}");
            return;
        }
    };
    // Hold the X11 selection owner in this thread for the app lifetime.
    let mut observed = Observed::default();
    let mut next_sample = Instant::now();
    let mut last_error = None;
    while !*stop.borrow() {
        if incoming.has_changed().unwrap_or(false) {
            let update = incoming.borrow_and_update().clone();
            if let Some(update) =
                update.filter(|change| observed.last.as_ref() != Some(&change.text))
            {
                match board.set_text(update.text.text.clone()) {
                    Ok(()) => {
                        observed.received(update.text.clone());
                        let _ = changes.send(update);
                    }
                    Err(err)
                        if last_error
                            .is_none_or(|at: Instant| at.elapsed() > Duration::from_secs(10)) =>
                    {
                        eprintln!("could not update local clipboard: {err}");
                        last_error = Some(Instant::now());
                    }
                    Err(_) => {}
                }
            }
        }
        let now = Instant::now();
        if now >= next_sample {
            if let Some(text) = clipboard_text(&mut board)
                && let Some(change) = observed.local(text)
            {
                let _ = changes.send(Change {
                    source: None,
                    text: change,
                });
            }
            next_sample = now + Duration::from_millis(400);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Arc<ClipboardText> {
        Arc::new(ClipboardText::checked(s.into()).unwrap())
    }

    #[test]
    fn initial_text_and_remote_changes_are_not_sent() {
        let mut seen = Observed::default();
        assert_eq!(seen.local(Some(text("already here"))), None);
        assert_eq!(seen.local(Some(text("copied"))), Some(text("copied")));
        seen.received(text("from peer"));
        assert_eq!(seen.local(Some(text("from peer"))), None);
        assert_eq!(seen.local(None), None);
        assert_eq!(seen.local(Some(text("from peer"))), Some(text("from peer")));
    }

    #[test]
    fn escaped_text_respects_the_frame_limit() {
        assert!(ClipboardText::checked("a".repeat(crate::wire::MAX_FRAME)).is_none());
        assert!(ClipboardText::checked("\0".repeat(crate::wire::MAX_FRAME / 2)).is_none());
    }
}
