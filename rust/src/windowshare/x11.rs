use super::{MAX_VIDEO, SourceInfo, TargetKind, Viewport};
use anyhow::{Context, Result, ensure};
use oxideav_h264::encoder::session::{EncoderSession, SessionConfig};
use std::collections::HashSet;
use x11rb::{
    connection::Connection,
    image::Image,
    protocol::{
        composite::{ConnectionExt as _, Redirect},
        xproto::{Atom, AtomEnum, ConnectionExt as _, MapState, Pixmap, Visualtype, Window},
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

    pub fn open(self, target: SourceInfo) -> Result<Source> {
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
}

impl Source {
    pub fn frame(&mut self, view: Viewport) -> Result<Option<VideoFrame>> {
        let id = self.target.id;
        let geometry = self.desktop.conn.get_geometry(id)?.reply()?;
        if !self.target.whole {
            let attributes = self.desktop.conn.get_window_attributes(id)?.reply()?;
            ensure!(
                self.desktop.pid(id) == self.target.pid,
                "shared X11 window changed"
            );
            if attributes.map_state != MapState::VIEWABLE {
                self.free_pixmap();
                self.encoder = None;
                return Ok(None);
            }
        }
        let (width, height) = (geometry.width, geometry.height);
        ensure!(
            width != 0 && height != 0 && usize::from(width) * usize::from(height) <= SOURCE_LIMIT,
            "unsupported X11 capture dimensions"
        );
        let size = view.fit(width, height);
        let drawable = self.drawable(width, height)?;
        let border = if self.target.whole {
            0
        } else {
            i16::try_from(geometry.border_width)?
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
        Ok(Some(VideoFrame { size, picture }))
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
