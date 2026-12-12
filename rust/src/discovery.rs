use crate::config::{Profile, valid_id, valid_name};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::UdpSocket, sync::watch, task::JoinHandle, time};

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 42, 80);
const PORT: u16 = 42801;
const PROTOCOL: &str = "superflow/2";
const QUERY: &[u8] = br#"{"protocol":"superflow/2","query":true}"#;
const MAX_PACKET: usize = 768;
const MAX_DEVICES: usize = 128;
const EXPIRY: Duration = Duration::from_secs(12);

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Announcement {
    protocol: String,
    id: String,
    name: String,
    os: String,
    port: u16,
    pin: String,
    ready: bool,
    #[serde(skip_serializing_if = "is_false")]
    query: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

pub struct Advertise<'a> {
    pub profile: &'a Profile,
    pub port: u16,
}

#[derive(Clone, Serialize)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub os: String,
    pub pin: String,
    pub address: SocketAddr,
    pub ready: bool,
    #[serde(skip)]
    seen: Instant,
}

type DeviceMap = HashMap<(String, SocketAddr), Peer>;

#[derive(Clone, Default)]
pub struct Browser {
    devices: Arc<Mutex<DeviceMap>>,
}

pub fn interfaces() -> Vec<Ipv4Addr> {
    let mut addresses: Vec<_> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|interface| !interface.is_loopback())
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(address) if !address.is_unspecified() && !address.is_link_local() => {
                Some(address)
            }
            _ => None,
        })
        .collect();
    addresses.sort_unstable();
    addresses.dedup();
    addresses
}

impl Browser {
    pub fn start(
        local_id: String,
        advertise: Option<Advertise<'_>>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<(Self, JoinHandle<()>)> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_reuse_address(true)?;
        #[cfg(target_os = "macos")]
        socket.set_reuse_port(true)?;
        socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT).into())?;
        socket.set_multicast_loop_v4(true)?;
        socket.set_multicast_ttl_v4(1)?;
        socket.set_recv_buffer_size(16 << 10)?;
        let mut interfaces: Vec<_> = interfaces()
            .into_iter()
            .filter(|interface| socket.join_multicast_v4(&GROUP, interface).is_ok())
            .collect();
        if interfaces.is_empty() {
            socket.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
            interfaces.push(Ipv4Addr::UNSPECIFIED);
        }
        socket.set_nonblocking(true)?;
        let socket = UdpSocket::from_std(socket.into())?;
        let announce = advertise
            .map(|device| {
                serde_json::to_vec(&Announcement {
                    protocol: PROTOCOL.into(),
                    id: device.profile.id.clone(),
                    name: device.profile.name.clone(),
                    os: if cfg!(target_os = "macos") {
                        "darwin"
                    } else {
                        std::env::consts::OS
                    }
                    .into(),
                    port: device.port,
                    pin: device.profile.pin.clone(),
                    ready: true,
                    query: false,
                })
            })
            .transpose()?;
        let browser = Self::default();
        let watcher = tokio::spawn(
            browser
                .clone()
                .watch(socket, local_id, interfaces, announce, shutdown),
        );
        Ok((browser, watcher))
    }

    pub fn snapshot(&self) -> Vec<Peer> {
        let mut devices = self.devices.lock().expect("discovered devices");
        devices.retain(|_, peer| peer.seen.elapsed() <= EXPIRY);
        let mut result: Vec<_> = devices.values().cloned().collect();
        result.sort_by(|a, b| a.name.cmp(&b.name).then(a.address.cmp(&b.address)));
        result
    }

    pub fn resolve(&self, pin: &str) -> Vec<SocketAddr> {
        let mut matches: Vec<_> = self
            .snapshot()
            .into_iter()
            .filter(|peer| peer.ready && peer.pin.eq_ignore_ascii_case(pin))
            .collect();
        matches.sort_by_key(|peer| std::cmp::Reverse(peer.seen));
        matches
            .into_iter()
            .map(|peer| peer.address)
            .take(8)
            .collect()
    }

    async fn watch(
        self,
        socket: UdpSocket,
        local_id: String,
        interfaces: Vec<Ipv4Addr>,
        announce: Option<Vec<u8>>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        let mut ticker = time::interval(Duration::from_secs(3));
        ticker.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        let mut buffer = [0; MAX_PACKET + 1];
        let mut last_reply: Option<Instant> = None;
        transmit(&socket, &interfaces, QUERY).await;
        loop {
            tokio::select! {
                _ = async { let _ = shutdown.wait_for(|stop| *stop).await; } => return,
                _ = ticker.tick(), if announce.is_some() => {
                    transmit(&socket, &interfaces, announce.as_deref().expect("announcement")).await;
                    last_reply = Some(Instant::now());
                }
                packet = socket.recv_from(&mut buffer) => {
                    let Ok((size, source)) = packet else { return };
                    if size > MAX_PACKET || source.ip().is_unspecified() || source.ip().is_multicast() {
                        continue;
                    }
                    let Ok(message) = serde_json::from_slice::<Announcement>(&buffer[..size]) else {
                        continue;
                    };
                    if message.protocol != PROTOCOL {
                        continue;
                    }
                    if message.query {
                        if let Some(data) = &announce
                            && last_reply.is_none_or(|reply| reply.elapsed() >= Duration::from_secs(1))
                        {
                            transmit(&socket, &interfaces, data).await;
                            last_reply = Some(Instant::now());
                        }
                    } else if message.id != local_id && let Some(peer) = announced_peer(message, source.ip()) {
                        let mut devices = self.devices.lock().expect("discovered devices");
                        devices.retain(|_, peer| peer.seen.elapsed() <= EXPIRY);
                        let key = (peer.id.clone(), peer.address);
                        if devices.len() < MAX_DEVICES || devices.contains_key(&key) {
                            devices.insert(key, peer);
                        }
                    }
                }
            }
        }
    }
}

fn announced_peer(message: Announcement, source: IpAddr) -> Option<Peer> {
    let address = SocketAddr::new(source, message.port);
    (valid_id(&message.id)
        && valid_name(&message.name)
        && message.pin.len() == 64
        && message.pin.bytes().all(|byte| byte.is_ascii_hexdigit())
        && message.port != 0
        && matches!(message.os.as_str(), "darwin" | "linux" | "windows"))
    .then(|| Peer {
        id: message.id,
        name: message.name,
        os: message.os,
        pin: message.pin,
        address,
        ready: message.ready,
        seen: Instant::now(),
    })
}

async fn transmit(socket: &UdpSocket, interfaces: &[Ipv4Addr], data: &[u8]) {
    let destination = SocketAddrV4::new(GROUP, PORT);
    for interface in interfaces {
        if SockRef::from(socket).set_multicast_if_v4(interface).is_ok() {
            let _ =
                time::timeout(Duration::from_millis(50), socket.send_to(data, destination)).await;
        }
    }
}

pub fn cli() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (stop, shutdown) = watch::channel(false);
        let (browser, task) = Browser::start(String::new(), None, shutdown)
            .context("listen for SuperFlow on the local network")?;
        time::sleep(Duration::from_millis(3200)).await;
        stop.send_replace(true);
        task.await?;
        println!("{}", serde_json::to_string_pretty(&browser.snapshot())?);
        Ok(())
    })
}
