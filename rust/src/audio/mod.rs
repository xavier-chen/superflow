use crate::{
    config::{Audio, AudioCodec as CodecPreference},
    wire::{AudioChannel as Channel, AudioCodec as Codec, AudioPacket, PCM_BYTES, PCM_SAMPLES},
};
use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use ruopus::{OpusDecoder, OpusEncoder, Packet};
use std::{
    collections::{BTreeMap, HashMap},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{broadcast, watch},
    task::JoinSet,
    time::{self, MissedTickBehavior},
};

const CHANNELS: [Channel; 2] = [Channel::System, Channel::Microphone];
const BLOCK_TIME: Duration = Duration::from_millis(5);
const SOURCE_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_PACKETS: u64 = 64;

pub struct Router {
    config: Audio,
    sources: Mutex<HashMap<(Arc<str>, Channel), Source>>,
    peers: Mutex<HashMap<Arc<str>, bool>>,
    gains: Mutex<HashMap<String, f64>>,
    plan: watch::Sender<Option<Codec>>,
    packets: broadcast::Sender<Bytes>,
}

impl Router {
    pub fn start(config: Audio, shutdown: watch::Receiver<bool>) -> (Arc<Self>, JoinSet<()>) {
        let (packets, _) = broadcast::channel(8);
        let (plan, _) = watch::channel(None);
        let router = Arc::new(Self {
            gains: Mutex::new(config.gains.clone()),
            config,
            sources: Mutex::new(HashMap::new()),
            peers: Mutex::new(HashMap::new()),
            plan,
            packets,
        });
        let mut workers = JoinSet::new();
        for channel in CHANNELS {
            if !router.capture_command(channel).is_empty() {
                workers.spawn(router.clone().capture(channel, shutdown.clone()));
            }
            if !router.playback_command(channel).is_empty() {
                workers.spawn(router.clone().play(channel, shutdown.clone()));
            }
        }
        (router, workers)
    }

    pub fn connect(&self, peer: Arc<str>, opus: bool) -> Option<broadcast::Receiver<Bytes>> {
        if !self.config.target.is_empty() && self.config.target.as_str() != peer.as_ref() {
            return None;
        }
        if CHANNELS
            .iter()
            .all(|channel| self.capture_command(*channel).is_empty())
        {
            return None;
        }
        let mut peers = self.peers.lock().expect("audio peers");
        let receiver = self.packets.subscribe();
        peers.insert(peer, opus);
        self.update_plan(&peers);
        Some(receiver)
    }

    pub fn disconnect(&self, peer: &str) {
        self.sources
            .lock()
            .expect("audio sources")
            .retain(|(name, _), _| &**name != peer);
        let mut peers = self.peers.lock().expect("audio peers");
        if peers.remove(peer).is_some() {
            self.update_plan(&peers);
        }
    }

    pub fn set_gain(&self, peer: String, gain: f64) {
        let mut gains = self.gains.lock().expect("audio volumes");
        if gains.len() < 64 || gains.contains_key(&peer) {
            gains.insert(peer, gain);
        }
    }

    fn update_plan(&self, peers: &HashMap<Arc<str>, bool>) {
        let codec = (!peers.is_empty()).then(|| match self.config.codec {
            CodecPreference::Pcm => Codec::Pcm,
            CodecPreference::Opus => Codec::Opus,
            CodecPreference::Auto if !peers.values().all(|opus| *opus) => Codec::Pcm,
            CodecPreference::Auto => Codec::Opus,
        });
        self.plan.send_if_modified(|plan| {
            if *plan == codec {
                return false;
            }
            *plan = codec;
            true
        });
    }

    pub fn receive(&self, peer: &Arc<str>, bytes: Bytes) {
        let Some(packet) = AudioPacket::read(bytes) else {
            return;
        };
        if self.playback_command(packet.channel).is_empty() {
            return;
        }
        let mut sources = self.sources.lock().expect("audio sources");
        let now = Instant::now();
        sources
            .entry((peer.clone(), packet.channel))
            .or_insert_with(|| {
                Source::new(packet.codec, Duration::from_millis(self.config.buffer_ms))
            })
            .push(packet, now);
    }

    fn capture_command(&self, channel: Channel) -> &[String] {
        match channel {
            Channel::System => &self.config.send_system,
            Channel::Microphone => &self.config.send_microphone,
        }
    }

    fn playback_command(&self, channel: Channel) -> &[String] {
        match channel {
            Channel::System => &self.config.play_system,
            Channel::Microphone => &self.config.play_microphone,
        }
    }

    async fn capture(self: Arc<Self>, channel: Channel, mut shutdown: watch::Receiver<bool>) {
        let mut plan = self.plan.subscribe();
        let mut sequence = 0;
        loop {
            let codec = *plan.borrow_and_update();
            if let Some(codec) = codec {
                let result = tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    _ = plan.changed() => continue,
                    result = self.capture_route(channel, codec, &mut sequence) => result,
                };
                if let Err(err) = result {
                    eprintln!("{channel:?} capture: {err}");
                }
                tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    _ = plan.changed() => {},
                    _ = time::sleep(SOURCE_TIMEOUT) => {},
                }
            } else {
                tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    _ = plan.changed() => {},
                }
            }
        }
    }

    async fn capture_route(
        &self,
        channel: Channel,
        codec: Codec,
        sequence: &mut u64,
    ) -> Result<()> {
        let mut child = command(self.capture_command(channel))?
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .context("start configured audio capture")?;
        let mut stdout = child.stdout.take().context("open audio capture pipe")?;
        let mut encoder = (codec == Codec::Opus).then(|| OpusEncoder::new(2));
        let mut block = vec![0; codec.samples() * 2];
        let mut float = [0.0; PCM_SAMPLES * 2];
        loop {
            stdout
                .read_exact(&mut block)
                .await
                .context("read PCM from capture")?;
            let encoded;
            let payload = if let Some(encoder) = &mut encoder {
                for (dst, src) in float.iter_mut().zip(block.as_chunks::<2>().0) {
                    *dst = f32::from(i16::from_le_bytes(*src)) / 32768.0;
                }
                encoded = encoder
                    .encode(&float, 160)
                    .map_err(|err| anyhow!("Opus encode: {err:?}"))?;
                &encoded
            } else {
                &block
            };
            let packet = AudioPacket::encode(channel, codec, *sequence, payload)?;
            *sequence += 1;
            let _ = self.packets.send(packet);
        }
    }

    async fn play(self: Arc<Self>, channel: Channel, mut shutdown: watch::Receiver<bool>) {
        loop {
            let result = tokio::select! {
                _ = shutdown.wait_for(|stop| *stop) => break,
                result = self.play_route(channel) => result,
            };
            if let Err(err) = result {
                eprintln!("{channel:?} playback: {err}");
            }
            tokio::select! {
                _ = shutdown.wait_for(|stop| *stop) => break,
                _ = time::sleep(SOURCE_TIMEOUT) => {},
            }
        }
    }

    async fn play_route(&self, channel: Channel) -> Result<()> {
        let mut child = command(self.playback_command(channel))?
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .context("start configured audio playback")?;
        let mut stdin = child.stdin.take().context("open audio playback pipe")?;
        let mut clock = time::interval(BLOCK_TIME);
        clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut block = [0; PCM_BYTES];
        loop {
            clock.tick().await;
            self.mix(channel, Instant::now(), &mut block);
            time::timeout(Duration::from_millis(250), stdin.write_all(&block))
                .await?
                .context("write PCM to playback")?;
        }
    }

    fn mix(&self, channel: Channel, now: Instant, block: &mut [u8; PCM_BYTES]) {
        let mut mixed = [0.0; PCM_SAMPLES];
        let gains = self.gains.lock().expect("audio volumes");
        for ((peer, kind), source) in self.sources.lock().expect("audio sources").iter_mut() {
            if *kind != channel {
                continue;
            }
            let gain = if channel == Channel::System {
                gains.get(&**peer).copied().unwrap_or(1.0)
            } else {
                1.0
            };
            if let Some(samples) = source.read(now) {
                for (dst, sample) in mixed.iter_mut().zip(samples) {
                    *dst += f64::from(*sample) * gain;
                }
            }
        }
        for (bytes, sample) in block.as_chunks_mut::<2>().0.iter_mut().zip(mixed) {
            *bytes = (sample.clamp(-32768.0, 32767.0) as i16).to_le_bytes();
        }
    }
}

fn command(args: &[String]) -> Result<Command> {
    let mut command = if args[0] == "@self" {
        Command::new(std::env::current_exe()?)
    } else {
        Command::new(&args[0])
    };
    command.args(&args[1..]).kill_on_drop(true);
    Ok(command)
}

struct Source {
    codec: Codec,
    decoder: Option<Box<OpusDecoder>>,
    buffer: Duration,
    packets: BTreeMap<u64, Bytes>,
    next: u64,
    latest: u64,
    ready: Option<Instant>,
    last: Option<Instant>,
    samples: [i16; PCM_SAMPLES * 2],
    offset: usize,
}

impl Source {
    fn new(codec: Codec, buffer: Duration) -> Self {
        Self {
            codec,
            decoder: (codec == Codec::Opus).then(|| Box::new(OpusDecoder::new(2))),
            buffer,
            packets: BTreeMap::new(),
            next: 0,
            latest: 0,
            ready: None,
            last: None,
            samples: [0; PCM_SAMPLES * 2],
            offset: 0,
        }
    }

    fn restart(&mut self, sequence: u64, ready: Instant) {
        self.packets.clear();
        self.offset = 0;
        self.next = sequence;
        self.ready = Some(ready);
    }

    fn push(&mut self, packet: AudioPacket, now: Instant) {
        let stale = self
            .last
            .is_none_or(|last| now.duration_since(last) > SOURCE_TIMEOUT);
        if packet.codec != self.codec {
            if !stale && packet.sequence <= self.latest {
                return;
            }
            *self = Source::new(packet.codec, self.buffer);
        }
        if stale || self.ready.is_none() {
            self.latest = packet.sequence;
            self.restart(packet.sequence, now + self.buffer);
        }
        let ready = self.ready.expect("initialized");
        if packet.sequence < self.next {
            if now < ready && self.next - packet.sequence < MAX_PACKETS {
                self.next = packet.sequence;
            } else {
                return;
            }
        }
        let packet_ms = if self.codec == Codec::Opus { 10 } else { 5 };
        if packet.sequence - self.next >= MAX_PACKETS || self.packets.len() >= MAX_PACKETS as usize
        {
            self.restart(packet.sequence, now + self.buffer);
        } else if now >= ready
            && self.packets.len() > (self.buffer.as_millis() / packet_ms) as usize + 8
        {
            self.restart(packet.sequence, now);
        }
        self.last = Some(now);
        self.latest = self.latest.max(packet.sequence);
        self.packets
            .entry(packet.sequence)
            .or_insert(packet.payload);
    }

    fn read(&mut self, now: Instant) -> Option<&[i16]> {
        if self.ready.is_none_or(|ready| now < ready)
            || self
                .last
                .is_none_or(|last| now.duration_since(last) > SOURCE_TIMEOUT)
        {
            return None;
        }
        if self.offset == 0 {
            let payload = self.packets.remove(&self.next);
            self.next = self.next.saturating_add(1);
            if let Some(decoder) = &mut self.decoder {
                // Go v2 sends ten milliseconds per Opus datagram.
                let valid = payload.as_deref().filter(|data| {
                    Packet::parse(data).is_ok_and(|packet| packet.duration() == BLOCK_TIME * 2)
                });
                if let Some(pcm) = valid.and_then(|data| decoder.decode_packet_i16(data).ok())
                    && pcm.len() == self.samples.len()
                {
                    self.samples.copy_from_slice(&pcm);
                } else {
                    self.samples.fill(0);
                    for (sample, value) in self.samples.iter_mut().zip(decoder.decode_lost(480)) {
                        *sample = (value * 32768.0).clamp(-32768.0, 32767.0) as i16;
                    }
                }
            } else if let Some(payload) = payload {
                for (sample, bytes) in self.samples.iter_mut().zip(payload.as_chunks::<2>().0) {
                    *sample = i16::from_le_bytes(*bytes);
                }
            } else {
                self.samples[..PCM_SAMPLES].fill(0);
            }
        }
        let start = self.offset;
        self.offset = (self.offset + PCM_SAMPLES) % self.codec.samples();
        Some(&self.samples[start..start + PCM_SAMPLES])
    }
}
pub mod native;
