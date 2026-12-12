pub(crate) mod keymap;
mod wayland;

use crate::{
    input::{NativeAction, Shared, log_shift},
    wire::{Event, Kind},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    env,
    fs::{File, OpenOptions},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    protocol::{
        Event as XEvent,
        xfixes::ConnectionExt as _,
        xinput::{ConnectionExt as _, Device, EventMask, Fp3232, RawMotionEvent, XIEventMask},
        xproto::{
            BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, EventMask as CoreMask,
            GrabMode, GrabStatus, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT, Window,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

struct X11 {
    events: RustConnection,
    control: RustConnection,
    root: Window,
    width: f64,
    height: f64,
    virtual_devices: BTreeSet<u16>,
    grabbed: bool,
    hidden: bool,
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
    diagnostics: bool,
}

impl X11 {
    fn open(diagnostics: bool) -> Result<Self> {
        ensure!(
            env::var_os("WAYLAND_DISPLAY").is_none_or(|value| value.is_empty()),
            "the Linux Rust backend requires an X11 login session"
        );
        // XInput2.1 delivers raw motion on one connection while another
        // owns the grabs. Filter the XTEST devices to avoid feedback.
        let (events, screen) = x11rb::connect(None).context("open X11 event connection")?;
        let (control, _) = x11rb::connect(None).context("open X11 control connection")?;
        let xi = events.xinput_xi_query_version(2, 1)?.reply()?;
        ensure!(
            (xi.major_version, xi.minor_version) >= (2, 1),
            "XInput 2.1 is required"
        );
        let fixes = control.xfixes_query_version(5, 0)?.reply()?;
        ensure!(
            fixes.major_version >= 4,
            "XFixes 4 is required to hide the cursor"
        );
        let test = control.xtest_get_version(2, 2)?.reply()?;
        ensure!(
            test.major_version >= 2,
            "XTEST 2 is required to inject input"
        );
        let screen = &events.setup().roots[screen];
        let (root, width, height) = (
            screen.root,
            f64::from(screen.width_in_pixels),
            f64::from(screen.height_in_pixels),
        );
        let mask = XIEventMask::RAW_MOTION
            | XIEventMask::RAW_KEY_PRESS
            | XIEventMask::RAW_KEY_RELEASE
            | XIEventMask::RAW_BUTTON_PRESS
            | XIEventMask::RAW_BUTTON_RELEASE;
        events
            .xinput_xi_select_events(
                root,
                &[
                    EventMask {
                        deviceid: Device::ALL_MASTER.into(),
                        mask: vec![mask],
                    },
                    EventMask {
                        deviceid: Device::ALL.into(),
                        mask: vec![XIEventMask::HIERARCHY],
                    },
                ],
            )?
            .check()?;
        let mut native = Self {
            events,
            control,
            root,
            width,
            height,
            virtual_devices: BTreeSet::new(),
            grabbed: false,
            hidden: false,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            diagnostics,
        };
        native.refresh_devices()?;
        Ok(native)
    }

    fn refresh_devices(&mut self) -> Result<()> {
        let all = self.events.xinput_xi_query_device(Device::ALL)?.reply()?;
        self.virtual_devices = all
            .infos
            .into_iter()
            .filter(|device| device.name.windows(5).any(|part| part == b"XTEST"))
            .map(|device| device.deviceid)
            .collect();
        ensure!(
            !self.virtual_devices.is_empty(),
            "cannot distinguish XTEST events from physical input"
        );
        Ok(())
    }

    fn set_remote(&mut self, remote: bool) -> Result<()> {
        if remote == self.grabbed && (remote || !self.hidden) {
            return Ok(());
        }
        if !remote {
            return self.release_grabs();
        }
        let pointer = self
            .control
            .grab_pointer(
                false,
                self.root,
                CoreMask::NO_EVENT,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                NONE,
                NONE,
                CURRENT_TIME,
            )?
            .reply()?;
        ensure!(
            pointer.status == GrabStatus::SUCCESS,
            "X11 pointer is already grabbed"
        );
        self.grabbed = true;
        let acquired = (|| {
            let keyboard = self
                .control
                .grab_keyboard(
                    false,
                    self.root,
                    CURRENT_TIME,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )?
                .reply()?;
            ensure!(
                keyboard.status == GrabStatus::SUCCESS,
                "X11 keyboard is already grabbed"
            );
            self.control.xfixes_hide_cursor(self.root)?.check()?;
            self.hidden = true;
            Ok(())
        })();
        if acquired.is_err() {
            self.release_grabs()?;
        }
        acquired
    }

    fn release_grabs(&mut self) -> Result<()> {
        let show = if self.hidden {
            self.control
                .xfixes_show_cursor(self.root)
                .map_err(anyhow::Error::from)
                .and_then(|request| request.check().map_err(anyhow::Error::from))
        } else {
            Ok(())
        };
        self.hidden = show.is_err();
        let keyboard = self
            .control
            .ungrab_keyboard(CURRENT_TIME)
            .map_err(anyhow::Error::from)
            .and_then(|request| request.check().map_err(anyhow::Error::from));
        let pointer = self
            .control
            .ungrab_pointer(CURRENT_TIME)
            .map_err(anyhow::Error::from)
            .and_then(|request| request.check().map_err(anyhow::Error::from));
        self.grabbed = keyboard.is_err() || pointer.is_err();
        show.and(keyboard).and(pointer)
    }

    fn physical(&self, source: u16) -> bool {
        source != 0 && !self.virtual_devices.contains(&source)
    }

    fn local_event(&mut self, event: XEvent) -> Result<Option<(Event, f64, f64)>> {
        let event = match event {
            XEvent::XinputHierarchy(_) => {
                self.refresh_devices()?;
                return Ok(None);
            }
            XEvent::XinputRawMotion(e) if self.physical(e.sourceid) => {
                let (dx, dy) = motion_axes(&e);
                if dx == 0.0 && dy == 0.0 {
                    return Ok(None);
                }
                let mut event = Event::new(Kind::Move);
                if !self.grabbed {
                    let point = self.events.query_pointer(self.root)?.reply()?;
                    if !point.same_screen {
                        return Ok(None);
                    }
                    event.x =
                        (f64::from(point.root_x) / (self.width - 1.0).max(1.0)).clamp(0.0, 1.0);
                    event.y =
                        (f64::from(point.root_y) / (self.height - 1.0).max(1.0)).clamp(0.0, 1.0);
                }
                return Ok(Some((
                    event,
                    dx / self.width.max(1.0),
                    dy / self.height.max(1.0),
                )));
            }
            XEvent::XinputRawKeyPress(e) if self.physical(e.sourceid) => key_event(e.detail, true),
            XEvent::XinputRawKeyRelease(e) if self.physical(e.sourceid) => {
                key_event(e.detail, false)
            }
            XEvent::XinputRawButtonPress(e) if self.physical(e.sourceid) => {
                button_event(e.detail, true)
            }
            XEvent::XinputRawButtonRelease(e) if self.physical(e.sourceid) => {
                button_event(e.detail, false)
            }
            _ => None,
        };
        Ok(event.map(|event| (event, 0.0, 0.0)))
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.control
            .xtest_fake_input(kind, detail, CURRENT_TIME, self.root, x, y, 0)?
            .check()?;
        Ok(())
    }

    fn inject(&mut self, e: Event) -> Result<()> {
        match e.kind {
            Kind::Move => self.fake(
                MOTION_NOTIFY_EVENT,
                0,
                (e.x * (self.width - 1.0)) as i16,
                (e.y * (self.height - 1.0)) as i16,
            )?,
            Kind::Key => {
                let Some(code) = keymap::to_x11(e.key) else {
                    return Ok(());
                };
                if e.down || self.keys.contains(&e.key) {
                    self.fake(
                        if e.down {
                            KEY_PRESS_EVENT
                        } else {
                            KEY_RELEASE_EVENT
                        },
                        code,
                        0,
                        0,
                    )?;
                    if e.down {
                        self.keys.insert(e.key);
                    } else {
                        self.keys.remove(&e.key);
                    }
                    if self.diagnostics && matches!(e.key, 225 | 229) {
                        log_shift("injected", e);
                    }
                }
            }
            Kind::Button => {
                let Some(index) = e.button.checked_sub(1) else {
                    return Ok(());
                };
                let Some(&detail) = [1, 3, 2, 8, 9].get(usize::from(index)) else {
                    return Ok(());
                };
                if e.down || self.buttons.contains(&e.button) {
                    self.fake(
                        if e.down {
                            BUTTON_PRESS_EVENT
                        } else {
                            BUTTON_RELEASE_EVENT
                        },
                        detail,
                        0,
                        0,
                    )?;
                    if e.down {
                        self.buttons.insert(e.button);
                    } else {
                        self.buttons.remove(&e.button);
                    }
                }
            }
            Kind::Scroll => {
                for (delta, negative, positive) in [(e.dx, 6, 7), (e.dy, 5, 4)] {
                    let button = if delta < 0.0 { negative } else { positive };
                    for _ in 0..delta.abs().round() as u16 {
                        self.fake(BUTTON_PRESS_EVENT, button, 0, 0)?;
                        self.fake(BUTTON_RELEASE_EVENT, button, 0, 0)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn release_all(&mut self) {
        let actions = self
            .keys
            .iter()
            .map(|&key| Event {
                key,
                ..Event::new(Kind::Key)
            })
            .chain(self.buttons.iter().map(|&button| Event {
                button,
                ..Event::new(Kind::Button)
            }))
            .collect::<Vec<_>>();
        for action in actions {
            if let Err(error) = self.inject(action) {
                eprintln!("could not release X11 input: {error}");
            }
        }
    }
}

fn key_event(code: u32, down: bool) -> Option<Event> {
    Some(Event {
        key: keymap::from_x11(code)?,
        down,
        ..Event::new(Kind::Key)
    })
}

fn button_event(code: u32, down: bool) -> Option<Event> {
    let scroll = match code {
        4 => Some((0.0, 1.0)),
        5 => Some((0.0, -1.0)),
        6 => Some((-1.0, 0.0)),
        7 => Some((1.0, 0.0)),
        _ => None,
    };
    if let Some((dx, dy)) = scroll {
        return down.then_some(Event {
            dx,
            dy,
            ..Event::new(Kind::Scroll)
        });
    }
    let button = [1, 3, 2, 8, 9].iter().position(|&x| x == code)? as u8 + 1;
    Some(Event {
        button,
        down,
        ..Event::new(Kind::Button)
    })
}

fn motion_axes(event: &RawMotionEvent) -> (f64, f64) {
    fn number(value: &Fp3232) -> f64 {
        f64::from(value.integral) + f64::from(value.frac) / 4_294_967_296.0
    }
    let bits = event.valuator_mask.first().copied().unwrap_or(0);
    let x = if bits & 1 != 0 {
        event.axisvalues_raw.first().map_or(0.0, number)
    } else {
        0.0
    };
    let y = if bits & 2 != 0 {
        event
            .axisvalues_raw
            .get((bits & 1) as usize)
            .map_or(0.0, number)
    } else {
        0.0
    };
    (x, y)
}

pub fn input_status(devices: &[PathBuf], size: (i32, i32)) -> Result<&'static str> {
    if env::var_os("WAYLAND_DISPLAY").is_some() || env::var_os("DISPLAY").is_none() {
        ensure!(
            !devices.is_empty(),
            "choose a keyboard and mouse in Advanced input settings"
        );
        ensure!(
            (size.0 > 0 && size.1 > 0) || wayland::desktop_size().is_some(),
            "set the desktop dimensions in Advanced input settings"
        );
        for device in devices {
            File::open(device)
                .with_context(|| format!("read physical input device {}", device.display()))?;
        }
        OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .context("allow this user to use /dev/uinput")?;
        return Ok("Wayland evdev and uinput");
    }
    let (connection, _) =
        RustConnection::connect(None).context("connect to the current X11 session")?;
    for extension in [b"XInputExtension".as_slice(), b"XFIXES", b"XTEST"] {
        ensure!(
            connection.query_extension(extension)?.reply()?.present,
            "X11 does not support {}",
            String::from_utf8_lossy(extension)
        );
    }
    Ok("X11")
}

pub fn run(
    input: Shared,
    stop: watch::Receiver<bool>,
    diagnostics: bool,
    ready: oneshot::Sender<()>,
    (devices, size): (Vec<PathBuf>, (i32, i32)),
) -> Result<()> {
    if env::var_os("WAYLAND_DISPLAY").is_some() || env::var_os("DISPLAY").is_none() {
        return wayland::run(input, stop, diagnostics, ready, &devices, size);
    }
    let mut native = X11::open(diagnostics)?;
    let _ = ready.send(());
    let result = (|| {
        while !*stop.borrow() {
            let (remote, actions) = {
                let mut input = input.lock().expect("input state");
                input.tick(Instant::now());
                (input.is_remote(), input.take_native_actions())
            };
            if let Err(error) = native.set_remote(remote) {
                if !remote || native.grabbed || native.hidden {
                    return Err(error);
                }
                eprintln!("X11 handoff cancelled: {error}");
                input.lock().expect("input state").reject_native_handoff();
            }
            for action in actions {
                match action {
                    NativeAction::Enter(event) | NativeAction::Inject(event) => {
                        native.inject(event)?
                    }
                    NativeAction::ReleaseAll => native.release_all(),
                }
            }
            let mut active = false;
            for _ in 0..64 {
                let Some(event) = native.events.poll_for_event()? else {
                    break;
                };
                active = true;
                if let Some((event, dx, dy)) = native.local_event(event)? {
                    input
                        .lock()
                        .expect("input state")
                        .local_event(event, dx, dy);
                }
            }
            for _ in 0..64 {
                if native.control.poll_for_event()?.is_none() {
                    break;
                }
            }
            if !active {
                thread::sleep(Duration::from_millis(8));
            }
        }
        Ok(())
    })();
    native.release_all();
    let cleanup = native.set_remote(false);
    result.and(cleanup)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(connection: &RustConnection, key: u8) -> bool {
        let map = connection.query_keymap().unwrap().reply().unwrap().keys;
        let key = usize::from(key);
        map[key / 8] & (1 << (key % 8)) != 0
    }

    #[test]
    fn isolated_x11_capture_and_release() -> Result<()> {
        if env::var_os("SUPERFLOW_X11_TEST").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return Ok(());
        }
        let (observer, _) = x11rb::connect(None)?;
        let mut native = X11::open(false)?;
        native.inject(Event {
            key: 225,
            down: true,
            ..Event::new(Kind::Key)
        })?;
        native.inject(Event {
            key: 229,
            down: true,
            ..Event::new(Kind::Key)
        })?;
        assert!(pressed(&observer, 50) && pressed(&observer, 62));
        native.inject(Event {
            key: 225,
            ..Event::new(Kind::Key)
        })?;
        assert!(!pressed(&observer, 50) && pressed(&observer, 62));
        native.release_all();
        assert!(!pressed(&observer, 62));
        while let Some(event) = native.events.poll_for_event()? {
            assert!(
                native.local_event(event)?.is_none(),
                "injected input was captured"
            );
        }
        native.set_remote(true)?;
        assert!(native.grabbed && native.hidden);
        native.set_remote(false)?;
        assert!(!native.grabbed && !native.hidden);
        let recovered = observer
            .grab_pointer(
                false,
                native.root,
                CoreMask::NO_EVENT,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                NONE,
                NONE,
                CURRENT_TIME,
            )?
            .reply()?;
        assert!(recovered.status == GrabStatus::SUCCESS);
        Ok(())
    }
}
