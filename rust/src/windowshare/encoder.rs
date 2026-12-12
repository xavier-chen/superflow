use super::MAX_VIDEO;
use anyhow::{Result, ensure};
use oxideav_h264::encoder::session::{EncoderSession, SessionConfig};

pub(super) struct VideoEncoder {
    pub(super) size: (u32, u32),
    encoder: EncoderSession,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<u8>,
}

impl VideoEncoder {
    pub(super) fn new(size: (u32, u32)) -> Self {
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

    pub(super) fn frame(&mut self, mut rgb: impl FnMut(u32, u32) -> [i32; 3]) -> Result<Vec<u8>> {
        let (w, h) = self.size;
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let mut summed_u = 0;
                let mut summed_v = 0;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let [r, g, b] = rgb(x + dx, y + dy);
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
