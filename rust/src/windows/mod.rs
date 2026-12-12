mod keymap;

use crate::{
    input::{NativeAction, Shared, log_shift},
    wire::{Event, Kind},
};
use anyhow::{Context, Result, ensure};
use std::{
    cell::RefCell, collections::BTreeSet, io, mem::size_of, ptr::null, ptr::null_mut, time::Instant,
};
use tokio::sync::{oneshot, watch};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, POINT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            SetThreadDpiAwarenessContext,
        },
        Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
            KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
            MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
            MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
            MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput,
        },
        WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, GetCursorPos, GetSystemMetrics, HC_ACTION, HHOOK,
            KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, LLMHF_INJECTED, MSG,
            MSLLHOOKSTRUCT, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
            PeekMessageW, QS_ALLINPUT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
            WH_KEYBOARD_LL, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
            WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN,
            WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
        },
    },
};

const SUPERFLOW_EVENT: usize = 0x53464c57;

thread_local! {
    static CAPTURE: RefCell<Option<Capture>> = const { RefCell::new(None) };
}

struct Capture {
    input: Shared,
    bounds: Bounds,
}

struct Bounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Bounds {
    fn current() -> Result<Self> {
        // These metrics cover all monitors, including negative screen origins.
        let bounds = unsafe {
            Self {
                x: f64::from(GetSystemMetrics(SM_XVIRTUALSCREEN)),
                y: f64::from(GetSystemMetrics(SM_YVIRTUALSCREEN)),
                width: f64::from(GetSystemMetrics(SM_CXVIRTUALSCREEN)),
                height: f64::from(GetSystemMetrics(SM_CYVIRTUALSCREEN)),
            }
        };
        ensure!(
            bounds.width > 1.0 && bounds.height > 1.0,
            "invalid Windows virtual desktop"
        );
        Ok(bounds)
    }

    fn position(&self, e: Event, point: POINT) -> Event {
        e.at(
            ((f64::from(point.x) - self.x) / (self.width - 1.0)).clamp(0.0, 1.0),
            ((f64::from(point.y) - self.y) / (self.height - 1.0)).clamp(0.0, 1.0),
        )
    }
}

struct Dpi(DPI_AWARENESS_CONTEXT);
impl Drop for Dpi {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

struct Hook(HHOOK);
impl Drop for Hook {
    fn drop(&mut self) {
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

struct CaptureSlot;
impl Drop for CaptureSlot {
    fn drop(&mut self) {
        CAPTURE.with(|capture| capture.replace(None));
    }
}

unsafe extern "system" fn keyboard(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && data != 0 {
        // A low-level hook runs on the thread that registered it.
        let key = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        if key.flags & LLKHF_INJECTED == 0 && key.scanCode <= 0xff {
            let scan = key.scanCode as u16
                | if key.flags & LLKHF_EXTENDED != 0 {
                    0x100
                } else {
                    0
                };
            if let Some(hid) = keymap::from_scan(scan)
                && route(|_| {
                    Some((
                        Event {
                            key: hid,
                            down: key.flags & LLKHF_UP == 0,
                            ..Event::new(Kind::Key)
                        },
                        0.0,
                        0.0,
                    ))
                })
            {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

unsafe extern "system" fn mouse(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && data != 0 {
        let mouse = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        if mouse.flags & LLMHF_INJECTED == 0
            && route(|state| decode_mouse(state, message as u32, mouse))
        {
            return 1;
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

fn route(decode: impl FnOnce(&Capture) -> Option<(Event, f64, f64)>) -> bool {
    // Keep the callback bounded and contain Rust panics at the Win32 boundary.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        CAPTURE.with(|slot| {
            let capture = slot.borrow();
            let Some(state) = capture.as_ref() else {
                return false;
            };
            let Some((event, dx, dy)) = decode(state) else {
                return false;
            };
            state
                .input
                .lock()
                .is_ok_and(|mut input| input.local_event(event, dx, dy))
        })
    }))
    .unwrap_or(false)
}

fn decode_mouse(
    state: &Capture,
    message: u32,
    mouse: &MSLLHOOKSTRUCT,
) -> Option<(Event, f64, f64)> {
    let bounds = &state.bounds;
    let button = match message {
        WM_LBUTTONDOWN | WM_LBUTTONUP => 1,
        WM_RBUTTONDOWN | WM_RBUTTONUP => 2,
        WM_MBUTTONDOWN | WM_MBUTTONUP => 3,
        WM_XBUTTONDOWN | WM_XBUTTONUP => match mouse.mouseData >> 16 {
            1 => 4,
            2 => 5,
            _ => return None,
        },
        _ => 0,
    };
    if button != 0 {
        let down = matches!(
            message,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        );
        let event = Event {
            button,
            down,
            ..Event::new(Kind::Button)
        };
        return Some((bounds.position(event, mouse.pt), 0.0, 0.0));
    }
    match message {
        WM_MOUSEMOVE => {
            let mut before = POINT::default();
            if unsafe { GetCursorPos(&mut before) } == 0 {
                return None;
            }
            let point = mouse.pt;
            Some((
                bounds.position(Event::new(Kind::Move), point),
                (f64::from(point.x) - f64::from(before.x)) / bounds.width,
                (f64::from(point.y) - f64::from(before.y)) / bounds.height,
            ))
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let delta = (f64::from((mouse.mouseData >> 16) as i16) / 120.0).clamp(-120.0, 120.0);
            let mut event = Event::new(Kind::Scroll);
            if message == WM_MOUSEWHEEL {
                event.dy = delta;
            } else {
                event.dx = delta;
            }
            Some((bounds.position(event, mouse.pt), 0.0, 0.0))
        }
        _ => None,
    }
}

#[derive(Default)]
struct Desktop {
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
    diagnostics: bool,
}

impl Desktop {
    fn inject(&mut self, e: Event) -> Result<()> {
        match e.kind {
            Kind::Key => {
                let Some(scan) = keymap::to_scan(e.key) else {
                    return Ok(());
                };
                if !e.down && !self.keys.contains(&e.key) {
                    return Ok(());
                }
                let mut flags = KEYEVENTF_SCANCODE;
                if scan & 0x100 != 0 {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if !e.down {
                    flags |= KEYEVENTF_KEYUP;
                }
                send(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: 0,
                            wScan: scan & 0xff,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: SUPERFLOW_EVENT,
                        },
                    },
                })?;
                if e.down {
                    self.keys.insert(e.key);
                } else {
                    self.keys.remove(&e.key);
                }
                if self.diagnostics && matches!(e.key, 225 | 229) {
                    log_shift("injected", e);
                }
            }
            Kind::Move => send_mouse(MOUSEINPUT {
                dx: (e.x * 65535.0).round() as i32,
                dy: (e.y * 65535.0).round() as i32,
                dwFlags: MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE,
                ..Default::default()
            })?,
            Kind::Button => {
                if !e.down && !self.buttons.contains(&e.button) {
                    return Ok(());
                }
                let (down, up, data) = match e.button {
                    1 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                    2 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                    3 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                    4 | 5 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, u32::from(e.button - 3)),
                    _ => return Ok(()),
                };
                send_mouse(MOUSEINPUT {
                    mouseData: data,
                    dwFlags: if e.down { down } else { up },
                    ..Default::default()
                })?;
                if e.down {
                    self.buttons.insert(e.button);
                } else {
                    self.buttons.remove(&e.button);
                }
            }
            Kind::Scroll => {
                for (delta, flags) in [(e.dy, MOUSEEVENTF_WHEEL), (e.dx, MOUSEEVENTF_HWHEEL)] {
                    if delta != 0.0 {
                        send_mouse(MOUSEINPUT {
                            mouseData: ((delta * 120.0).round() as i32) as u32,
                            dwFlags: flags,
                            ..Default::default()
                        })?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn release_all(&mut self) {
        let release: Vec<_> = self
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
            .collect();
        for event in release {
            if let Err(error) = self.inject(event) {
                eprintln!("could not release Windows input: {error}");
            }
        }
    }
}

fn send_mouse(mut input: MOUSEINPUT) -> Result<()> {
    input.dwExtraInfo = SUPERFLOW_EVENT;
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: input },
    })
}

fn send(input: INPUT) -> Result<()> {
    let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
    if sent != 1 {
        return Err(io::Error::last_os_error()).context("SendInput failed on this Windows desktop");
    }
    Ok(())
}

pub fn run(
    input: Shared,
    stop: watch::Receiver<bool>,
    diagnostics: bool,
    ready: oneshot::Sender<()>,
) -> Result<()> {
    let _dpi =
        Dpi(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) });
    CAPTURE.with(|capture| -> Result<()> {
        capture.replace(Some(Capture {
            input: input.clone(),
            bounds: Bounds::current()?,
        }));
        Ok(())
    })?;
    let _slot = CaptureSlot;
    // Create the queue before enabling either hook. Dropping a successfully
    // installed hook also handles failure to install the second hook.
    let mut message = MSG::default();
    let module = unsafe {
        PeekMessageW(&mut message, null_mut(), 0, 0, 0);
        GetModuleHandleW(null())
    };
    let keyboard_hook =
        Hook(unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) });
    ensure!(
        !keyboard_hook.0.is_null(),
        "install Windows keyboard hook: {}",
        io::Error::last_os_error()
    );
    let mouse_hook = Hook(unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0) });
    ensure!(
        !mouse_hook.0.is_null(),
        "install Windows mouse hook: {}",
        io::Error::last_os_error()
    );
    let mut desktop = Desktop {
        diagnostics,
        ..Desktop::default()
    };
    let _ = ready.send(());
    let mut bounds_sample = Instant::now();
    let result = (|| {
        while !*stop.borrow() {
            let actions = {
                let mut input = input.lock().expect("input state");
                input.tick(Instant::now());
                input.take_native_actions()
            };
            for action in actions {
                match action {
                    NativeAction::Enter(event) | NativeAction::Inject(event) => {
                        desktop.inject(event)?
                    }
                    NativeAction::ReleaseAll => desktop.release_all(),
                }
            }
            for _ in 0..64 {
                if unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } == 0 {
                    break;
                }
                if message.message == WM_QUIT {
                    return Ok(());
                }
                unsafe {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            if bounds_sample.elapsed().as_secs() >= 1 {
                if let Ok(bounds) = Bounds::current() {
                    CAPTURE.with(|slot| {
                        if let Some(capture) = slot.borrow_mut().as_mut() {
                            capture.bounds = bounds;
                        }
                    });
                }
                bounds_sample = Instant::now();
            }
            unsafe { MsgWaitForMultipleObjectsEx(0, null(), 8, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        }
        Ok(())
    })();
    drop(mouse_hook);
    drop(keyboard_hook);
    desktop.release_all();
    result
}
