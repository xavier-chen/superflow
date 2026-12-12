use super::keymap;
use crate::{
    input::{NativeAction, Shared, log_shift},
    wire::{Event, Kind},
};
use anyhow::{Context, Result, ensure};
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, Device, EventSummary, EventType, InputEvent,
    InputId, KeyCode, PropType, RelativeAxisCode, UinputAbsSetup, uinput::VirtualDevice,
};
use std::{
    collections::{BTreeSet, HashSet},
    io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};
use x11rb::connection::Connection;

const BUTTONS: [KeyCode; 5] = [
    KeyCode::BTN_LEFT,
    KeyCode::BTN_RIGHT,
    KeyCode::BTN_MIDDLE,
    KeyCode::BTN_SIDE,
    KeyCode::BTN_EXTRA,
];
const AXIS_MAX: i32 = 65535;
const VENDOR: u16 = 0x5346;

struct Native {
    virtual_device: VirtualDevice,
    physical: Vec<Device>,
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
    remote: bool,
    size: (f64, f64),
    diagnostics: bool,
}

impl Native {
    fn open(devices: &[PathBuf], size: (i32, i32), diagnostics: bool) -> Result<Self> {
        ensure!(
            !devices.is_empty(),
            "configure readable keyboard and mouse paths in input_devices for Wayland"
        );
        ensure!(devices.len() <= 32, "too many physical input devices");
        let size = if size.0 > 0 && size.1 > 0 {
            (f64::from(size.0), f64::from(size.1))
        } else {
            desktop_size().context("configure screen_width and screen_height for Wayland")?
        };
        let mut physical = Vec::new();
        let mut seen = HashSet::new();
        for path in devices {
            let real = path
                .canonicalize()
                .with_context(|| format!("locate input device {}", path.display()))?;
            ensure!(
                real.parent() == Some(Path::new("/dev/input"))
                    && real
                        .file_name()
                        .and_then(std::ffi::OsStr::to_str)
                        .and_then(|name| name.strip_prefix("event"))
                        .is_some_and(|number| !number.is_empty()
                            && number.bytes().all(|byte| byte.is_ascii_digit())),
                "input_devices must resolve to /dev/input/event devices"
            );
            if !seen.insert(real.clone()) {
                continue;
            }
            let device = Device::open(&real)
                .with_context(|| format!("open input device {}", real.display()))?;
            ensure!(
                device.input_id().vendor() != VENDOR
                    && !device
                        .name()
                        .is_some_and(|name| name.starts_with("SuperFlow")),
                "a SuperFlow virtual device cannot be used for physical input"
            );
            device.set_nonblocking(true)?;
            physical.push(device);
        }
        let mut keys = AttributeSet::new();
        for usage in 4..=231 {
            if let Some(code) = to_evdev(usage) {
                keys.insert(code);
            }
        }
        for button in BUTTONS {
            keys.insert(button);
        }
        let mut rel = AttributeSet::new();
        for axis in [
            RelativeAxisCode::REL_X,
            RelativeAxisCode::REL_Y,
            RelativeAxisCode::REL_HWHEEL,
            RelativeAxisCode::REL_WHEEL,
        ] {
            rel.insert(axis);
        }
        let mut properties = AttributeSet::new();
        properties.insert(PropType::POINTER);
        let axis = AbsInfo::new(0, 0, AXIS_MAX, 0, 0, 0);
        let virtual_device = VirtualDevice::builder()
            .context("Wayland injection requires access to /dev/uinput")?
            .name("SuperFlow v2 Keyboard Mouse")
            .input_id(InputId::new(BusType::BUS_USB, VENDOR, 2, 1))
            .with_keys(&keys)?
            .with_relative_axes(&rel)?
            .with_properties(&properties)?
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_X, axis))?
            .with_absolute_axis(&UinputAbsSetup::new(AbsoluteAxisCode::ABS_Y, axis))?
            .build()
            .context("create the Wayland virtual keyboard and pointer")?;
        Ok(Self {
            virtual_device,
            physical,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            remote: false,
            size,
            diagnostics,
        })
    }

    fn set_remote(&mut self, remote: bool) -> Result<()> {
        if remote == self.remote {
            return Ok(());
        }
        if remote {
            for index in 0..self.physical.len() {
                if let Err(error) = self.physical[index].grab() {
                    for device in &mut self.physical[..index] {
                        let _ = device.ungrab();
                    }
                    return Err(error.into());
                }
            }
        } else {
            let mut failure = None;
            for device in &mut self.physical {
                if let Err(error) = device.ungrab() {
                    failure = Some(error);
                }
            }
            if let Some(error) = failure {
                return Err(error.into());
            }
        }
        self.remote = remote;
        Ok(())
    }

    fn capture(&mut self, input: &Shared) -> Result<()> {
        for device in &mut self.physical {
            let events = match device.fetch_events() {
                Ok(events) => events,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    return Err(error).context("physical Wayland input device disconnected");
                }
            };
            for event in events {
                if let Some((event, dx, dy)) = physical_event(event, self.size) {
                    input
                        .lock()
                        .expect("input state")
                        .local_event(event, dx, dy);
                }
            }
        }
        Ok(())
    }

    fn inject(&mut self, event: Event) -> Result<()> {
        let down = i32::from(event.down);
        match event.kind {
            Kind::Move => self.virtual_device.emit(&[
                InputEvent::new(
                    EventType::ABSOLUTE.0,
                    AbsoluteAxisCode::ABS_X.0,
                    (event.x * f64::from(AXIS_MAX)).round() as i32,
                ),
                InputEvent::new(
                    EventType::ABSOLUTE.0,
                    AbsoluteAxisCode::ABS_Y.0,
                    (event.y * f64::from(AXIS_MAX)).round() as i32,
                ),
            ])?,
            Kind::Key => {
                if let Some(key) = to_evdev(event.key)
                    && (event.down || self.keys.contains(&event.key))
                {
                    self.virtual_device
                        .emit(&[InputEvent::new(EventType::KEY.0, key.0, down)])?;
                    if event.down {
                        self.keys.insert(event.key);
                    } else {
                        self.keys.remove(&event.key);
                    }
                    if self.diagnostics && matches!(event.key, 225 | 229) {
                        log_shift("injected", event);
                    }
                }
            }
            Kind::Button => {
                if let Some(button) = event
                    .button
                    .checked_sub(1)
                    .and_then(|index| BUTTONS.get(usize::from(index)))
                    && (event.down || self.buttons.contains(&event.button))
                {
                    self.virtual_device.emit(&[InputEvent::new(
                        EventType::KEY.0,
                        button.0,
                        down,
                    )])?;
                    if event.down {
                        self.buttons.insert(event.button);
                    } else {
                        self.buttons.remove(&event.button);
                    }
                }
            }
            Kind::Scroll => self.virtual_device.emit(&[
                InputEvent::new(
                    EventType::RELATIVE.0,
                    RelativeAxisCode::REL_HWHEEL.0,
                    event.dx.round() as i32,
                ),
                InputEvent::new(
                    EventType::RELATIVE.0,
                    RelativeAxisCode::REL_WHEEL.0,
                    event.dy.round() as i32,
                ),
            ])?,
            _ => {}
        }
        Ok(())
    }

    fn release(&mut self) {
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
        for event in actions {
            if let Err(error) = self.inject(event) {
                eprintln!("could not release Wayland input: {error}");
            }
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.release();
        let _ = self.set_remote(false);
    }
}

fn to_evdev(hid: u16) -> Option<KeyCode> {
    Some(KeyCode(u16::from(keymap::to_x11(hid)?.checked_sub(8)?)))
}

pub(super) fn desktop_size() -> Option<(f64, f64)> {
    let (display, screen) = x11rb::connect(None).ok()?;
    let root = &display.setup().roots[screen];
    Some((
        f64::from(root.width_in_pixels),
        f64::from(root.height_in_pixels),
    ))
}

fn physical_event(event: InputEvent, size: (f64, f64)) -> Option<(Event, f64, f64)> {
    match event.destructure() {
        EventSummary::Key(_, code, value) => {
            let event = if let Some(index) = BUTTONS.iter().position(|&button| button == code) {
                Event {
                    button: index as u8 + 1,
                    down: value != 0,
                    ..Event::new(Kind::Button)
                }
            } else {
                let key = keymap::from_x11(u32::from(code.0) + 8)?;
                Event {
                    key,
                    down: value != 0,
                    ..Event::new(Kind::Key)
                }
            };
            Some((event, 0.0, 0.0))
        }
        EventSummary::RelativeAxis(_, axis, value) => {
            let value = f64::from(value);
            let movement = Event::new(Kind::Move).at(0.5, 0.5);
            match axis {
                RelativeAxisCode::REL_X => Some((movement, value / size.0, 0.0)),
                RelativeAxisCode::REL_Y => Some((movement, 0.0, value / size.1)),
                RelativeAxisCode::REL_HWHEEL => Some((
                    Event {
                        dx: value.clamp(-120.0, 120.0),
                        ..Event::new(Kind::Scroll)
                    },
                    0.0,
                    0.0,
                )),
                RelativeAxisCode::REL_WHEEL => Some((
                    Event {
                        dy: value.clamp(-120.0, 120.0),
                        ..Event::new(Kind::Scroll)
                    },
                    0.0,
                    0.0,
                )),
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn run(
    input: Shared,
    stop: watch::Receiver<bool>,
    diagnostics: bool,
    ready: oneshot::Sender<()>,
    devices: &[PathBuf],
    size: (i32, i32),
) -> Result<()> {
    let mut native = Native::open(devices, size, diagnostics)?;
    let _ = ready.send(());
    while !*stop.borrow() {
        let (remote, actions) = {
            let mut input = input.lock().expect("input state");
            input.tick(Instant::now());
            (input.is_remote(), input.take_native_actions())
        };
        if let Err(error) = native.set_remote(remote) {
            if !remote {
                return Err(error);
            }
            eprintln!("Wayland handoff cancelled: {error}");
            input.lock().expect("input state").reject_native_handoff();
        }
        for action in actions {
            match action {
                NativeAction::Enter(event) | NativeAction::Inject(event) => native.inject(event)?,
                NativeAction::ReleaseAll => native.release(),
            }
        }
        native.capture(&input)?;
        thread::sleep(Duration::from_millis(3));
    }
    Ok(())
}
