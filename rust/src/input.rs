use crate::{
    config::Screen,
    wire::{Event, Kind},
};
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

pub type Shared = Arc<Mutex<Input>>;
const HANDOFF_TIMEOUT: Duration = Duration::from_millis(750);
const EDGE_COOLDOWN: Duration = Duration::from_millis(350);
const ACTION_LIMIT: usize = 256;

pub struct Link {
    pub name: String,
    pub reliable: mpsc::Sender<Event>,
    pub motion: watch::Sender<Option<Event>>,
    pub stop: watch::Sender<bool>,
}

#[derive(Debug, PartialEq)]
pub enum NativeAction {
    Enter(Event),
    Inject(Event),
    ReleaseAll,
}

struct Handoff {
    epoch: u64,
    deadline: Instant,
    active: bool,
    x: f64,
    y: f64,
    sequence: u64,
}

pub struct Input {
    local: String,
    layout: Vec<Screen>,
    link: Option<Link>,
    outgoing: Option<Handoff>,
    incoming: Option<u64>,
    last_incoming_epoch: u64,
    last_incoming_sequence: u64,
    next_epoch: u64,
    cooldown: Instant,
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
    actions: VecDeque<NativeAction>,
    diagnostics: bool,
}

impl Input {
    pub fn new(local: String, layout: Vec<Screen>, diagnostics: bool) -> Self {
        Self {
            local,
            layout,
            link: None,
            outgoing: None,
            incoming: None,
            last_incoming_epoch: 0,
            last_incoming_sequence: 0,
            next_epoch: 0,
            cooldown: Instant::now(),
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            actions: VecDeque::new(),
            diagnostics,
        }
    }

    pub fn connect(&mut self, link: Link, layout: Vec<Screen>) {
        self.disconnect();
        self.layout = layout;
        self.link = Some(link);
        self.last_incoming_epoch = 0;
    }

    pub fn disconnect(&mut self) {
        self.incoming = None;
        self.outgoing = None;
        self.link = None;
        self.actions.clear();
        self.actions.push_back(NativeAction::ReleaseAll);
        self.cooldown = Instant::now();
    }

    fn send(&self, event: Event) -> bool {
        if let Some(link) = &self.link {
            if link.reliable.try_send(event).is_ok() {
                return true;
            }
            link.stop.send_replace(true);
        }
        false
    }

    fn enqueue(&mut self, action: NativeAction) -> bool {
        if let (NativeAction::Inject(event), Some(NativeAction::Inject(last))) =
            (&action, self.actions.back_mut())
            && event.kind == Kind::Move
            && last.kind == Kind::Move
        {
            *last = *event;
            return true;
        }
        if self.actions.len() >= ACTION_LIMIT {
            if let Some(link) = &self.link {
                link.stop.send_replace(true);
            }
            self.disconnect();
            return false;
        }
        self.actions.push_back(action);
        true
    }

    pub fn tick(&mut self, now: Instant) {
        if self
            .outgoing
            .as_ref()
            .is_some_and(|h| !h.active && now >= h.deadline)
        {
            self.return_local(None);
        }
    }

    pub fn is_remote(&self) -> bool {
        self.outgoing.as_ref().is_some_and(|h| h.active)
    }

    #[cfg(target_os = "linux")]
    pub fn reject_native_handoff(&mut self) {
        self.return_local(None);
    }

    pub fn take_native_actions(&mut self) -> VecDeque<NativeAction> {
        std::mem::take(&mut self.actions)
    }

    fn return_local(&mut self, point: Option<(f64, f64)>) {
        if let Some(handoff) = self.outgoing.take() {
            let mut event = Event::new(Kind::Blur);
            event.epoch = handoff.epoch;
            self.send(event);
            if handoff.active {
                if let Some((x, y)) = point {
                    self.enqueue(NativeAction::Enter(Event::new(Kind::Move).at(x, y)));
                }
                self.cooldown = Instant::now() + EDGE_COOLDOWN;
                if self.diagnostics {
                    eprintln!("input returned to the local desktop");
                }
            }
        }
    }

    fn neighbor(&self, from_peer: bool, dx: i32, dy: i32) -> bool {
        let Some(link) = &self.link else { return false };
        let local = self.layout.iter().find(|s| s.name == self.local);
        let peer = self.layout.iter().find(|s| s.name == link.name);
        let (from, to) = if from_peer {
            (peer, local)
        } else {
            (local, peer)
        };
        from.zip(to).is_some_and(|(a, b)| {
            a.x.checked_add(dx) == Some(b.x) && a.y.checked_add(dy) == Some(b.y)
        })
    }

    fn begin_handoff(&mut self, x: f64, y: f64) {
        self.next_epoch += 1;
        let epoch = self.next_epoch;
        let mut focus = Event::new(Kind::Focus).at(x, y);
        focus.epoch = epoch;
        if self.send(focus) {
            self.outgoing = Some(Handoff {
                epoch,
                deadline: Instant::now() + HANDOFF_TIMEOUT,
                active: false,
                x,
                y,
                sequence: 0,
            });
        }
    }

    /// Called in the capture callback. True means suppress this physical event locally.
    pub fn local_event(&mut self, mut event: Event, dx: f64, dy: f64) -> bool {
        let remote = self.is_remote();
        match event.kind {
            Kind::Key => {
                if event.down {
                    self.keys.insert(event.key);
                } else {
                    self.keys.remove(&event.key);
                }
                let ctrl = self.keys.contains(&224) || self.keys.contains(&228);
                let alt = self.keys.contains(&226) || self.keys.contains(&230);
                if event.key == 41 && ctrl && alt && (remote || self.outgoing.is_some()) {
                    if event.down {
                        self.return_local(Some((0.5, 0.5)));
                    }
                    return true;
                }
            }
            Kind::Button => {
                if event.down {
                    self.buttons.insert(event.button);
                } else {
                    self.buttons.remove(&event.button);
                }
            }
            Kind::Move => {
                if let Some(handoff) = self.outgoing.as_mut().filter(|h| h.active) {
                    handoff.x = (handoff.x + dx).clamp(0.0, 1.0);
                    handoff.y = (handoff.y + dy).clamp(0.0, 1.0);
                    event.x = handoff.x;
                    event.y = handoff.y;
                }
                if self.incoming.is_none()
                    && (self.outgoing.is_none() || remote)
                    && self.keys.is_empty()
                    && self.buttons.is_empty()
                    && Instant::now() >= self.cooldown
                    && let Some((sx, sy, x, y)) = crossing(event.x, event.y, dx, dy)
                    && self.neighbor(remote, sx, sy)
                {
                    if remote {
                        self.return_local(Some((x, y)));
                        return true;
                    }
                    self.begin_handoff(x, y);
                }
            }
            _ => return false,
        }
        if let Some(handoff) = self.outgoing.as_mut().filter(|h| h.active) {
            handoff.sequence += 1;
            event.epoch = handoff.epoch;
            event.sequence = handoff.sequence;
            event.x = handoff.x;
            event.y = handoff.y;
            if event.kind == Kind::Move {
                if let Some(link) = &self.link {
                    link.motion.send_replace(Some(event));
                }
            } else if !self.send(event) {
                self.disconnect();
            } else if self.diagnostics && event.kind == Kind::Key && matches!(event.key, 225 | 229)
            {
                log_shift("outgoing", event);
            }
            return true;
        }
        false
    }

    pub fn receive(&mut self, event: Event) {
        if self.link.is_none() {
            return;
        }
        match event.kind {
            Kind::FocusAck | Kind::FocusDenied => {
                if let Some(handoff) = &mut self.outgoing
                    && !handoff.active
                    && handoff.epoch == event.epoch
                {
                    if event.kind == Kind::FocusAck
                        && self.buttons.is_empty()
                        && self.keys.is_empty()
                    {
                        handoff.active = true;
                        self.cooldown = Instant::now() + EDGE_COOLDOWN;
                        if self.diagnostics {
                            eprintln!("peer accepted outgoing input");
                        }
                    } else {
                        self.return_local(None);
                    }
                }
                return;
            }
            Kind::Focus => {
                if event.epoch == 0 {
                    return;
                }
                let mut reply = Event::new(Kind::FocusDenied);
                reply.epoch = event.epoch;
                if self.outgoing.is_none()
                    && event.epoch > self.last_incoming_epoch
                    && self.enqueue(NativeAction::ReleaseAll)
                    && self.enqueue(NativeAction::Enter(
                        Event::new(Kind::Move).at(event.x, event.y),
                    ))
                {
                    self.incoming = Some(event.epoch);
                    self.last_incoming_epoch = event.epoch;
                    self.last_incoming_sequence = 0;
                    reply.kind = Kind::FocusAck;
                    if self.diagnostics {
                        eprintln!("accepted incoming input");
                    }
                }
                if !self.send(reply) {
                    self.disconnect();
                }
                return;
            }
            _ => {}
        }
        if self.incoming != Some(event.epoch) {
            return;
        }
        if event.kind == Kind::Blur {
            self.incoming = None;
            self.enqueue(NativeAction::ReleaseAll);
            return;
        }
        if event.kind == Kind::Move {
            if event.sequence > self.last_incoming_sequence {
                self.last_incoming_sequence = event.sequence;
                self.enqueue(NativeAction::Inject(event));
            }
            return;
        }
        if event.sequence > self.last_incoming_sequence {
            self.last_incoming_sequence = event.sequence;
            self.enqueue(NativeAction::Inject(
                Event::new(Kind::Move).at(event.x, event.y),
            ));
        }
        self.enqueue(NativeAction::Inject(event));
    }
}

pub fn log_shift(direction: &str, event: Event) {
    let side = if event.key == 225 { "left" } else { "right" };
    let state = if event.down { "down" } else { "up" };
    eprintln!("{direction} {side} Shift {state}");
}

fn crossing(x: f64, y: f64, dx: f64, dy: f64) -> Option<(i32, i32, f64, f64)> {
    if x >= 0.999 && dx > 0.0 {
        Some((1, 0, 0.002, y))
    } else if x <= 0.001 && dx < 0.0 {
        Some((-1, 0, 0.998, y))
    } else if y >= 0.999 && dy > 0.0 {
        Some((0, 1, x, 0.002))
    } else if y <= 0.001 && dy < 0.0 {
        Some((0, -1, x, 0.998))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linked() -> (Input, mpsc::Receiver<Event>) {
        let layout = vec![
            Screen {
                name: "Mac".into(),
                x: 0,
                y: 0,
            },
            Screen {
                name: "Linux".into(),
                x: 1,
                y: 0,
            },
        ];
        let (reliable, rx) = mpsc::channel(128);
        let (motion, _) = watch::channel(None);
        let (stop, _) = watch::channel(false);
        let mut input = Input::new("Mac".into(), layout.clone(), false);
        input.connect(
            Link {
                name: "Linux".into(),
                reliable,
                motion,
                stop,
            },
            layout,
        );
        input.take_native_actions();
        (input, rx)
    }

    #[test]
    fn outbound_waits_for_ack_then_forwards_both_shift_keys() {
        let (mut input, mut rx) = linked();
        assert!(!input.local_event(Event::new(Kind::Move).at(1.0, 0.4), 0.02, 0.0));
        let focus = rx.try_recv().unwrap();
        assert_eq!((focus.kind, focus.x), (Kind::Focus, 0.002));
        assert!(!input.is_remote());
        let mut ack = Event::new(Kind::FocusAck);
        ack.epoch = focus.epoch;
        input.receive(ack);
        assert!(input.is_remote());
        for (key, down) in [(225, true), (229, true), (225, false), (229, false)] {
            let mut e = Event::new(Kind::Key);
            e.key = key;
            e.down = down;
            assert!(input.local_event(e, 0.0, 0.0));
            let sent = rx.try_recv().unwrap();
            assert_eq!((sent.epoch, sent.key, sent.down), (focus.epoch, key, down));
        }
        input.cooldown = Instant::now();
        assert!(input.local_event(Event::new(Kind::Move), -0.1, 0.0));
        assert!(!input.is_remote());
        assert_eq!(rx.try_recv().unwrap().kind, Kind::Blur);
        assert!(matches!(
            input.take_native_actions().pop_back(),
            Some(NativeAction::Enter(_))
        ));
    }

    #[test]
    fn inbound_focus_restores_pointer_and_disconnect_releases_held_keys() {
        let (mut input, mut rx) = linked();
        let mut focus = Event::new(Kind::Focus).at(0.998, 0.5);
        focus.epoch = 7;
        input.receive(focus);
        assert_eq!(rx.try_recv().unwrap().kind, Kind::FocusAck);
        let actions = input.take_native_actions();
        assert!(matches!(actions.back(), Some(NativeAction::Enter(_))));
        let mut shift = Event::new(Kind::Key);
        shift.epoch = 7;
        shift.key = 229;
        shift.down = true;
        input.receive(shift);
        assert_eq!(input.take_native_actions(), [NativeAction::Inject(shift)]);
        input.disconnect();
        input.receive(shift);
        assert_eq!(input.take_native_actions(), [NativeAction::ReleaseAll]);
        assert!(!input.is_remote());
    }
}
