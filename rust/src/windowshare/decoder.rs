use super::{Layout, MAX_PIXELS, MAX_SIDE};
use anyhow::{Context, Result, ensure};
use oxideav_h264::{
    h264_decoder::H264CodecDecoder,
    nal::parse_nal_unit,
    oxideav_core::{CodecId, Decoder, Error, Frame, Packet, TimeBase, VideoFrame},
    sps::Sps,
};

pub struct Pixels {
    pub layout: Layout,
    pub image: Vec<u32>,
}

pub struct VideoDecoder {
    state: H264CodecDecoder,
    layout: Layout,
    parameters: Vec<u8>,
    #[cfg(target_os = "macos")]
    native: Option<super::mac_video::NativeDecoder>,
}

impl VideoDecoder {
    pub fn new(layout: Layout) -> Self {
        Self {
            state: H264CodecDecoder::new(CodecId::new("h264")),
            layout,
            parameters: Vec::new(),
            #[cfg(target_os = "macos")]
            native: None,
        }
    }

    pub fn decode(&mut self, packet: &[u8]) -> Result<Option<Pixels>> {
        let header = packet
            .first_chunk::<4>()
            .context("missing H.264 parameter sets")?;
        let sps_end = 4 + usize::from(u16::from_be_bytes([header[0], header[1]]));
        let pps_end = sps_end + usize::from(u16::from_be_bytes([header[2], header[3]]));
        ensure!(
            sps_end > 4 && pps_end > sps_end && pps_end < packet.len(),
            "invalid H.264 parameter sizes"
        );
        let mut data = Vec::with_capacity(packet.len() + 12);
        if self.parameters != packet[4..pps_end] {
            let sps = &packet[4..sps_end];
            let pps = &packet[sps_end..pps_end];
            ensure!(
                sps[0] & 31 == 7 && pps[0] & 31 == 8,
                "invalid H.264 parameters"
            );
            let nal = parse_nal_unit(sps)?;
            let parsed = Sps::parse(&nal.rbsp)?;
            ensure!(
                parsed.bit_depth_luma_minus8 == 0
                    && parsed.bit_depth_chroma_minus8 == 0
                    && parsed.chroma_format_idc == 1
                    && parsed.frame_mbs_only_flag
                    && parsed.pic_width_in_mbs_minus1 < MAX_SIDE / 16
                    && parsed.pic_height_in_map_units_minus1 < MAX_SIDE / 16
                    && parsed.max_num_ref_frames <= 16
                    && parsed.cropped_dimensions() == (self.layout.width, self.layout.height),
                "H.264 parameters differ from the negotiated layout"
            );
            add_nal(&mut data, sps);
            add_nal(&mut data, pps);
            #[cfg(target_os = "macos")]
            {
                self.native = super::mac_video::NativeDecoder::new(sps, pps)
                    .map_err(|error| {
                        eprintln!("VideoToolbox decoder unavailable: {error}");
                    })
                    .ok();
            }
            self.parameters.clear();
            self.parameters.extend_from_slice(&packet[4..pps_end]);
        }
        let mut units = &packet[pps_end..];
        let mut slices = 0;
        while !units.is_empty() {
            let header = units
                .first_chunk::<4>()
                .context("truncated H.264 NAL header")?;
            let length = u32::from_be_bytes(*header) as usize;
            units = &units[4..];
            ensure!(
                (1..=units.len()).contains(&length),
                "invalid H.264 NAL length"
            );
            let (nal, next) = units.split_at(length);
            units = next;
            match nal[0] & 31 {
                1 | 5 => {
                    slices += 1;
                    add_nal(&mut data, nal);
                }
                6 | 9 | 12 => add_nal(&mut data, nal),
                _ => {}
            }
        }
        ensure!(slices > 0, "H.264 access unit has no picture");
        #[cfg(target_os = "macos")]
        if let Some(native) = &mut self.native {
            match native.decode(self.layout, &packet[pps_end..]) {
                Ok(pixels) => return Ok(Some(pixels)),
                Err(error) => {
                    eprintln!("VideoToolbox frame failed, using software decoding: {error}");
                    self.native.take();
                    let mut with_parameters = Vec::with_capacity(data.len() + pps_end + 8);
                    add_nal(&mut with_parameters, &packet[4..sps_end]);
                    add_nal(&mut with_parameters, &packet[sps_end..pps_end]);
                    with_parameters.extend_from_slice(&data);
                    data = with_parameters;
                }
            }
        }
        // The transport already supplies complete access units. Closing this
        // one lets the decoder output it without waiting on the next packet.
        add_nal(&mut data, &[0x09, 0xf0]);
        self.state
            .send_packet(&Packet::new(0, TimeBase::new(1, 30), data))?;
        let mut newest = None;
        loop {
            match self.state.receive_frame() {
                Ok(Frame::Video(frame)) => newest = Some(frame),
                Ok(_) => {}
                Err(Error::NeedMore) => break,
                Err(err) => return Err(err.into()),
            }
        }
        newest.map(|frame| pack(self.layout, frame)).transpose()
    }
}

fn add_nal(data: &mut Vec<u8>, bytes: &[u8]) {
    data.extend_from_slice(&[0, 0, 0, 1]);
    data.extend_from_slice(bytes);
}

fn pack(layout: Layout, frame: VideoFrame) -> Result<Pixels> {
    let (width, height) = (layout.width as usize, layout.height as usize);
    ensure!(
        layout.width * layout.height <= MAX_PIXELS,
        "decoded window frame is too large"
    );
    let [y, u, v] = frame.planes.as_slice() else {
        anyhow::bail!("expected three H.264 color planes")
    };
    for (plane, w, h) in [
        (y, width, height),
        (u, width / 2, height / 2),
        (v, width / 2, height / 2),
    ] {
        ensure!(
            plane.stride >= w
                && plane
                    .stride
                    .checked_mul(h)
                    .is_some_and(|size| size <= plane.data.len()),
            "invalid decoded window frame plane"
        );
    }
    let mut output = Vec::with_capacity(width * height);
    for row in 0..height {
        for x in 0..width {
            let luma = (i32::from(y.data[row * y.stride + x]) - 16) * 298;
            let cb = i32::from(u.data[(row / 2) * u.stride + x / 2]) - 128;
            let cr = i32::from(v.data[(row / 2) * v.stride + x / 2]) - 128;
            let r = ((luma + 409 * cr + 128) >> 8).clamp(0, 255) as u32;
            let g = ((luma - 100 * cb - 208 * cr + 128) >> 8).clamp(0, 255) as u32;
            let b = ((luma + 516 * cb + 128) >> 8).clamp(0, 255) as u32;
            output.push((r << 16) | (g << 8) | b);
        }
    }
    Ok(Pixels {
        layout,
        image: output,
    })
}
