use crate::{
    macos::{Injector, Rect},
    wire::{Event, Kind},
};
use anyhow::Result;
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
use objc2_application_services::{AXError, AXIsProcessTrusted, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect,
    CGSize,
};
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayIsActive, CGDisplayPixelsWide, CGSessionCopyCurrentDictionary,
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowBounds, kCGWindowIsOnscreen,
    kCGWindowNumber, kCGWindowOwnerPID,
};
use std::ptr::NonNull;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub rect: CGRect,
    pub scale: f64,
}

impl Bounds {
    pub fn pixels(self) -> (u16, u16) {
        (
            (self.rect.size.width * self.scale).round() as u16,
            (self.rect.size.height * self.scale).round() as u16,
        )
    }

    fn accepts(self, point: CGPoint) -> bool {
        contains(self.rect, point)
    }

    fn injector_rect(self) -> Rect {
        Rect::new(
            self.rect.origin.x,
            self.rect.origin.y,
            self.rect.size.width,
            self.rect.size.height,
        )
    }
}

pub struct Control {
    id: u32,
    pid: Option<i32>,
    display: bool,
    injector: Injector,
    posted: bool,
}

pub fn permitted() -> bool {
    // Read the user's existing Accessibility grant without opening a prompt.
    unsafe { AXIsProcessTrusted() }
}

impl Control {
    pub fn new(id: u32, pid: Option<u32>, display: bool) -> Self {
        Self {
            id,
            pid: pid.and_then(|pid| i32::try_from(pid).ok()),
            display,
            injector: Injector::new(false),
            posted: false,
        }
    }

    pub fn bounds(&self, scale: f64) -> Result<Option<Bounds>> {
        if !unlocked() {
            return Ok(None);
        }
        let (rect, scale) = if self.display {
            anyhow::ensure!(CGDisplayIsActive(self.id), "the shared display closed");
            let rect = CGDisplayBounds(self.id);
            let scale = CGDisplayPixelsWide(self.id) as f64 / rect.size.width.max(1.0);
            (rect, scale)
        } else {
            let windows =
                CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, self.id)
                    .ok_or_else(|| anyhow::anyhow!("the shared macOS window closed"))?;
            // WindowServer objects are CF values of documented types.
            let windows = unsafe { windows.cast_unchecked::<CFType>() };
            let window = windows
                .get(0)
                .and_then(|item| item.downcast::<CFDictionary>().ok())
                .ok_or_else(|| anyhow::anyhow!("the shared macOS window closed"))?;
            // WindowServer documents these as immutable CFString keys.
            let pid = number(&window, unsafe { kCGWindowOwnerPID })
                .and_then(|pid| i32::try_from(pid).ok());
            anyhow::ensure!(pid == self.pid, "the shared macOS window changed");
            if !flag(&window, unsafe { kCGWindowIsOnscreen }).unwrap_or(false) {
                return Ok(None);
            }
            let Some(rect) = window_rect(&window) else {
                return Ok(None);
            };
            (rect, scale)
        };
        if !(1.0..=32768.0).contains(&rect.size.width)
            || !(1.0..=32768.0).contains(&rect.size.height)
            || !rect.origin.x.is_finite()
            || !rect.origin.y.is_finite()
            || !(0.5..=8.0).contains(&scale)
        {
            return Ok(None);
        }
        Ok(Some(Bounds { rect, scale }))
    }

    pub fn focused(&self, bounds: Bounds) -> bool {
        let Some(front) = NSWorkspace::sharedWorkspace().frontmostApplication() else {
            return false;
        };
        let pid = front.processIdentifier();
        if pid <= 0 || (!self.display && Some(pid) != self.pid) {
            return false;
        }
        let application = application(pid);
        let focused = attribute(&application, "AXFocusedWindow")
            .and_then(|value| value.downcast::<AXUIElement>().ok());
        let Some(rect) = focused.as_deref().and_then(ax_rect) else {
            return false;
        };
        if self.display {
            bounds.accepts(CGPoint::new(
                rect.origin.x + rect.size.width / 2.0,
                rect.origin.y + rect.size.height / 2.0,
            ))
        } else {
            matching(bounds.rect, rect)
        }
    }

    pub fn activate(&self, bounds: Bounds) {
        if let Some(pid) = self.pid
            && let Some(window) = self.selected_ax(bounds)
        {
            let action = CFString::from_str("AXRaise");
            // This only targets the matching accessibility window.
            let _ = unsafe { window.perform_action(&action) };
            if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
                let _ = app.activateWithOptions(NSApplicationActivationOptions::empty());
            }
        }
    }

    pub fn resize(&self, bounds: Bounds, width: u32, height: u32) {
        if let Some(window) = self.selected_ax(bounds) {
            let mut size = CGSize::new(f64::from(width), f64::from(height));
            // AXValue copies a CGSize sent by reference for the duration of the call.
            unsafe {
                if let Some(value) =
                    AXValue::new(AXValueType::CGSize, NonNull::from(&mut size).cast())
                {
                    let _ =
                        window.set_attribute_value(&CFString::from_str("AXSize"), value.as_ref());
                }
            }
        }
    }

    fn selected_ax(&self, bounds: Bounds) -> Option<CFRetained<AXUIElement>> {
        let app = application(self.pid?);
        let windows = attribute(&app, "AXWindows")?.downcast::<CFArray>().ok()?;
        // AXWindows contains Core Foundation accessibility objects.
        let windows = unsafe { windows.cast_unchecked::<CFType>() };
        let mut found = None;
        for value in windows.iter() {
            let Ok(window) = value.downcast::<AXUIElement>() else {
                continue;
            };
            if ax_rect(&window).is_some_and(|rect| matching(bounds.rect, rect)) {
                if found.is_some() {
                    return None;
                }
                found = Some(window);
            }
        }
        found
    }

    pub fn inject(&mut self, event: Event, rendered: Bounds) -> Result<()> {
        if self.bounds(rendered.scale)? != Some(rendered) || !self.focused(rendered) {
            self.release(rendered);
            return Ok(());
        }
        if event.kind != Kind::Key {
            let point = CGPoint::new(
                rendered.rect.origin.x + event.x * (rendered.rect.size.width - 1.0).max(0.0),
                rendered.rect.origin.y + event.y * (rendered.rect.size.height - 1.0).max(0.0),
            );
            if !self.display && window_at(point) != Some(self.id) {
                self.release(rendered);
                return Ok(());
            }
            self.injector.inject(
                Event::new(Kind::Move).at(event.x, event.y),
                &rendered.injector_rect(),
            )?;
            if event.kind == Kind::Move {
                return Ok(());
            }
        }
        self.injector.inject(event, &rendered.injector_rect())?;
        self.posted = true;
        Ok(())
    }

    pub fn release(&mut self, bounds: Bounds) {
        if self.posted {
            self.injector.release_all(&bounds.injector_rect());
            self.posted = false;
        }
    }
}

fn application(pid: i32) -> CFRetained<AXUIElement> {
    // AX calls to a hung application must not hold up the video stream.
    unsafe {
        let element = AXUIElement::new_application(pid);
        let _ = element.set_messaging_timeout(0.05);
        element
    }
}

fn attribute(element: &AXUIElement, key: &str) -> Option<CFRetained<CFType>> {
    let key = CFString::from_str(key);
    let mut raw = std::ptr::null();
    // A successful Copy call returns an owned Core Foundation reference.
    let result = unsafe { element.copy_attribute_value(&key, NonNull::from(&mut raw)) };
    if result == AXError::Success {
        NonNull::new(raw.cast_mut()).map(|pointer| unsafe { CFRetained::from_raw(pointer) })
    } else {
        None
    }
}

fn ax_rect(window: &AXUIElement) -> Option<CGRect> {
    let position = attribute(window, "AXPosition")?
        .downcast::<AXValue>()
        .ok()?;
    let dimensions = attribute(window, "AXSize")?.downcast::<AXValue>().ok()?;
    let mut point = CGPoint::new(0.0, 0.0);
    let mut size = CGSize::new(0.0, 0.0);
    // The output storage matches the two typed AX values.
    unsafe {
        (position.value(AXValueType::CGPoint, NonNull::from(&mut point).cast())
            && dimensions.value(AXValueType::CGSize, NonNull::from(&mut size).cast()))
        .then(|| CGRect::new(point, size))
    }
}

fn matching(first: CGRect, second: CGRect) -> bool {
    (first.origin.x - second.origin.x).abs() <= 2.0
        && (first.origin.y - second.origin.y).abs() <= 2.0
        && (first.size.width - second.size.width).abs() <= 2.0
        && (first.size.height - second.size.height).abs() <= 2.0
}

fn contains(rect: CGRect, point: CGPoint) -> bool {
    point.x >= rect.origin.x
        && point.y >= rect.origin.y
        && point.x < rect.origin.x + rect.size.width
        && point.y < rect.origin.y + rect.size.height
}

fn unlocked() -> bool {
    let Some(session) = CGSessionCopyCurrentDictionary() else {
        return false;
    };
    flag(&session, &CFString::from_str("kCGSSessionOnConsoleKey")).unwrap_or(false)
        && !flag(&session, &CFString::from_str("CGSSessionScreenIsLocked")).unwrap_or(false)
}

fn entry(dictionary: &CFDictionary, key: &CFString) -> Option<CFRetained<CFType>> {
    // WindowServer returns dictionaries with string keys and CF object values.
    unsafe { dictionary.cast_unchecked::<CFString, CFType>() }.get(key)
}

fn number(dictionary: &CFDictionary, key: &CFString) -> Option<i64> {
    entry(dictionary, key)?
        .downcast::<CFNumber>()
        .ok()?
        .as_i64()
}

fn flag(dictionary: &CFDictionary, key: &CFString) -> Option<bool> {
    Some(
        entry(dictionary, key)?
            .downcast::<CFBoolean>()
            .ok()?
            .value(),
    )
}

fn window_rect(window: &CFDictionary) -> Option<CGRect> {
    let rect = entry(window, unsafe { kCGWindowBounds })?
        .downcast::<CFDictionary>()
        .ok()?;
    let read = |name| {
        entry(&rect, &CFString::from_str(name))?
            .downcast::<CFNumber>()
            .ok()?
            .as_f64()
    };
    Some(CGRect::new(
        CGPoint::new(read("X")?, read("Y")?),
        CGSize::new(read("Width")?, read("Height")?),
    ))
}

fn window_at(point: CGPoint) -> Option<u32> {
    let windows = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    )?;
    // WindowServer objects are CF values of documented types.
    let windows = unsafe { windows.cast_unchecked::<CFType>() };
    for window in windows.iter() {
        let Ok(window) = window.downcast::<CFDictionary>() else {
            continue;
        };
        if window_rect(&window).is_some_and(|rect| contains(rect, point)) {
            return number(&window, unsafe { kCGWindowNumber })
                .and_then(|id| u32::try_from(id).ok());
        }
    }
    None
}
