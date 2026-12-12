use super::{MAX_VIDEO, SourceInfo, TargetKind, Viewport};
use crate::{
    linux::keymap,
    wire::{Event, Kind},
};
use anyhow::{Context, Result, ensure};
use oxideav_h264::encoder::session::{EncoderSession, SessionConfig};
use std::collections::{BTreeSet, HashSet};
use x11rb::{
    connection::Connection,
    image::Image,
    protocol::{
        composite::{ConnectionExt as _, Redirect},
        xproto::{
            Atom, AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ClientMessageEvent,
            ConfigureWindowAux, ConnectionExt as _, EventMask, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
            MOTION_NOTIFY_EVENT, MapState, Pixmap, Visualtype, Window,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};

const SOURCE_LIMIT: usize = 16 << 20;

pub fn available() -> bool {
    std::env::var_os("DISPLAY").is_some() && std::env::var_os("WAYLAND_DISPLAY").is_none()
}

pub struct Desktop {
    conn: RustConnection,
    root: Window,
}

impl Desktop {
    pub fn list(kind: TargetKind) -> Result<(Self, Vec<SourceInfo>)> {
        let (conn, index) = x11rb::connect(None)?;
        let root = conn.setup().roots[index].root;
        let desktop = Self { conn, root };
        let mut targets = Vec::new();
        if !matches!(kind, TargetKind::Window) {
            targets.push(SourceInfo {
                id: root,
                title: String::new(),
                whole: true,
                pid: None,
            });
        }
        if !matches!(kind, TargetKind::Display) {
            let mut ids = desktop.ids(root, "_NET_CLIENT_LIST_STACKING", AtomEnum::WINDOW, 1024);
            if ids.is_empty() {
                ids = desktop.ids(root, "_NET_CLIENT_LIST", AtomEnum::WINDOW, 1024);
            }
            let excluded: HashSet<_> = ["DESKTOP", "DOCK", "TOOLTIP", "NOTIFICATION"]
                .into_iter()
                .filter_map(|name| desktop.atom(&format!("_NET_WM_WINDOW_TYPE_{name}")))
                .collect();
            let mut seen = HashSet::new();
            for id in ids.into_iter().rev() {
                if targets.len() >= 64 {
                    break;
                }
                if id == 0 || id == root || !seen.insert(id) {
                    continue;
                }
                let types = desktop.ids(id, "_NET_WM_WINDOW_TYPE", AtomEnum::ATOM, 8);
                if types.iter().any(|kind| excluded.contains(kind)) {
                    continue;
                }
                let mut title = desktop.property(id, "_NET_WM_NAME", AtomEnum::ANY, 128);
                if title.is_empty() {
                    title = desktop.property(id, "WM_NAME", AtomEnum::ANY, 128);
                }
                let title: String = String::from_utf8_lossy(&title)
                    .trim_matches('\0')
                    .trim()
                    .chars()
                    .filter(|c| {
                        !c.is_control()
                            && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    })
                    .take(96)
                    .collect();
                if !title.is_empty() {
                    targets.push(SourceInfo {
                        id,
                        title,
                        whole: false,
                        pid: desktop.pid(id),
                    });
                }
            }
        }
        Ok((desktop, targets))
    }

    fn atom(&self, name: &str) -> Option<Atom> {
        let atom = self
            .conn
            .intern_atom(true, name.as_bytes())
            .ok()?
            .reply()
            .ok()?
            .atom;
        (atom != 0).then_some(atom)
    }

    fn property(&self, window: Window, name: &str, kind: AtomEnum, limit: u32) -> Vec<u8> {
        let result = || {
            let atom = self.atom(name)?;
            self.conn
                .get_property(false, window, atom, kind, 0, limit)
                .ok()?
                .reply()
                .ok()
        };
        result().map_or_else(Vec::new, |reply| reply.value)
    }

    fn ids(&self, window: Window, name: &str, kind: AtomEnum, limit: u32) -> Vec<u32> {
        let result = || {
            let atom = self.atom(name)?;
            let reply = self
                .conn
                .get_property(false, window, atom, kind, 0, limit)
                .ok()?
                .reply()
                .ok()?;
            Some(reply.value32()?.collect())
        };
        result().unwrap_or_default()
    }

    fn pid(&self, window: Window) -> Option<u32> {
        self.ids(window, "_NET_WM_PID", AtomEnum::CARDINAL, 1)
            .first()
            .copied()
    }

    pub fn open(
        self,
        target: SourceInfo,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<Source> {
        if !target.whole {
            ensure!(
                self.pid(target.id) == target.pid,
                "selected X11 window changed"
            );
            self.conn.composite_query_version(0, 4)?.reply()?;
        }
        let attributes = self.conn.get_window_attributes(target.id)?.reply()?;
        let visual = self
            .conn
            .setup()
            .roots
            .iter()
            .flat_map(|screen| &screen.allowed_depths)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.visual_id == attributes.visual)
            .filter(|visual| {
                visual.red_mask != 0 && visual.green_mask != 0 && visual.blue_mask != 0
            })
            .context("unsupported X11 visual")?
            .clone();
        Ok(Source {
            desktop: self,
            target,
            visual,
            pixmap: None,
            redirected: false,
            encoder: None,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            _permit: permit,
        })
    }
}

pub struct Source {
    desktop: Desktop,
    target: SourceInfo,
    visual: Visualtype,
    pixmap: Option<(Pixmap, u16, u16)>,
    redirected: bool,
    encoder: Option<VideoEncoder>,
    keys: BTreeSet<u8>,
    buttons: BTreeSet<u8>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
    border: u16,
}

impl Source {
    fn bounds(&self) -> Result<Option<Bounds>> {
        let id = self.target.id;
        let conn = &self.desktop.conn;
        let geometry = conn.get_geometry(id)?.reply()?;
        let mut x = 0;
        let mut y = 0;
        if !self.target.whole {
            let attributes = conn.get_window_attributes(id)?.reply()?;
            ensure!(
                self.desktop.pid(id) == self.target.pid,
                "shared X11 window changed"
            );
            let position = conn
                .translate_coordinates(id, self.desktop.root, 0, 0)?
                .reply()?;
            if attributes.map_state != MapState::VIEWABLE || !position.same_screen {
                return Ok(None);
            }
            x = position.dst_x;
            y = position.dst_y;
        }
        Ok(Some(Bounds {
            x,
            y,
            width: geometry.width,
            height: geometry.height,
            border: geometry.border_width,
        }))
    }

    pub fn frame(&mut self, view: Viewport, controlled: bool) -> Result<Option<VideoFrame>> {
        let Some(bounds) = self.bounds()? else {
            self.free_pixmap();
            self.encoder = None;
            self.release();
            return Ok(None);
        };
        let focused = !controlled || self.focused()?;
        if !focused {
            self.release();
        }
        let (width, height) = (bounds.width, bounds.height);
        ensure!(
            width != 0 && height != 0 && usize::from(width) * usize::from(height) <= SOURCE_LIMIT,
            "unsupported X11 capture dimensions"
        );
        let size = view.fit(width, height);
        let drawable = self.drawable(width, height)?;
        let border = if self.target.whole {
            0
        } else {
            i16::try_from(bounds.border)?
        };
        let (image, _) = Image::get(&self.desktop.conn, drawable, border, border, width, height)?;
        if self
            .encoder
            .as_ref()
            .is_none_or(|encoder| encoder.size != size)
        {
            self.encoder = Some(VideoEncoder::new(size));
        }
        let encoder = self.encoder.as_mut().expect("initialized encoder");
        let picture = encoder.frame(&image, &self.visual)?;
        Ok(Some(VideoFrame {
            size,
            picture,
            bounds,
            focused,
        }))
    }

    pub fn activate(&self) -> Result<()> {
        if !self.target.whole
            && let Some(atom) = self.desktop.atom("_NET_ACTIVE_WINDOW")
        {
            let event = ClientMessageEvent::new(32, self.target.id, atom, [2_u32, 0, 0, 0, 0]);
            self.desktop
                .conn
                .send_event(
                    false,
                    self.desktop.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    event,
                )?
                .check()?;
        }
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        if !self.target.whole {
            self.release();
            let conn = &self.desktop.conn;
            let screen = conn.get_geometry(self.desktop.root)?.reply()?;
            let dimensions = ConfigureWindowAux::new()
                .width(width.min(u32::from(screen.width)))
                .height(height.min(u32::from(screen.height)));
            // A window manager can refuse the request. The next capture uses the actual size.
            let _ = conn.configure_window(self.target.id, &dimensions)?.check();
        }
        Ok(())
    }

    fn ancestor(&self, mut window: Window, expected: Window) -> Result<bool> {
        for _ in 0..24 {
            if window == expected {
                return Ok(true);
            }
            if window == 0 || window == self.desktop.root {
                break;
            }
            window = self.desktop.conn.query_tree(window)?.reply()?.parent;
        }
        Ok(false)
    }

    fn focused(&self) -> Result<bool> {
        if self.target.whole {
            return Ok(true);
        }
        let target = self
            .desktop
            .ids(self.desktop.root, "_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, 1);
        let conn = &self.desktop.conn;
        if target.first() != Some(&self.target.id) {
            return Ok(false);
        }
        let focus = conn.get_input_focus()?.reply()?.focus;
        if focus < 2 {
            return Ok(false);
        }
        self.ancestor(focus, self.target.id)
    }

    pub fn inject(&mut self, event: Event, bounds: Bounds) -> Result<()> {
        if self.bounds()? != Some(bounds) || !self.focused()? {
            self.release();
            return Ok(());
        }
        if event.kind != Kind::Key {
            let x = i32::from(bounds.x) + (event.x * f64::from(bounds.width - 1)).round() as i32;
            let y = i32::from(bounds.y) + (event.y * f64::from(bounds.height - 1)).round() as i32;
            let root = self.desktop.root;
            let conn = &self.desktop.conn;
            let screen = conn.get_geometry(root)?.reply()?;
            if x < 0 || y < 0 || x >= i32::from(screen.width) || y >= i32::from(screen.height) {
                self.release();
                return Ok(());
            }
            let (x, y) = (i16::try_from(x)?, i16::try_from(y)?);
            if !self.target.whole {
                let root_hit = conn.translate_coordinates(root, root, x, y)?.reply()?.child;
                if root_hit == 0 || !self.ancestor(self.target.id, root_hit)? {
                    self.release();
                    return Ok(());
                }
            }
            self.fake(MOTION_NOTIFY_EVENT, 0, x, y)?;
        }
        match event.kind {
            Kind::Key => {
                if let Some(key) = keymap::to_x11(event.key) {
                    if event.down {
                        self.fake(KEY_PRESS_EVENT, key, 0, 0)?;
                        self.keys.insert(key);
                    } else if self.keys.contains(&key) {
                        self.fake(KEY_RELEASE_EVENT, key, 0, 0)?;
                        self.keys.remove(&key);
                    }
                }
            }
            Kind::Button => {
                let button = [1, 3, 2, 8, 9][usize::from(event.button - 1)];
                if event.down {
                    self.fake(BUTTON_PRESS_EVENT, button, 0, 0)?;
                    self.buttons.insert(button);
                } else if self.buttons.contains(&button) {
                    self.fake(BUTTON_RELEASE_EVENT, button, 0, 0)?;
                    self.buttons.remove(&button);
                }
            }
            Kind::Scroll => {
                for (delta, negative, positive) in [(event.dx, 6, 7), (event.dy, 5, 4)] {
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

    fn fake(&self, action: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.desktop
            .conn
            .xtest_fake_input(action, detail, 0, self.desktop.root, x, y, 0)?
            .check()?;
        Ok(())
    }

    pub fn release(&mut self) {
        for key in std::mem::take(&mut self.keys) {
            let _ = self.fake(KEY_RELEASE_EVENT, key, 0, 0);
        }
        for button in std::mem::take(&mut self.buttons) {
            let _ = self.fake(BUTTON_RELEASE_EVENT, button, 0, 0);
        }
    }

    fn drawable(&mut self, width: u16, height: u16) -> Result<Pixmap> {
        if self.target.whole {
            return Ok(self.desktop.root);
        }
        if let Some((pixmap, previous_width, previous_height)) = self.pixmap {
            if (width, height) == (previous_width, previous_height) {
                return Ok(pixmap);
            }
            self.free_pixmap();
        }
        let conn = &self.desktop.conn;
        let pixmap = conn.generate_id()?;
        let window = self.target.id;
        let result = conn.composite_name_window_pixmap(window, pixmap)?.check();
        if result.is_err() && !self.redirected {
            conn.composite_redirect_window(window, Redirect::AUTOMATIC)?
                .check()?;
            self.redirected = true;
            conn.composite_name_window_pixmap(window, pixmap)?.check()?;
        } else {
            result?;
        }
        self.pixmap = Some((pixmap, width, height));
        Ok(pixmap)
    }

    fn free_pixmap(&mut self) {
        if let Some((pixmap, _, _)) = self.pixmap.take() {
            let _ = self.desktop.conn.free_pixmap(pixmap);
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.release();
        self.free_pixmap();
        if self.redirected {
            let _ = self
                .desktop
                .conn
                .composite_unredirect_window(self.target.id, Redirect::AUTOMATIC);
        }
        let _ = self.desktop.conn.flush();
    }
}

pub struct VideoFrame {
    pub size: (u32, u32),
    pub picture: Vec<u8>,
    pub bounds: Bounds,
    pub focused: bool,
}

struct VideoEncoder {
    size: (u32, u32),
    encoder: EncoderSession,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<u8>,
}

impl VideoEncoder {
    fn new(size: (u32, u32)) -> Self {
        let pixels = (size.0 * size.1) as usize;
        let mut config = SessionConfig::constant_qp(size.0, size.1, 28).with_effort(0);
        config.gop_length = 60;
        let mut encoder = EncoderSession::new(config);
        encoder.set_threads(std::thread::available_parallelism().map_or(1, |n| n.get().min(4)));
        Self {
            size,
            encoder,
            y: vec![0; pixels],
            u: vec![0; pixels / 4],
            v: vec![0; pixels / 4],
            sps: Vec::new(),
            pps: Vec::new(),
        }
    }

    fn frame(&mut self, image: &Image<'_>, visual: &Visualtype) -> Result<Vec<u8>> {
        let (w, h) = self.size;
        let rgb = [visual.red_mask, visual.green_mask, visual.blue_mask].map(ChannelMask::new);
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let mut summed_u = 0;
                let mut summed_v = 0;
                for dy in 0..2 {
                    let sy = ((y + dy) * u32::from(image.height()) / h) as u16;
                    for dx in 0..2 {
                        let sx = ((x + dx) * u32::from(image.width()) / w) as u16;
                        let pixel = image.get_pixel(sx, sy);
                        let [r, g, b] = rgb.map(|mask| mask.channel(pixel));
                        self.y[((y + dy) * w + x + dx) as usize] =
                            ((66 * r + 129 * g + 25 * b + 128) / 256 + 16) as u8;
                        summed_u += -38 * r - 74 * g + 112 * b;
                        summed_v += 112 * r - 94 * g - 18 * b;
                    }
                }
                let at = (y / 2 * (w / 2) + x / 2) as usize;
                self.u[at] = ((summed_u + 512) >> 10).clamp(-128, 127) as i8 as u8 ^ 0x80;
                self.v[at] = ((summed_v + 512) >> 10).clamp(-128, 127) as i8 as u8 ^ 0x80;
            }
        }
        let frame = self.encoder.encode_frame(&self.y, &self.u, &self.v);
        pack_video(&frame.annex_b, &mut self.sps, &mut self.pps)
    }
}

#[derive(Clone, Copy)]
struct ChannelMask {
    mask: u32,
    shift: u32,
    maximum: u32,
}

impl ChannelMask {
    fn new(mask: u32) -> Self {
        let shift = mask.trailing_zeros();
        Self {
            mask,
            shift,
            maximum: mask >> shift,
        }
    }

    fn channel(self, pixel: u32) -> i32 {
        let data = (pixel & self.mask) >> self.shift;
        ((u64::from(data) * 255) / u64::from(self.maximum)) as i32
    }
}

fn pack_video(annex_b: &[u8], sps: &mut Vec<u8>, pps: &mut Vec<u8>) -> Result<Vec<u8>> {
    let mut sections = annex_b
        .windows(3)
        .enumerate()
        .filter_map(|(i, window)| (window == [0, 0, 1]).then_some(i))
        .peekable();
    let mut nals = Vec::new();
    while let Some(start) = sections.next() {
        let end = sections.peek().copied().unwrap_or(annex_b.len());
        let mut nal = &annex_b[start + 3..end];
        if end < annex_b.len() {
            while let Some(body) = nal.strip_suffix(&[0]) {
                nal = body;
            }
        }
        let Some(kind) = nal.first().map(|header| header & 31) else {
            continue;
        };
        match kind {
            7 => {
                sps.clear();
                sps.extend_from_slice(nal);
            }
            8 => {
                pps.clear();
                pps.extend_from_slice(nal);
            }
            _ => {
                nals.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                nals.extend_from_slice(nal);
            }
        }
    }
    let sps_len = u16::try_from(sps.len())?;
    let pps_len = u16::try_from(pps.len())?;
    let length = 4 + sps.len() + pps.len() + nals.len();
    ensure!(
        sps_len > 0 && pps_len > 0 && !nals.is_empty() && length <= MAX_VIDEO,
        "invalid H.264 frame"
    );
    let mut payload = Vec::with_capacity(length);
    payload.extend_from_slice(&sps_len.to_be_bytes());
    payload.extend_from_slice(&pps_len.to_be_bytes());
    payload.extend_from_slice(sps);
    payload.extend_from_slice(pps);
    payload.extend_from_slice(&nals);
    Ok(payload)
}
