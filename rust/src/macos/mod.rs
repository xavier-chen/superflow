mod keymap;

use crate::{
    input::{NativeAction, Shared},
    wire::{Event, Kind},
};
use anyhow::{Result, anyhow, ensure};
use std::{ffi::c_void, panic::catch_unwind, ptr::null, time::Instant};
use tokio::sync::watch;

type Object = *const c_void;
type Callback = extern "C" fn(Object, u32, Object, *mut c_void) -> Object;

#[derive(Clone, Copy)]
#[repr(C)]
struct Point {
    x: f64,
    y: f64,
}
#[repr(C)]
struct Size {
    width: f64,
    height: f64,
}
#[repr(C)]
pub(crate) struct Rect {
    origin: Point,
    size: Size,
}

impl Rect {
    pub(crate) fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            origin: Point { x, y },
            size: Size { width, height },
        }
    }
}

const HID_TAP: u32 = 0;
const SESSION_TAP: u32 = 1;
const USER_DATA: u32 = 42;
const SUPERFLOW_EVENT: i64 = 0x53464c4f57;
const MOVED: u32 = 5;
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const SCROLL: u32 = 22;
const KEY_CODE: u32 = 9;
const BUTTON_NUMBER: u32 = 3;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGEventTapCreate(
        location: u32,
        placement: u32,
        options: u32,
        mask: u64,
        cb: Callback,
        data: *mut c_void,
    ) -> Object;
    fn CGEventTapEnable(tap: Object, enable: bool);
    fn CGEventGetLocation(event: Object) -> Point;
    fn CGEventGetFlags(event: Object) -> u64;
    fn CGEventGetIntegerValueField(event: Object, field: u32) -> i64;
    fn CGEventGetDoubleValueField(event: Object, field: u32) -> f64;
    fn CGEventSourceKeyState(source: i32, key: u16) -> bool;
    fn CGEventSetIntegerValueField(event: Object, field: u32, value: i64);
    fn CGEventSetFlags(event: Object, flags: u64);
    fn CGEventSetType(event: Object, kind: u32);
    fn CGEventCreate(source: Object) -> Object;
    fn CGEventCreateMouseEvent(source: Object, kind: u32, point: Point, button: u32) -> Object;
    fn CGEventCreateKeyboardEvent(source: Object, key: u16, down: bool) -> Object;
    fn CGEventCreateScrollWheelEvent2(
        source: Object,
        units: u32,
        wheels: u32,
        dy: i32,
        dx: i32,
        dz: i32,
    ) -> Object;
    fn CGEventPost(location: u32, event: Object);
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> Rect;
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayHideCursor(display: u32) -> i32;
    fn CGDisplayShowCursor(display: u32) -> i32;
    fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: Object;
    static kCFBooleanTrue: Object;
    static kCFBooleanFalse: Object;
    fn CFRelease(object: Object);
    fn CFMachPortInvalidate(port: Object);
    fn CFMachPortCreateRunLoopSource(allocator: Object, port: Object, order: isize) -> Object;
    fn CFRunLoopGetCurrent() -> Object;
    fn CFRunLoopAddSource(loop_ref: Object, source: Object, mode: Object);
    fn CFRunLoopRemoveSource(loop_ref: Object, source: Object, mode: Object);
    fn CFRunLoopRunInMode(mode: Object, seconds: f64, return_after_source: bool) -> i32;
    fn CFStringCreateWithCString(
        allocator: Object,
        value: *const libc::c_char,
        encoding: u32,
    ) -> Object;
}

// All retained Core Foundation and Quartz objects stay on the native thread.
struct Owned(Object);
impl Owned {
    fn new(object: Object, operation: &'static str) -> Result<Self> {
        ensure!(!object.is_null(), "{operation} failed");
        Ok(Self(object))
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

fn desktop() -> Rect {
    unsafe {
        let mut bounds = CGDisplayBounds(CGMainDisplayID());
        let mut displays = [0; 32];
        let mut count = 0;
        if CGGetActiveDisplayList(32, displays.as_mut_ptr(), &mut count) == 0 {
            for &id in displays.iter().take(count as usize) {
                let r = CGDisplayBounds(id);
                let x = bounds.origin.x.min(r.origin.x);
                let y = bounds.origin.y.min(r.origin.y);
                let right = (bounds.origin.x + bounds.size.width).max(r.origin.x + r.size.width);
                let bottom = (bounds.origin.y + bounds.size.height).max(r.origin.y + r.size.height);
                bounds = Rect {
                    origin: Point { x, y },
                    size: Size {
                        width: right - x,
                        height: bottom - y,
                    },
                };
            }
        }
        bounds
    }
}

struct TapState {
    input: Shared,
    held: [bool; 256],
    bounds: Rect,
    lost: bool,
}

extern "C" fn capture(_proxy: Object, kind: u32, event: Object, context: *mut c_void) -> Object {
    // Quartz invokes the callback synchronously on the same thread as run().
    let tap = unsafe { &mut *context.cast::<TapState>() };
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        handle_event(tap, kind, event)
    }));
    match result {
        Ok(true) => null(),
        Ok(false) => event,
        Err(_) => {
            tap.lost = true;
            event
        }
    }
}

fn handle_event(tap: &mut TapState, kind: u32, event: Object) -> bool {
    if kind >= u32::MAX - 1 {
        tap.lost = true;
        return false;
    }
    if event.is_null()
        || unsafe { CGEventGetIntegerValueField(event, USER_DATA) } == SUPERFLOW_EVENT
    {
        return false;
    }
    let (mut e, dx, dy) = unsafe {
        match kind {
            MOVED | 6 | 7 | 27 => {
                let p = CGEventGetLocation(event);
                let b = &tap.bounds;
                (
                    Event::new(Kind::Move).at(
                        ((p.x - b.origin.x) / (b.size.width - 1.0).max(1.0)).clamp(0.0, 1.0),
                        ((p.y - b.origin.y) / (b.size.height - 1.0).max(1.0)).clamp(0.0, 1.0),
                    ),
                    CGEventGetIntegerValueField(event, 4) as f64 / b.size.width.max(1.0),
                    CGEventGetIntegerValueField(event, 5) as f64 / b.size.height.max(1.0),
                )
            }
            KEY_DOWN | KEY_UP | FLAGS_CHANGED => {
                let code = CGEventGetIntegerValueField(event, KEY_CODE) as u16;
                let Some(key) = keymap::from_mac(code) else {
                    return false;
                };
                let mut e = Event::new(Kind::Key);
                e.key = key;
                e.down = match kind {
                    KEY_DOWN => true,
                    KEY_UP => false,
                    _ => keymap::modifier_down(
                        code,
                        CGEventGetFlags(event),
                        tap.held[usize::from(code)],
                    )
                    .unwrap_or_else(|| CGEventSourceKeyState(1, code)),
                };
                tap.held[usize::from(code)] = e.down;
                (e, 0.0, 0.0)
            }
            1 | 2 | 3 | 4 | 25 | 26 => {
                let mut e = Event::new(Kind::Button);
                let button = CGEventGetIntegerValueField(event, BUTTON_NUMBER);
                if !(0..5).contains(&button) {
                    return false;
                }
                e.button = button as u8 + 1;
                e.down = matches!(kind, 1 | 3 | 25);
                (e, 0.0, 0.0)
            }
            SCROLL => (Event::new(Kind::Scroll), 0.0, 0.0),
            _ => return false,
        }
    };
    if kind == SCROLL {
        e.dx = unsafe { CGEventGetDoubleValueField(event, 12) }.clamp(-120.0, 120.0);
        e.dy = unsafe { CGEventGetDoubleValueField(event, 11) }.clamp(-120.0, 120.0);
    }
    tap.input
        .lock()
        .expect("input state")
        .local_event(e, dx, dy)
}

struct Tap {
    port: Owned,
    source: Owned,
    loop_ref: Object,
}

impl Tap {
    fn open(state: &mut TapState) -> Result<Self> {
        let mask = [
            1,
            2,
            3,
            4,
            MOVED,
            6,
            7,
            KEY_DOWN,
            KEY_UP,
            FLAGS_CHANGED,
            SCROLL,
            25,
            26,
            27,
        ]
        .into_iter()
        .fold(0, |mask, kind| mask | 1_u64 << kind);
        unsafe {
            let port = Owned::new(
                CGEventTapCreate(
                    SESSION_TAP,
                    0,
                    0,
                    mask,
                    capture,
                    std::ptr::from_mut(state).cast(),
                ),
                "CGEventTapCreate",
            )?;
            let source = Owned::new(
                CFMachPortCreateRunLoopSource(null(), port.0, 0),
                "CFMachPortCreateRunLoopSource",
            )?;
            let loop_ref = CFRunLoopGetCurrent();
            CFRunLoopAddSource(loop_ref, source.0, kCFRunLoopDefaultMode);
            CGEventTapEnable(port.0, true);
            Ok(Self {
                port,
                source,
                loop_ref,
            })
        }
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        unsafe {
            CGEventTapEnable(self.port.0, false);
            CFRunLoopRemoveSource(self.loop_ref, self.source.0, kCFRunLoopDefaultMode);
            CFMachPortInvalidate(self.port.0);
        }
    }
}

pub(crate) struct Injector {
    keys: [bool; 256],
    buttons: [bool; 5],
    diagnostics: bool,
}

impl Injector {
    pub(crate) fn new(diagnostics: bool) -> Self {
        Self {
            keys: [false; 256],
            buttons: [false; 5],
            diagnostics,
        }
    }

    pub(crate) fn inject(&mut self, e: Event, bounds: &Rect) -> Result<()> {
        let event = match e.kind {
            Kind::Key => {
                let Some(code) = keymap::to_mac(e.key) else {
                    return Ok(());
                };
                let index = usize::from(code);
                if !e.down && !self.keys[index] {
                    return Ok(());
                }
                let event = Owned::new(
                    unsafe { CGEventCreateKeyboardEvent(null(), code, e.down) },
                    "create keyboard event",
                )?;
                self.keys[index] = e.down;
                if keymap::MODIFIERS
                    .iter()
                    .any(|m| code == m.left || code == m.right)
                {
                    unsafe { CGEventSetType(event.0, FLAGS_CHANGED) };
                }
                event
            }
            Kind::Move => {
                let held = self.buttons.iter().position(|&down| down);
                let (kind, button) = match held {
                    Some(0) => (6, 0),
                    Some(1) => (7, 1),
                    Some(button) => (27, button as u32),
                    None => (MOVED, 0),
                };
                let point = Point {
                    x: bounds.origin.x + e.x * (bounds.size.width - 1.0),
                    y: bounds.origin.y + e.y * (bounds.size.height - 1.0),
                };
                Owned::new(
                    unsafe { CGEventCreateMouseEvent(null(), kind, point, button) },
                    "create mouse move",
                )?
            }
            Kind::Button => {
                let index = usize::from(e.button - 1);
                if !e.down && !self.buttons[index] {
                    return Ok(());
                }
                let kind = match index {
                    0 => 1,
                    1 => 3,
                    _ => 25,
                } + u32::from(!e.down);
                let current =
                    Owned::new(unsafe { CGEventCreate(null()) }, "read pointer position")?;
                let point = unsafe { CGEventGetLocation(current.0) };
                let event = Owned::new(
                    unsafe { CGEventCreateMouseEvent(null(), kind, point, index as u32) },
                    "create mouse button",
                )?;
                self.buttons[index] = e.down;
                unsafe { CGEventSetIntegerValueField(event.0, 1, 1) };
                event
            }
            Kind::Scroll => Owned::new(
                unsafe {
                    CGEventCreateScrollWheelEvent2(null(), 1, 2, e.dy as i32, e.dx as i32, 0)
                },
                "create scroll event",
            )?,
            _ => return Ok(()),
        };
        unsafe {
            CGEventSetFlags(event.0, keymap::modifier_flags(&self.keys));
            CGEventSetIntegerValueField(event.0, USER_DATA, SUPERFLOW_EVENT);
            CGEventPost(HID_TAP, event.0);
        }
        if self.diagnostics && e.kind == Kind::Key && matches!(e.key, 225 | 229) {
            crate::input::log_shift("injected", e);
        }
        Ok(())
    }

    pub(crate) fn release_all(&mut self, bounds: &Rect) {
        let mut released = 0;
        for (code, held) in self.keys.into_iter().enumerate() {
            if held && let Some(key) = keymap::from_mac(code as u16) {
                let mut event = Event::new(Kind::Key);
                event.key = key;
                match self.inject(event, bounds) {
                    Ok(()) => released += 1,
                    Err(err) => eprintln!("could not release injected key: {err}"),
                }
            }
        }
        for (button, held) in self.buttons.into_iter().enumerate() {
            if held {
                let mut event = Event::new(Kind::Button);
                event.button = button as u8 + 1;
                if let Err(err) = self.inject(event, bounds) {
                    eprintln!("could not release injected button: {err}");
                }
            }
        }
        if self.diagnostics && released != 0 {
            eprintln!("released {released} injected keys");
        }
    }
}

#[derive(Default)]
struct Cursor {
    remote: bool,
    hidden: bool,
    background: bool,
}

impl Cursor {
    fn update(&mut self, remote: bool, entered: bool) {
        if remote && !self.remote && !self.hidden {
            self.enable_background();
            self.hidden = unsafe { CGDisplayHideCursor(CGMainDisplayID()) } == 0;
        } else if !remote {
            self.restore(self.remote || entered);
        }
        self.remote = remote;
    }

    fn enable_background(&mut self) {
        if !self.background {
            self.background = set_background_cursor(true);
        }
    }

    fn restore(&mut self, entered: bool) {
        if entered || self.hidden {
            self.enable_background();
            let shown = unsafe { CGDisplayShowCursor(CGMainDisplayID()) } == 0;
            self.hidden = self.hidden && !shown;
            if entered || shown {
                // Quartz can keep the pointer hidden until it sees the mouse
                // re-associated with the system cursor.
                unsafe { CGAssociateMouseAndMouseCursorPosition(1) };
            }
        }
        if self.background && !self.hidden {
            self.background = !set_background_cursor(false);
        }
    }
}

// Same optional, connection-scoped WindowServer behavior as the Go Mac build.
fn set_background_cursor(enabled: bool) -> bool {
    type Connection = unsafe extern "C" fn() -> i32;
    type Property = unsafe extern "C" fn(i32, i32, Object, Object) -> i32;
    unsafe {
        let connection = libc::dlsym(libc::RTLD_DEFAULT, c"_CGSDefaultConnection".as_ptr());
        let property = libc::dlsym(libc::RTLD_DEFAULT, c"CGSSetConnectionProperty".as_ptr());
        if connection.is_null() || property.is_null() {
            return false;
        }
        let connection = std::mem::transmute::<*mut c_void, Connection>(connection);
        let property = std::mem::transmute::<*mut c_void, Property>(property);
        let id = connection();
        if id <= 0 {
            return false;
        }
        let Ok(key) = Owned::new(
            CFStringCreateWithCString(null(), c"SetsCursorInBackground".as_ptr(), 0x0800_0100),
            "create cursor property",
        ) else {
            return false;
        };
        property(
            id,
            id,
            key.0,
            if enabled {
                kCFBooleanTrue
            } else {
                kCFBooleanFalse
            },
        ) == 0
    }
}

pub fn input_permitted() -> bool {
    unsafe { AXIsProcessTrusted() != 0 && CGPreflightListenEventAccess() }
}

pub fn run(
    input: Shared,
    stop: watch::Receiver<bool>,
    diagnostics: bool,
    ready: tokio::sync::oneshot::Sender<()>,
) -> Result<()> {
    ensure!(
        input_permitted(),
        "SuperFlow needs Accessibility and Input Monitoring for keyboard and mouse sharing"
    );
    let mut state = Box::new(TapState {
        input: input.clone(),
        held: [false; 256],
        bounds: desktop(),
        lost: false,
    });
    let tap = Tap::open(&mut state)?;
    let mut native = Injector::new(diagnostics);
    let mut cursor = Cursor::default();
    let _ = ready.send(());
    let mut bounds_sample = Instant::now();
    let result = (|| {
        while !*stop.borrow() && !state.lost {
            let (remote, actions) = {
                let mut input = input.lock().expect("input state");
                input.tick(Instant::now());
                (input.is_remote(), input.take_native_actions())
            };
            let entering = actions
                .iter()
                .any(|action| matches!(action, NativeAction::Enter(_)));
            cursor.update(remote, entering);
            for action in actions {
                match action {
                    NativeAction::Enter(move_event) => {
                        native.inject(move_event, &state.bounds)?;
                    }
                    NativeAction::Inject(event) => native.inject(event, &state.bounds)?,
                    NativeAction::ReleaseAll => native.release_all(&state.bounds),
                }
            }
            if bounds_sample.elapsed().as_secs_f64() >= 1.0 {
                state.bounds = desktop();
                bounds_sample = Instant::now();
            }
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.008, true) };
        }
        if state.lost {
            Err(anyhow!("macOS disabled the input event tap"))
        } else {
            Ok(())
        }
    })();
    drop(tap);
    native.release_all(&state.bounds);
    cursor.update(false, false);
    result
}
