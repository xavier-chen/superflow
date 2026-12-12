pub use super::mac_control::Bounds;
use super::mac_control::{self, Control};
use super::{SourceInfo, TargetKind, Viewport, encoder::VideoEncoder};
use crate::wire::Event;
use anyhow::{Context, Result, ensure};
use block2::RcBlock;
use objc2::{
    AnyThread,
    rc::{Retained, autoreleasepool},
    runtime::AnyClass,
};
use objc2_core_graphics::{CGDataProvider, CGImage};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCScreenshotManager, SCShareableContent, SCStreamConfiguration, SCWindow,
};
use std::{collections::HashSet, sync::mpsc, time::Duration};
use tokio::sync::OwnedSemaphorePermit;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
}

pub fn available() -> bool {
    AnyClass::get(c"SCScreenshotManager").is_some()
}

pub fn permitted() -> bool {
    // This reads the existing system permission without displaying a prompt.
    unsafe { CGPreflightScreenCaptureAccess() }
}

pub fn can_control() -> bool {
    mac_control::permitted()
}

pub struct Desktop;

impl Desktop {
    pub fn list(kind: TargetKind) -> Result<(Self, Vec<SourceInfo>)> {
        let targets = shareable(move |content| {
            let mut targets = Vec::new();
            let mut ids = HashSet::new();
            // The content is retained by ScreenCaptureKit for this callback.
            unsafe {
                if !matches!(kind, TargetKind::Window) {
                    for (index, display) in content.displays().iter().take(64).enumerate() {
                        let id = display.displayID();
                        if id != 0 && ids.insert(id) {
                            targets.push(SourceInfo {
                                id,
                                title: format!("Display {}", index + 1),
                                whole: true,
                                pid: None,
                            });
                        }
                    }
                }
                if !matches!(kind, TargetKind::Display) {
                    for window in content.windows().iter() {
                        if targets.len() == 64 {
                            break;
                        }
                        if window.windowLayer() != 0 || !window.isOnScreen() {
                            continue;
                        }
                        let id = window.windowID();
                        if id == 0 || !ids.insert(id) {
                            continue;
                        }
                        let Some(owner) = window.owningApplication() else {
                            continue;
                        };
                        let title = window
                            .title()
                            .map(|title| title.to_string())
                            .filter(|title| !title.trim().is_empty())
                            .unwrap_or_else(|| owner.applicationName().to_string());
                        let title: String = title
                            .trim()
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(96)
                            .collect();
                        if !title.is_empty() {
                            targets.push(SourceInfo {
                                id,
                                title,
                                whole: false,
                                pid: u32::try_from(owner.processID()).ok(),
                            });
                        }
                    }
                }
            }
            Ok(targets)
        })?;
        Ok((Self, targets))
    }

    pub fn open(self, target: SourceInfo, permit: OwnedSemaphorePermit) -> Result<Source> {
        let control = Control::new(target.id, target.pid, target.whole);
        let (filter, scale) = shareable(move |content| {
            // Construct an independent-window filter so occluding apps are not
            // composited into a selected window's image.
            let filter = unsafe {
                if target.whole {
                    let displays = content.displays();
                    let display = displays
                        .iter()
                        .find(|display| display.displayID() == target.id)
                        .context("the selected display is unavailable")?;
                    SCContentFilter::initWithDisplay_excludingWindows(
                        SCContentFilter::alloc(),
                        &display,
                        &NSArray::<SCWindow>::new(),
                    )
                } else {
                    let windows = content.windows();
                    let window = windows
                        .iter()
                        .find(|window| {
                            window.windowID() == target.id
                                && window.windowLayer() == 0
                                && window.isOnScreen()
                                && window
                                    .owningApplication()
                                    .and_then(|owner| u32::try_from(owner.processID()).ok())
                                    == target.pid
                        })
                        .context("the selected window is unavailable")?;
                    SCContentFilter::initWithDesktopIndependentWindow(
                        SCContentFilter::alloc(),
                        &window,
                    )
                }
            };
            let scale = unsafe { f64::from(filter.pointPixelScale()) };
            Ok((CaptureFilter(filter), scale))
        })?;
        Ok(Source {
            filter,
            scale,
            last_bounds: None,
            control,
            encoder: None,
            _permit: permit,
        })
    }
}

fn shareable<R, F>(read: F) -> Result<R>
where
    R: Send + 'static,
    F: Fn(&SCShareableContent) -> Result<R> + Send + 'static,
{
    let (send, receive) = mpsc::sync_channel(1);
    let done = RcBlock::new(
        move |content: *mut SCShareableContent, _error: *mut NSError| {
            let result = autoreleasepool(|_| {
                // ScreenCaptureKit guarantees that non-null completion arguments
                // remain valid throughout the callback.
                let content =
                    unsafe { content.as_ref() }.context("could not list macOS screen sources")?;
                read(content)
            });
            let _ = send.try_send(result);
        },
    );
    // The framework retains the block until it calls the completion handler.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &done,
        );
    }
    receive
        .recv_timeout(Duration::from_secs(4))
        .context("macOS screen source lookup timed out")?
}

struct CaptureFilter(Retained<SCContentFilter>);

// SCContentFilter is immutable after construction. The capture task owns it
// exclusively, and only passes a shared reference to ScreenCaptureKit.
unsafe impl Send for CaptureFilter {}

pub struct VideoFrame {
    pub size: (u32, u32),
    pub picture: Vec<u8>,
    pub bounds: Bounds,
    pub focused: bool,
}

pub struct Source {
    filter: CaptureFilter,
    scale: f64,
    last_bounds: Option<Bounds>,
    control: Control,
    encoder: Option<VideoEncoder>,
    _permit: OwnedSemaphorePermit,
}

impl Source {
    pub fn frame(&mut self, viewport: Viewport, controlled: bool) -> Result<Option<VideoFrame>> {
        let Some(bounds) = self.control.bounds(self.scale)? else {
            self.release();
            self.encoder = None;
            return Ok(None);
        };
        if self.last_bounds != Some(bounds) {
            self.release();
        }
        self.last_bounds = Some(bounds);
        let focused = !controlled || self.control.focused(bounds);
        if !focused {
            self.release();
        }
        let (width, height) = bounds.pixels();
        let size = viewport.fit(width, height);
        let (data, stride) = self.screenshot(size)?;
        if self
            .encoder
            .as_ref()
            .is_none_or(|encoder| encoder.size != size)
        {
            self.encoder = Some(VideoEncoder::new(size));
        }
        let picture = self
            .encoder
            .as_mut()
            .expect("initialized encoder")
            .frame(|x, y| {
                let i = y as usize * stride + x as usize * 4;
                [
                    i32::from(data[i + 2]),
                    i32::from(data[i + 1]),
                    i32::from(data[i]),
                ]
            })?;
        Ok(Some(VideoFrame {
            size,
            picture,
            bounds,
            focused,
        }))
    }

    fn screenshot(&self, size: (u32, u32)) -> Result<(Vec<u8>, usize)> {
        let (send, receive) = mpsc::sync_channel(1);
        let done = RcBlock::new(move |image: *mut CGImage, _error: *mut NSError| {
            // The CGImage and its provider are readable while the block runs.
            let data = unsafe { image.as_ref() }
                .context("the macOS window could not be captured")
                .and_then(|image| bgra(image, size));
            let _ = send.try_send(data);
        });
        // The filter is still owned by the capture task, which waits for the
        // asynchronous result. SDR screenshots use byte-ordered BGRA.
        unsafe {
            let config = SCStreamConfiguration::new();
            config.setWidth(size.0 as usize);
            config.setHeight(size.1 as usize);
            config.setPixelFormat(u32::from_be_bytes(*b"BGRA"));
            config.setShowsCursor(false);
            config.setCapturesAudio(false);
            config.setIgnoreShadowsSingleWindow(true);
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &self.filter.0,
                &config,
                Some(&done),
            );
        }
        receive
            .recv_timeout(Duration::from_secs(2))
            .context("macOS screen capture timed out")?
    }

    pub fn activate(&self) -> Result<()> {
        if let Some(bounds) = self.control.bounds(self.scale)? {
            self.control.activate(bounds);
        }
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.release();
        if let Some(bounds) = self.control.bounds(self.scale)? {
            self.control.resize(bounds, width, height);
        }
        Ok(())
    }

    pub fn inject(&mut self, event: Event, bounds: Bounds) -> Result<()> {
        self.control.inject(event, bounds)
    }

    pub fn release(&mut self) {
        if let Some(bounds) = self.last_bounds {
            self.control.release(bounds);
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.release();
    }
}

fn bgra(image: &CGImage, size: (u32, u32)) -> Result<(Vec<u8>, usize)> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let image = Some(image);
    ensure!(
        CGImage::width(image) == w
            && CGImage::height(image) == h
            && CGImage::bits_per_pixel(image) == 32
            && CGImage::bits_per_component(image) == 8,
        "unexpected macOS capture format"
    );
    let stride = CGImage::bytes_per_row(image);
    ensure!(
        (w * 4..=w * 4 + 4096).contains(&stride),
        "invalid macOS capture stride"
    );
    let provider = CGImage::data_provider(image).context("missing macOS capture pixels")?;
    let data = CGDataProvider::data(Some(&provider)).context("cannot read macOS capture pixels")?;
    ensure!(data.len() >= stride * h, "truncated macOS capture pixels");
    Ok((data.to_vec(), stride))
}
