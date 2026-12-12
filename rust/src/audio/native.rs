use crate::wire::PCM_BYTES;
use anyhow::{Context, Result, bail, ensure};
use cpal::{
    BufferSize, Device, Host, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
    SupportedBufferSize, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rtrb::{Consumer, Producer, RingBuffer};
use serde::Serialize;
use std::{
    io::{self, Read, Write},
    sync::mpsc::{self, SyncSender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

const SAMPLE_RATE: u32 = 48_000;
const RING_FRAMES: usize = 2400;
const WAIT: Duration = Duration::from_millis(2);
type Frame = [f32; 2];

#[derive(Serialize)]
struct AudioDevice {
    kind: &'static str,
    id: String,
    name: String,
    default: bool,
}

fn host() -> Result<Host> {
    // PipeWire exposes the same Pulse protocol, including each output monitor.
    #[cfg(target_os = "linux")]
    return Ok(cpal::host_from_id(cpal::HostId::PulseAudio)?);
    #[cfg(not(target_os = "linux"))]
    Ok(cpal::default_host())
}

fn find_device(host: &Host, id: &str, capture: bool) -> Result<Device> {
    if id.is_empty() {
        return if capture {
            host.default_input_device()
        } else {
            host.default_output_device()
        }
        .context("no default audio device");
    }
    let mut devices = if capture {
        host.input_devices()?
    } else {
        host.output_devices()?
    };
    devices
        .find(|device| {
            device.id().is_ok_and(|candidate| {
                // Go profiles store the backend-specific part of the ID.
                candidate.id() == id || candidate.to_string() == id
            })
        })
        .context("configured audio device is unavailable")
}

pub fn list() -> Result<()> {
    let host = host()?;
    let mut result = Vec::new();
    for capture in [false, true] {
        let (kind, default, devices) = if capture {
            (
                "capture",
                host.default_input_device(),
                host.input_devices()?,
            )
        } else {
            (
                "playback",
                host.default_output_device(),
                host.output_devices()?,
            )
        };
        let default_id = default.and_then(|device| device.id().ok());
        for device in devices {
            let (Ok(id), Ok(description)) = (device.id(), device.description()) else {
                continue;
            };
            result.push(AudioDevice {
                kind,
                default: default_id.as_ref() == Some(&id),
                id: id.id().into(),
                name: description.name().into(),
            });
        }
    }
    serde_json::to_writer_pretty(io::stdout().lock(), &result)?;
    Ok(())
}

fn capture_device(host: &Host, id: &str, loopback: bool) -> Result<(Device, bool)> {
    if !loopback {
        return Ok((find_device(host, id, true)?, true));
    }
    let output = find_device(host, id, false)?;
    #[cfg(target_os = "linux")]
    {
        let monitor = format!("{}.monitor", output.id()?.id());
        Ok((find_device(host, &monitor, true)?, true))
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(target_os = "macos")]
        ensure!(
            !output.supports_input(),
            "select a virtual capture device by ID for a combined input and output device"
        );
        Ok((output, false))
    }
}

fn low_latency_config(supported: &SupportedStreamConfig) -> StreamConfig {
    let mut config = supported.config();
    if let SupportedBufferSize::Range { min, max } = *supported.buffer_size() {
        config.buffer_size = BufferSize::Fixed((config.sample_rate / 100).clamp(min, max));
    }
    config
}

pub fn capture(id: &str, loopback: bool) -> Result<()> {
    let (device, input_config) = capture_device(&host()?, id, loopback)?;
    let supported = if input_config {
        device.default_input_config()?
    } else {
        device.default_output_config()?
    };
    let config = low_latency_config(&supported);
    ensure!(
        config.channels != 0 && config.sample_rate != 0,
        "invalid capture format"
    );
    let (producer, mut consumer) = RingBuffer::new(RING_FRAMES);
    let (errors, failure) = mpsc::sync_channel(1);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => capture_stream::<f32>(&device, config, producer, errors),
        SampleFormat::F64 => capture_stream::<f64>(&device, config, producer, errors),
        SampleFormat::I16 => capture_stream::<i16>(&device, config, producer, errors),
        SampleFormat::I24 => capture_stream::<cpal::I24>(&device, config, producer, errors),
        SampleFormat::I32 => capture_stream::<i32>(&device, config, producer, errors),
        SampleFormat::U16 => capture_stream::<u16>(&device, config, producer, errors),
        SampleFormat::U32 => capture_stream::<u32>(&device, config, producer, errors),
        format => bail!("unsupported capture sample format {format}"),
    }?;
    stream.play()?;
    let mut stdout = io::stdout().lock();
    let mut block = [0; PCM_BYTES];
    loop {
        if let Ok(error) = failure.try_recv() {
            return Err(error.into());
        }
        if consumer.slots() < PCM_BYTES / 4 {
            thread::sleep(WAIT);
            continue;
        }
        for bytes in block.as_chunks_mut::<4>().0 {
            let frame = consumer.pop().expect("validated available PCM");
            for (bytes, sample) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(frame) {
                *bytes = sample.to_sample::<i16>().to_le_bytes();
            }
        }
        stdout.write_all(&block)?;
        stdout.flush()?;
    }
}

fn capture_stream<T>(
    device: &Device,
    config: StreamConfig,
    mut producer: Producer<Frame>,
    errors: SyncSender<cpal::Error>,
) -> Result<Stream>
where
    T: SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = usize::from(config.channels);
    let mut previous = None;
    let mut phase = 0;
    Ok(device.build_input_stream::<T, _, _>(
        config,
        move |input, _| {
            for frame in input.chunks_exact(channels) {
                let pair = [
                    frame[0].to_sample::<f32>(),
                    frame.get(1).copied().unwrap_or(frame[0]).to_sample::<f32>(),
                ];
                let Some(last) = previous.replace(pair) else {
                    continue;
                };
                while phase < SAMPLE_RATE {
                    let sample = interpolate(last, pair, phase as f32 / SAMPLE_RATE as f32);
                    let _ = producer.push(sample);
                    phase += config.sample_rate;
                }
                phase -= SAMPLE_RATE;
            }
        },
        move |error| {
            let _ = errors.try_send(error);
        },
        Some(Duration::from_secs(2)),
    )?)
}

pub fn play(id: &str) -> Result<()> {
    let device = find_device(&host()?, id, false)?;
    let supported = device.default_output_config()?;
    let config = low_latency_config(&supported);
    ensure!(
        config.channels != 0 && config.sample_rate != 0,
        "invalid playback format"
    );
    let (mut producer, consumer) = RingBuffer::new(RING_FRAMES);
    let (errors, failure) = mpsc::sync_channel(1);
    let stream = match supported.sample_format() {
        SampleFormat::F32 => playback_stream::<f32>(&device, config, consumer, errors),
        SampleFormat::F64 => playback_stream::<f64>(&device, config, consumer, errors),
        SampleFormat::I16 => playback_stream::<i16>(&device, config, consumer, errors),
        SampleFormat::I24 => playback_stream::<cpal::I24>(&device, config, consumer, errors),
        SampleFormat::I32 => playback_stream::<i32>(&device, config, consumer, errors),
        SampleFormat::U16 => playback_stream::<u16>(&device, config, consumer, errors),
        SampleFormat::U32 => playback_stream::<u32>(&device, config, consumer, errors),
        format => bail!("unsupported playback sample format {format}"),
    }?;
    stream.play()?;
    let mut stdin = io::stdin().lock();
    let mut bytes = [0; PCM_BYTES];
    loop {
        match stdin.read_exact(&mut bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                let deadline = Instant::now() + Duration::from_millis(100);
                while producer.slots() < RING_FRAMES && Instant::now() < deadline {
                    thread::sleep(WAIT);
                }
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
        for frame in bytes.as_chunks::<4>().0 {
            loop {
                match failure.try_recv() {
                    Ok(error) => return Err(error.into()),
                    Err(TryRecvError::Disconnected) => bail!("audio playback ended"),
                    Err(TryRecvError::Empty) => {}
                }
                if producer.slots() > 0 {
                    break;
                }
                thread::sleep(WAIT);
            }
            let pair = [
                i16::from_le_bytes([frame[0], frame[1]]).to_sample::<f32>(),
                i16::from_le_bytes([frame[2], frame[3]]).to_sample::<f32>(),
            ];
            let _ = producer.push(pair);
        }
    }
}

fn playback_stream<T>(
    device: &Device,
    config: StreamConfig,
    mut consumer: Consumer<Frame>,
    errors: SyncSender<cpal::Error>,
) -> Result<Stream>
where
    T: SizedSample + cpal::FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    let mut last = [0.0; 2];
    let mut next = [0.0; 2];
    let mut phase = 0;
    Ok(device.build_output_stream::<T, _, _>(
        config,
        move |output, _| {
            for frame in output.chunks_exact_mut(channels) {
                while phase >= rate {
                    last = next;
                    next = consumer.pop().unwrap_or_default();
                    phase -= rate;
                }
                let [left, right] = interpolate(last, next, phase as f32 / rate as f32);
                if channels == 1 {
                    frame[0] = T::from_sample((left + right) * 0.5);
                } else {
                    frame[0] = T::from_sample(left);
                    frame[1] = T::from_sample(right);
                    frame[2..].fill(T::EQUILIBRIUM);
                }
                phase += SAMPLE_RATE;
            }
        },
        move |error| {
            let _ = errors.try_send(error);
        },
        Some(Duration::from_secs(2)),
    )?)
}

fn interpolate(left: Frame, right: Frame, fraction: f32) -> Frame {
    [
        left[0] + (right[0] - left[0]) * fraction,
        left[1] + (right[1] - left[1]) * fraction,
    ]
}
