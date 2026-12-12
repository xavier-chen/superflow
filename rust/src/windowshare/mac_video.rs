use super::{Layout, MAX_VIDEO, decoder::Pixels, encoder::VideoEncoder};
use anyhow::{Context, Result, bail, ensure};
use block2::RcBlock;
use objc2_core_foundation::{
    CFDictionary, CFNumber, CFRetained, CFString, CFType, kCFBooleanFalse, kCFBooleanTrue,
};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex, kCMBlockBufferAssureMemoryNowFlag,
    kCMTimeInvalid, kCMVideoCodecType_H264,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_32BGRA,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionSession,
    VTEncodeInfoFlags, VTSessionSetProperty, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_ExpectedFrameRate,
    kVTCompressionPropertyKey_MaxKeyFrameInterval, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTProfileLevel_H264_Baseline_AutoLevel,
    kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
    kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder,
};
use std::{
    ptr::{self, NonNull},
    slice,
    sync::mpsc,
    time::Duration,
};

const FPS: i32 = 30;

pub(super) struct Encoder {
    pub size: (u32, u32),
    native: Option<NativeEncoder>,
    software: Option<VideoEncoder>,
}

impl Encoder {
    pub fn new(size: (u32, u32)) -> Self {
        let native = NativeEncoder::new(size)
            .map_err(|error| {
                eprintln!("VideoToolbox encoder unavailable: {error}");
            })
            .ok();
        Self {
            size,
            native,
            software: None,
        }
    }

    pub fn frame(&mut self, bgra: &[u8], stride: usize) -> Result<Vec<u8>> {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        ensure!(
            stride >= w * 4 && bgra.len() / stride >= h,
            "invalid BGRA screen pixels"
        );
        if let Some(native) = &mut self.native {
            match native.frame(bgra, stride, w, h) {
                Ok(frame) => return Ok(frame),
                Err(error) => {
                    eprintln!("VideoToolbox frame failed, using software encoding: {error}");
                    self.native.take();
                }
            }
        }
        self.software
            .get_or_insert_with(|| VideoEncoder::new(self.size))
            .frame(|x, y| {
                let i = y as usize * stride + x as usize * 4;
                [
                    i32::from(bgra[i + 2]),
                    i32::from(bgra[i + 1]),
                    i32::from(bgra[i]),
                ]
            })
    }
}

struct NativeEncoder {
    session: CFRetained<VTCompressionSession>,
    timestamp: i64,
}

// The capture task owns the session and calls it serially. VideoToolbox
// dispatches compression to its own threads and retains each pixel buffer.
unsafe impl Send for NativeEncoder {}

impl NativeEncoder {
    fn new(size: (u32, u32)) -> Result<Self> {
        unsafe {
            let enable = CFDictionary::<CFString, CFType>::from_slices(
                &[kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder],
                &[kCFBooleanTrue.unwrap()],
            );
            let bgra = CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32);
            let pixels = CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferPixelFormatTypeKey],
                &[&bgra],
            );
            let mut raw = ptr::null_mut();
            status(
                VTCompressionSession::create(
                    None,
                    size.0 as i32,
                    size.1 as i32,
                    kCMVideoCodecType_H264,
                    Some(enable.as_opaque()),
                    Some(pixels.as_opaque()),
                    None,
                    None,
                    ptr::null_mut(),
                    NonNull::from(&mut raw),
                ),
                "create encoder",
            )?;
            let encoder = Self {
                session: CFRetained::from_raw(
                    NonNull::new(raw).context("VideoToolbox returned no encoder")?,
                ),
                timestamp: 0,
            };
            let bitrate =
                CFNumber::new_i32((size.0 * size.1 * 3).clamp(450_000, 12_000_000) as i32);
            let fps = CFNumber::new_i32(FPS);
            let interval = CFNumber::new_i32(FPS * 2);
            let properties: [(&CFString, &CFType); 6] = [
                (kVTCompressionPropertyKey_RealTime, kCFBooleanTrue.unwrap()),
                (
                    kVTCompressionPropertyKey_AllowFrameReordering,
                    kCFBooleanFalse.unwrap(),
                ),
                (
                    kVTCompressionPropertyKey_ProfileLevel,
                    kVTProfileLevel_H264_Baseline_AutoLevel,
                ),
                (kVTCompressionPropertyKey_ExpectedFrameRate, &fps),
                (kVTCompressionPropertyKey_MaxKeyFrameInterval, &interval),
                (kVTCompressionPropertyKey_AverageBitRate, &bitrate),
            ];
            for (key, value) in properties {
                status(
                    VTSessionSetProperty(&encoder.session, key, Some(value)),
                    "configure encoder",
                )?;
            }
            status(
                encoder.session.prepare_to_encode_frames(),
                "prepare encoder",
            )?;
            Ok(encoder)
        }
    }

    fn frame(
        &mut self,
        bgra: &[u8],
        stride: usize,
        width: usize,
        height: usize,
    ) -> Result<Vec<u8>> {
        let (send, receive) = mpsc::sync_channel(1);
        let callback = RcBlock::new(
            move |code: i32, _: VTEncodeInfoFlags, sample: *mut CMSampleBuffer| {
                let output = status(code, "encode image").and_then(|()| {
                    // The compression callback owns the sample for this invocation.
                    pack(unsafe { sample.as_ref() }.context("VideoToolbox dropped the frame")?)
                });
                let _ = send.try_send(output);
            },
        );
        unsafe {
            let pool = self
                .session
                .pixel_buffer_pool()
                .context("encoder has no pixel pool")?;
            let mut raw = ptr::null_mut();
            status(
                CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut raw)),
                "allocate video pixels",
            )?;
            let pixels =
                CFRetained::from_raw(NonNull::new(raw).context("encoder returned no pixels")?);
            let flags = CVPixelBufferLockFlags::empty();
            status(
                CVPixelBufferLockBaseAddress(&pixels, flags),
                "lock video pixels",
            )?;
            let copied = copy_pixels(&pixels, bgra, stride, width, height);
            status(
                CVPixelBufferUnlockBaseAddress(&pixels, flags),
                "unlock video pixels",
            )?;
            copied?;
            let timestamp = CMTime::new(self.timestamp, FPS);
            self.timestamp += 1;
            status(
                self.session.encode_frame_with_output_handler(
                    &pixels,
                    timestamp,
                    CMTime::new(1, FPS),
                    None,
                    ptr::null_mut(),
                    RcBlock::as_ptr(&callback),
                ),
                "submit video frame",
            )?;
            status(
                self.session.complete_frames(timestamp),
                "complete video frame",
            )?;
        }
        receive
            .recv_timeout(Duration::from_secs(1))
            .context("VideoToolbox produced no frame")?
    }
}

impl Drop for NativeEncoder {
    fn drop(&mut self) {
        unsafe { self.session.invalidate() };
    }
}

fn status(code: i32, operation: &str) -> Result<()> {
    ensure!(code == 0, "{operation} returned OSStatus {code}");
    Ok(())
}

// The pool owns locked BGRA memory. Only write complete active rows.
unsafe fn copy_pixels(
    pixel: &CVPixelBuffer,
    bgra: &[u8],
    stride: usize,
    width: usize,
    height: usize,
) -> Result<()> {
    let row_size = width * 4;
    let dest_stride = CVPixelBufferGetBytesPerRow(pixel);
    let dest = CVPixelBufferGetBaseAddress(pixel).cast::<u8>();
    ensure!(
        !dest.is_null()
            && dest_stride >= row_size
            && CVPixelBufferGetWidth(pixel) == width
            && CVPixelBufferGetHeight(pixel) == height,
        "unexpected VideoToolbox row layout"
    );
    for y in 0..height {
        let src = &bgra[y * stride..][..row_size];
        unsafe { ptr::copy_nonoverlapping(src.as_ptr(), dest.add(y * dest_stride), row_size) };
    }
    Ok(())
}

fn pack(sample: &CMSampleBuffer) -> Result<Vec<u8>> {
    let format = unsafe { sample.format_description() }.context("missing H.264 format")?;
    let sps = parameter(&format, 0)?;
    let pps = parameter(&format, 1)?;
    let block = unsafe { sample.data_buffer() }.context("missing H.264 data")?;
    let length = unsafe { block.data_length() };
    let header = 4 + sps.len() + pps.len();
    ensure!(
        (1..=MAX_VIDEO.saturating_sub(header)).contains(&length),
        "invalid compressed frame size"
    );
    let mut data = Vec::with_capacity(header + length);
    data.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    data.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    data.extend_from_slice(sps);
    data.extend_from_slice(pps);
    data.resize(header + length, 0);
    let destination = NonNull::from(&mut data[header]).cast();
    status(
        unsafe { block.copy_data_bytes(0, length, destination) },
        "read H.264 data",
    )?;
    Ok(data)
}

pub(super) struct NativeDecoder {
    session: CFRetained<VTDecompressionSession>,
    format: CFRetained<CMFormatDescription>,
    timestamp: i64,
}

// The viewer exclusively owns the session and submits frames in stream order.
unsafe impl Send for NativeDecoder {}

impl NativeDecoder {
    pub fn new(sps: &[u8], pps: &[u8]) -> Result<Self> {
        ensure!(
            !sps.is_empty() && !pps.is_empty(),
            "missing H.264 parameters"
        );
        unsafe {
            let mut pointers = [NonNull::from(&sps[0]), NonNull::from(&pps[0])];
            let mut sizes = [sps.len(), pps.len()];
            let mut raw: *const CMFormatDescription = ptr::null();
            status(
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    2,
                    NonNull::new(pointers.as_mut_ptr()).expect("parameter pointer array"),
                    NonNull::new(sizes.as_mut_ptr()).expect("parameter size array"),
                    4,
                    NonNull::from(&mut raw),
                ),
                "read video format",
            )?;
            let format = CFRetained::from_raw(
                NonNull::new(raw.cast_mut()).context("VideoToolbox returned no format")?,
            );
            let enable = CFDictionary::<CFString, CFType>::from_slices(
                &[kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder],
                &[kCFBooleanTrue.unwrap()],
            );
            let bgra = CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32);
            let pixels = CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferPixelFormatTypeKey],
                &[&bgra],
            );
            let mut raw = ptr::null_mut();
            status(
                VTDecompressionSession::create(
                    None,
                    &format,
                    Some(enable.as_opaque()),
                    Some(pixels.as_opaque()),
                    ptr::null(),
                    NonNull::from(&mut raw),
                ),
                "create decoder",
            )?;
            Ok(Self {
                session: CFRetained::from_raw(
                    NonNull::new(raw).context("VideoToolbox returned no decoder")?,
                ),
                format,
                timestamp: 0,
            })
        }
    }

    pub fn decode(&mut self, layout: Layout, data: &[u8]) -> Result<Pixels> {
        let (send, receive) = mpsc::sync_channel(1);
        let callback = RcBlock::new(
            move |code: i32,
                  _: VTDecodeInfoFlags,
                  pixel: *mut CVPixelBuffer,
                  _: CMTime,
                  _: CMTime| {
                let output = status(code, "decode image").and_then(|()| {
                    // The callback retains the pixel buffer while it is read.
                    read_pixels(
                        layout,
                        unsafe { pixel.as_ref() }.context("VideoToolbox dropped the image")?,
                    )
                });
                let _ = send.try_send(output);
            },
        );
        ensure!(!data.is_empty(), "missing H.264 data");
        unsafe {
            let length = data.len();
            let mut raw = ptr::null_mut();
            status(
                CMBlockBuffer::create_with_memory_block(
                    None,
                    ptr::null_mut(),
                    length,
                    None,
                    ptr::null(),
                    0,
                    length,
                    kCMBlockBufferAssureMemoryNowFlag,
                    NonNull::from(&mut raw),
                ),
                "allocate compressed sample",
            )?;
            let block =
                CFRetained::from_raw(NonNull::new(raw).context("CoreMedia returned no buffer")?);
            status(
                CMBlockBuffer::replace_data_bytes(
                    NonNull::from(&data[0]).cast(),
                    &block,
                    0,
                    length,
                ),
                "copy compressed sample",
            )?;
            let timing = CMSampleTimingInfo {
                duration: CMTime::new(1, FPS),
                presentationTimeStamp: CMTime::new(self.timestamp, FPS),
                decodeTimeStamp: kCMTimeInvalid,
            };
            self.timestamp += 1;
            let mut raw = ptr::null_mut();
            status(
                CMSampleBuffer::create_ready(
                    None,
                    Some(&block),
                    Some(&self.format),
                    1,
                    1,
                    &timing,
                    1,
                    &length,
                    NonNull::from(&mut raw),
                ),
                "prepare compressed sample",
            )?;
            let sample =
                CFRetained::from_raw(NonNull::new(raw).context("CoreMedia returned no sample")?);
            status(
                self.session.decode_frame_with_output_handler(
                    &sample,
                    VTDecodeFrameFlags::empty(),
                    ptr::null_mut(),
                    RcBlock::as_ptr(&callback),
                ),
                "submit compressed sample",
            )?;
        }
        receive
            .recv_timeout(Duration::from_secs(1))
            .context("VideoToolbox produced no image")?
    }
}

impl Drop for NativeDecoder {
    fn drop(&mut self) {
        unsafe { self.session.invalidate() };
    }
}

fn read_pixels(layout: Layout, pixel: &CVPixelBuffer) -> Result<Pixels> {
    ensure!(
        CVPixelBufferGetPixelFormatType(pixel) == kCVPixelFormatType_32BGRA
            && CVPixelBufferGetWidth(pixel) == layout.width as usize
            && CVPixelBufferGetHeight(pixel) == layout.height as usize,
        "unexpected decoded pixel layout"
    );
    let flags = CVPixelBufferLockFlags::ReadOnly;
    unsafe {
        status(
            CVPixelBufferLockBaseAddress(pixel, flags),
            "lock decoded pixels",
        )?;
    }
    let width = layout.width as usize;
    let height = layout.height as usize;
    let stride = CVPixelBufferGetBytesPerRow(pixel);
    let base = CVPixelBufferGetBaseAddress(pixel).cast::<u8>();
    let result = if stride >= width * 4 && !base.is_null() {
        let mut image = Vec::with_capacity(width * height);
        for y in 0..height {
            // Only the active row is read while the backing buffer is locked.
            let row = unsafe { slice::from_raw_parts(base.add(y * stride), width * 4) };
            image.extend(
                row.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|pixel| u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0])),
            );
        }
        Ok(Pixels { layout, image })
    } else {
        Err(anyhow::anyhow!("unexpected decoded row layout"))
    };
    unsafe {
        status(
            CVPixelBufferUnlockBaseAddress(pixel, flags),
            "unlock decoded pixels",
        )?;
    }
    result
}

fn parameter(format: &CMFormatDescription, index: usize) -> Result<&[u8]> {
    let (mut data, mut size, mut length_width) = (ptr::null(), 0, 0);
    status(
        unsafe {
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                format,
                index,
                &mut data,
                &mut size,
                ptr::null_mut(),
                &mut length_width,
            )
        },
        "read H.264 parameters",
    )?;
    if data.is_null() || !(1..=u16::MAX as usize).contains(&size) || length_width != 4 {
        bail!("invalid H.264 parameter set");
    }
    // The data remains valid while the format description is retained.
    Ok(unsafe { slice::from_raw_parts(data, size) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windowshare::{Layout, decoder::VideoDecoder};
    use objc2_video_toolbox::{
        VTSessionCopyProperty, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
    };

    #[test]
    fn videotoolbox_round_trips_synthetic_frames() -> Result<()> {
        let (width, height) = (320, 180);
        let mut codec = NativeEncoder::new((width, height))?;
        let mut hardware: *mut CFType = ptr::null_mut();
        unsafe {
            if VTSessionCopyProperty(
                &codec.session,
                kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
                None,
                ptr::from_mut(&mut hardware).cast(),
            ) == 0
                && let Some(hardware) = NonNull::new(hardware)
            {
                let hardware = CFRetained::from_raw(hardware);
                eprintln!(
                    "VideoToolbox hardware encoder enabled: {}",
                    ptr::eq(&*hardware, kCFBooleanTrue.unwrap() as &CFType)
                );
            }
        }
        let mut decoder = VideoDecoder::new(Layout {
            epoch: 1,
            width,
            height,
        });
        let mut raw = [38u8, 57, 222, 255].repeat((width * height) as usize);
        for frame in 0..3 {
            raw[2] = 220 + frame;
            let compressed =
                codec.frame(&raw, width as usize * 4, width as usize, height as usize)?;
            assert!(compressed.len() < raw.len() / 10);
            let decoded = decoder
                .decode(&compressed)?
                .context("missing decoded pixels")?;
            let color = decoded.image[(width * height / 2 + width / 2) as usize];
            assert!(
                (color >> 16) > 150 && ((color >> 8) & 255) < 130 && (color & 255) < 110,
                "unexpected color {color:06x}"
            );
        }
        Ok(())
    }
}
