use crate::{
    config::Screen,
    wire::{Event, Kind},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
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

struct Online {
    link: Link,
    last_incoming_epoch: u64,
}

struct Focus {
    peer: String,
    epoch: u64,
    x: f64,
    y: f64,
    sequence: u64,
}

struct Pending {
    focus: Focus,
    deadline: Instant,
}

struct Incoming {
    peer: String,
    epoch: u64,
    sequence: u64,
}

pub struct Input {
    local: String,
    layout: Vec<Screen>,
    peers: BTreeMap<String, Online>,
    outgoing: Option<Focus>,
    pending: Option<Pending>,
    incoming: Option<Incoming>,
    next_epoch: u64,
    cooldown: Instant,
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
    shortcut: Option<u16>,
    shortcut_target: Option<String>,
    actions: VecDeque<NativeAction>,
    diagnostics: bool,
}

impl Input {
    pub fn new(local: String, layout: Vec<Screen>, diagnostics: bool) -> Self {
        Self {
            local,
            layout,
            peers: BTreeMap::new(),
            outgoing: None,
            pending: None,
            incoming: None,
            next_epoch: 0,
            cooldown: Instant::now(),
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            shortcut: None,
            shortcut_target: None,
            actions: VecDeque::new(),
            diagnostics,
        }
    }

    pub fn connect(&mut self, link: Link, layout: Vec<Screen>) {
        self.disconnect(&link.name);
        for screen in layout {
            if let Some(existing) = self.layout.iter_mut().find(|s| s.name == screen.name) {
                *existing = screen;
            } else {
                self.layout.push(screen);
            }
        }
        self.peers.insert(
            link.name.clone(),
            Online {
                link,
                last_incoming_epoch: 0,
            },
        );
    }

    pub fn disconnect(&mut self, peer: &str) {
        self.peers.remove(peer);
        if self.shortcut_target.as_deref() == Some(peer) {
            self.shortcut_target = None;
        }
        if self.pending.as_ref().is_some_and(|h| h.focus.peer == peer) {
            self.pending = None;
        }
        if self.outgoing.as_ref().is_some_and(|h| h.peer == peer) {
            self.return_local(None);
        }
        if self.incoming.as_ref().is_some_and(|h| h.peer == peer) {
            self.incoming = None;
            self.actions.clear();
            self.actions.push_back(NativeAction::ReleaseAll);
        }
    }

    fn send(&self, peer: &str, event: Event) -> bool {
        if let Some(online) = self.peers.get(peer) {
            if online.link.reliable.try_send(event).is_ok() {
                return true;
            }
            online.link.stop.send_replace(true);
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
            if let Some(incoming) = self.incoming.take()
                && let Some(online) = self.peers.get(&incoming.peer)
            {
                online.link.stop.send_replace(true);
            }
            self.actions.clear();
            self.actions.push_back(NativeAction::ReleaseAll);
            return false;
        }
        self.actions.push_back(action);
        true
    }

    pub fn tick(&mut self, now: Instant) {
        if self.pending.as_ref().is_some_and(|h| now >= h.deadline) {
            self.cancel_pending();
        }
    }

    pub fn is_remote(&self) -> bool {
        self.outgoing.is_some()
    }

    pub fn focus_desktop(&mut self, peer: &str) -> bool {
        if peer == self.local {
            self.return_local(None);
            return true;
        }
        if !self.peers.contains_key(peer)
            || self.incoming.is_some()
            || self.pending.is_some()
            || !self.keys.is_empty()
            || !self.buttons.is_empty()
            || self
                .outgoing
                .as_ref()
                .is_some_and(|focus| focus.peer == peer)
        {
            return false;
        }
        self.begin_handoff(peer.to_owned(), 0.5, 0.5);
        self.pending.is_some()
    }

    fn focus_after_release(&mut self) {
        if self.keys.is_empty()
            && self.buttons.is_empty()
            && let Some(target) = self.shortcut_target.take()
        {
            self.focus_desktop(&target);
        }
    }

    #[cfg(target_os = "linux")]
    pub fn reject_native_handoff(&mut self) {
        self.return_local(None);
    }

    pub fn take_native_actions(&mut self) -> VecDeque<NativeAction> {
        std::mem::take(&mut self.actions)
    }

    fn blur(&self, focus: Focus) {
        self.send(
            &focus.peer,
            Event {
                epoch: focus.epoch,
                ..Event::new(Kind::Blur)
            },
        );
    }

    fn cancel_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.blur(pending.focus);
        }
    }

    fn return_local(&mut self, point: Option<(f64, f64)>) {
        self.cancel_pending();
        if let Some(active) = self.outgoing.take() {
            self.blur(active);
            if let Some((x, y)) = point {
                self.enqueue(NativeAction::Enter(Event::new(Kind::Move).at(x, y)));
            }
            self.cooldown = Instant::now() + EDGE_COOLDOWN;
            if self.diagnostics {
                eprintln!("input returned to the local desktop");
            }
        }
    }

    fn neighbor(&self, dx: i32, dy: i32) -> Option<String> {
        let from = self
            .outgoing
            .as_ref()
            .map_or(self.local.as_str(), |focus| &focus.peer);
        let from = self.layout.iter().find(|s| s.name == from)?;
        let x = from.x.checked_add(dx)?;
        let y = from.y.checked_add(dy)?;
        self.layout
            .iter()
            .find(|s| {
                s.x == x && s.y == y && (s.name == self.local || self.peers.contains_key(&s.name))
            })
            .map(|s| s.name.clone())
    }

    fn begin_handoff(&mut self, peer: String, x: f64, y: f64) {
        self.next_epoch += 1;
        let epoch = self.next_epoch;
        let focus = Event {
            epoch,
            ..Event::new(Kind::Focus).at(x, y)
        };
        if self.send(&peer, focus) {
            self.pending = Some(Pending {
                focus: Focus {
                    peer,
                    epoch,
                    x,
                    y,
                    sequence: 0,
                },
                deadline: Instant::now() + HANDOFF_TIMEOUT,
            });
        }
    }

    /// Called in the capture callback. True means suppress this physical event locally.
    pub fn local_event(&mut self, mut event: Event, dx: f64, dy: f64) -> bool {
        match event.kind {
            Kind::Key => {
                let fresh_press = if event.down {
                    self.keys.insert(event.key)
                } else {
                    self.keys.remove(&event.key);
                    false
                };
                let ctrl = self.keys.contains(&224) || self.keys.contains(&228);
                let alt = self.keys.contains(&226) || self.keys.contains(&230);
                if self.shortcut == Some(event.key) && !event.down {
                    self.shortcut = None;
                    self.focus_after_release();
                    return true;
                }
                if event.down && ctrl && alt && matches!(event.key, 41 | 69) {
                    self.shortcut = Some(event.key);
                    if fresh_press
                        && (event.key == 41 || self.is_remote() || self.pending.is_some())
                    {
                        self.shortcut_target = None;
                        self.return_local(Some((0.5, 0.5)));
                    } else if fresh_press && self.incoming.is_none() {
                        self.shortcut_target = self.peers.keys().next().cloned();
                    }
                    return true;
                }
                self.focus_after_release();
            }
            Kind::Button => {
                if event.down {
                    self.buttons.insert(event.button);
                } else {
                    self.buttons.remove(&event.button);
                    self.focus_after_release();
                }
            }
            Kind::Move => {
                if let Some(active) = &mut self.outgoing {
                    active.x = (active.x + dx).clamp(0.0, 1.0);
                    active.y = (active.y + dy).clamp(0.0, 1.0);
                    event.x = active.x;
                    event.y = active.y;
                }
                if self.incoming.is_none()
                    && self.pending.is_none()
                    && self.keys.is_empty()
                    && self.buttons.is_empty()
                    && Instant::now() >= self.cooldown
                    && let Some((sx, sy, x, y)) = crossing(event.x, event.y, dx, dy)
                    && let Some(neighbor) = self.neighbor(sx, sy)
                {
                    if neighbor == self.local {
                        self.return_local(Some((x, y)));
                        return true;
                    }
                    self.begin_handoff(neighbor, x, y);
                }
            }
            _ => return false,
        }
        let Some(active) = &mut self.outgoing else {
            return false;
        };
        active.sequence += 1;
        event.epoch = active.epoch;
        event.sequence = active.sequence;
        event.x = active.x;
        event.y = active.y;
        if event.kind == Kind::Move {
            if let Some(online) = self.peers.get(&active.peer) {
                online.link.motion.send_replace(Some(event));
            }
        } else {
            let peer = active.peer.clone();
            if !self.send(&peer, event) {
                self.disconnect(&peer);
            } else if self.diagnostics && event.kind == Kind::Key && matches!(event.key, 225 | 229)
            {
                log_shift("outgoing", event);
            }
        }
        true
    }

    pub fn receive(&mut self, peer: &str, event: Event) {
        if !self.peers.contains_key(peer) {
            return;
        }
        match event.kind {
            Kind::FocusAck | Kind::FocusDenied => self.receive_ack(peer, event),
            Kind::Focus if event.epoch != 0 => self.claim_incoming(peer, event),
            Kind::Focus => {}
            _ => {
                if let Some(active) = &mut self.incoming
                    && active.peer == peer
                    && active.epoch == event.epoch
                {
                    if event.kind == Kind::Blur {
                        self.incoming = None;
                        self.enqueue(NativeAction::ReleaseAll);
                    } else if event.sequence > active.sequence {
                        active.sequence = event.sequence;
                        if event.kind == Kind::Move
                            || self.enqueue(NativeAction::Inject(
                                Event::new(Kind::Move).at(event.x, event.y),
                            ))
                        {
                            self.enqueue(NativeAction::Inject(event));
                        }
                    } else if event.kind != Kind::Move {
                        self.enqueue(NativeAction::Inject(event));
                    }
                }
            }
        }
    }

    fn receive_ack(&mut self, peer: &str, event: Event) {
        if !self
            .pending
            .as_ref()
            .is_some_and(|h| h.focus.peer == peer && h.focus.epoch == event.epoch)
        {
            return;
        }
        if event.kind != Kind::FocusAck || !self.keys.is_empty() || !self.buttons.is_empty() {
            self.cancel_pending();
            return;
        }
        if let Some(pending) = self.pending.take() {
            if let Some(previous) = self.outgoing.replace(pending.focus) {
                self.blur(previous);
            }
            self.cooldown = Instant::now() + EDGE_COOLDOWN;
            if self.diagnostics {
                eprintln!("peer accepted outgoing input");
            }
        }
    }

    fn claim_incoming(&mut self, peer: &str, event: Event) {
        let fresh = self
            .peers
            .get(peer)
            .is_some_and(|online| event.epoch > online.last_incoming_epoch);
        let mut reply = Event {
            epoch: event.epoch,
            ..Event::new(Kind::FocusDenied)
        };
        if fresh
            && self.outgoing.is_none()
            && self.pending.is_none()
            && self
                .incoming
                .as_ref()
                .is_none_or(|active| active.peer == peer)
            && self.enqueue(NativeAction::ReleaseAll)
            && self.enqueue(NativeAction::Enter(
                Event::new(Kind::Move).at(event.x, event.y),
            ))
        {
            self.incoming = Some(Incoming {
                peer: peer.into(),
                epoch: event.epoch,
                sequence: 0,
            });
            if let Some(online) = self.peers.get_mut(peer) {
                online.last_incoming_epoch = event.epoch;
            }
            reply.kind = Kind::FocusAck;
            if self.diagnostics {
                eprintln!("accepted incoming input");
            }
        }
        if !self.send(peer, reply) {
            self.disconnect(peer);
        }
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
        input.receive("Linux", ack);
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
        input.receive("Linux", focus);
        assert_eq!(rx.try_recv().unwrap().kind, Kind::FocusAck);
        let actions = input.take_native_actions();
        assert!(matches!(actions.back(), Some(NativeAction::Enter(_))));
        let mut shift = Event::new(Kind::Key);
        shift.epoch = 7;
        shift.key = 229;
        shift.down = true;
        input.receive("Linux", shift);
        assert_eq!(input.take_native_actions(), [NativeAction::Inject(shift)]);
        input.disconnect("Linux");
        input.receive("Linux", shift);
        assert_eq!(input.take_native_actions(), [NativeAction::ReleaseAll]);
        assert!(!input.is_remote());
    }

    #[test]
    fn second_peer_takes_outgoing_focus_only_after_matching_ack() {
        let (mut input, mut first) = linked();
        let (reliable, mut second) = mpsc::channel(16);
        let (motion, _) = watch::channel(None);
        let (stop, _) = watch::channel(false);
        input.connect(
            Link {
                name: "Windows".into(),
                reliable,
                motion,
                stop,
            },
            vec![Screen {
                name: "Windows".into(),
                x: 2,
                y: 0,
            }],
        );
        input.local_event(Event::new(Kind::Move).at(1.0, 0.4), 0.01, 0.0);
        let focus = first.try_recv().unwrap();
        input.receive(
            "Linux",
            Event {
                epoch: focus.epoch,
                ..Event::new(Kind::FocusAck)
            },
        );
        input.cooldown = Instant::now();
        assert!(input.local_event(Event::new(Kind::Move), 1.0, 0.0));
        let focus = second.try_recv().unwrap();
        let ack = Event {
            epoch: focus.epoch,
            ..Event::new(Kind::FocusAck)
        };
        assert_eq!(focus.kind, Kind::Focus);
        input.receive("Linux", ack);
        assert_eq!(input.outgoing.as_ref().unwrap().peer, "Linux");
        assert!(first.try_recv().is_err());
        input.receive("Windows", ack);
        assert_eq!(input.outgoing.as_ref().unwrap().peer, "Windows");
        assert_eq!(first.try_recv().unwrap().kind, Kind::Blur);
        input.disconnect("Linux");
        assert!(input.is_remote());
        input.disconnect("Windows");
        assert!(!input.is_remote());
    }

    #[test]
    fn keyboard_shortcut_hands_off_after_modifiers_are_released() {
        let (mut input, mut peer) = linked();
        let key = |hid, down| Event {
            key: hid,
            down,
            ..Event::new(Kind::Key)
        };
        assert!(!input.local_event(key(224, true), 0.0, 0.0));
        assert!(!input.local_event(key(226, true), 0.0, 0.0));
        assert!(input.local_event(key(69, true), 0.0, 0.0));
        assert!(input.local_event(key(69, false), 0.0, 0.0));
        assert!(peer.try_recv().is_err());
        assert!(!input.local_event(key(226, false), 0.0, 0.0));
        assert!(!input.local_event(key(224, false), 0.0, 0.0));
        let focus = peer.try_recv().unwrap();
        assert_eq!(focus.kind, Kind::Focus);
        input.receive(
            "Linux",
            Event {
                epoch: focus.epoch,
                ..Event::new(Kind::FocusAck)
            },
        );
        assert!(input.is_remote());
        assert!(input.local_event(key(224, true), 0.0, 0.0));
        assert!(input.local_event(key(226, true), 0.0, 0.0));
        assert!(input.local_event(key(69, true), 0.0, 0.0));
        assert!(input.local_event(key(69, false), 0.0, 0.0));
        assert!(!input.is_remote());
        assert_eq!(peer.try_recv().unwrap().key, 224);
        assert_eq!(peer.try_recv().unwrap().key, 226);
        assert_eq!(peer.try_recv().unwrap().kind, Kind::Blur);
    }
}
