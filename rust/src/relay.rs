use crate::{
    windowshare::{self, OFFER, Offer, Push, STREAM, Service},
    wire,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{oneshot, watch},
    task::{JoinHandle, JoinSet},
    time,
};

const WAIT: Duration = Duration::from_secs(4);
pub const REQUEST_ENV: &str = "SUPERFLOW_LOCAL_WINDOW";

#[derive(Clone, Serialize, Deserialize)]
pub struct Access {
    address: SocketAddr,
    token: String,
}

#[derive(Serialize, Deserialize)]
pub struct LocalRequest {
    access: Access,
    peer: String,
    #[serde(default)]
    offer: Option<u64>,
}

#[derive(Serialize, Deserialize)]
pub struct PeerStats {
    pub name: String,
    pub rtt_ms: f64,
    pub sent: u64,
    pub received: u64,
}

pub fn report(peer: &str, connection: &quinn::Connection) {
    use std::io::Write as _;
    let stats = connection.stats();
    let report = PeerStats {
        name: peer.to_owned(),
        rtt_ms: stats.path.rtt.as_secs_f64() * 1000.0,
        sent: stats.udp_tx.bytes,
        received: stats.udp_rx.bytes,
    };
    if let Ok(json) = serde_json::to_string(&report) {
        let _ = writeln!(std::io::stdout().lock(), "peer {json}");
    }
}

#[derive(Serialize, Deserialize)]
struct Request {
    token: String,
    #[serde(default)]
    peer: String,
    #[serde(default)]
    offer: Option<u64>,
    #[serde(default)]
    push: Option<Push>,
}

#[derive(Clone)]
struct Peer {
    connection: quinn::Connection,
    browser: bool,
    viewer: bool,
}

#[derive(Default)]
struct Offers {
    pending: Mutex<HashMap<u64, oneshot::Sender<TcpStream>>>,
    sequence: AtomicU64,
}

#[derive(Clone, Default)]
pub struct Registry {
    peers: Arc<Mutex<HashMap<String, Peer>>>,
    offers: Arc<Offers>,
    capture: Option<Service>,
}

struct PendingOffer {
    offers: Arc<Offers>,
    id: u64,
}

impl Drop for PendingOffer {
    fn drop(&mut self) {
        self.offers
            .pending
            .lock()
            .expect("incoming offers")
            .remove(&self.id);
    }
}

pub struct Lease {
    peers: Registry,
    peer: String,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.peers
            .peers
            .lock()
            .expect("window peers")
            .remove(&self.peer);
    }
}

impl Registry {
    pub fn register(
        &self,
        peer: &str,
        connection: &quinn::Connection,
        browser: bool,
        viewer: bool,
    ) -> Lease {
        self.peers.lock().expect("window peers").insert(
            peer.into(),
            Peer {
                connection: connection.clone(),
                browser,
                viewer,
            },
        );
        Lease {
            peers: self.clone(),
            peer: peer.into(),
        }
    }

    pub async fn start(
        capture: Option<Service>,
        shutdown: watch::Receiver<bool>,
    ) -> Result<(Self, Access, JoinHandle<()>)> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut random = [0; 32];
        getrandom::fill(&mut random)
            .map_err(|error| anyhow::anyhow!("create local viewer key: {error}"))?;
        let access = Access {
            address: listener.local_addr()?,
            token: URL_SAFE_NO_PAD.encode(random),
        };
        let peers = Self {
            capture,
            ..Self::default()
        };
        let worker = tokio::spawn(run(listener, peers.clone(), access.token.clone(), shutdown));
        Ok((peers, access, worker))
    }

    pub(crate) async fn incoming(
        &self,
        send: quinn::SendStream,
        receive: quinn::RecvStream,
        offer: Offer,
    ) -> Result<()> {
        use std::io::Write as _;

        let (local, ready) = oneshot::channel();
        let id = self.offers.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        {
            let mut pending = self.offers.pending.lock().expect("incoming offers");
            ensure!(pending.len() < 4, "too many incoming screen shares");
            pending.insert(id, local);
        }
        let _pending = PendingOffer {
            offers: self.offers.clone(),
            id,
        };
        writeln!(std::io::stdout().lock(), "window {id}")?;
        let mut tcp = time::timeout(Duration::from_secs(10), ready)
            .await
            .context("open incoming viewer timed out")??;
        windowshare::send_json(&mut tcp, OFFER, &offer).await?;
        bridge(tcp, send, receive).await
    }
}

impl Access {
    #[cfg(feature = "desktop")]
    pub fn request(&self, peer: String) -> LocalRequest {
        LocalRequest {
            access: self.clone(),
            peer,
            offer: None,
        }
    }

    #[cfg(feature = "desktop")]
    pub fn accept(&self, id: u64) -> LocalRequest {
        LocalRequest {
            access: self.clone(),
            peer: String::new(),
            offer: Some(id),
        }
    }
}

impl LocalRequest {
    pub async fn open(self, push: Option<Push>) -> Result<TcpStream> {
        ensure!(
            self.access.address.ip().is_loopback(),
            "invalid local window relay address"
        );
        let mut stream = time::timeout(WAIT, TcpStream::connect(self.access.address)).await??;
        stream.set_nodelay(true)?;
        let request = Request {
            token: self.access.token,
            peer: self.peer,
            offer: self.offer,
            push,
        };
        time::timeout(WAIT, async {
            wire::write(&mut stream, &request).await?;
            ensure!(
                stream.read_u8().await? == 1,
                "this screen sharing request is unavailable"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(stream)
    }
}

async fn run(
    listener: TcpListener,
    peers: Registry,
    token: String,
    mut shutdown: watch::Receiver<bool>,
) {
    let token: Arc<str> = Arc::from(token);
    let mut workers = JoinSet::new();
    loop {
        tokio::select! {
            _ = shutdown.wait_for(|stop| *stop) => return,
            _ = workers.join_next(), if !workers.is_empty() => {}
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { return };
                if workers.len() < 8 {
                    workers.spawn(forward(stream, peers.clone(), token.clone()));
                }
            }
        }
    }
}

async fn forward(mut local: TcpStream, peers: Registry, token: Arc<str>) -> Result<()> {
    local.set_nodelay(true)?;
    let request: Request = time::timeout(WAIT, wire::read(&mut local)).await??;
    ensure!(
        bool::from(request.token.as_bytes().ct_eq(token.as_bytes())),
        "invalid local window relay key"
    );
    if let Some(id) = request.offer {
        ensure!(
            request.peer.is_empty() && request.push.is_none(),
            "invalid incoming offer request"
        );
        let receiver = peers
            .offers
            .pending
            .lock()
            .expect("incoming offers")
            .remove(&id);
        let Some(receiver) = receiver else {
            return Ok(());
        };
        local.write_u8(1).await?;
        let _ = receiver.send(local);
        return Ok(());
    }
    let peer = peers
        .peers
        .lock()
        .expect("window peers")
        .get(&request.peer)
        .cloned();
    let Some(peer) = peer else {
        local.write_u8(0).await?;
        return Ok(());
    };
    if let Some(push) = request.push {
        let Some(capture) = peers.capture.filter(|_| peer.viewer) else {
            local.write_u8(0).await?;
            return Ok(());
        };
        local.write_u8(1).await?;
        let result = tokio::select! {
            result = capture.push(&peer.connection, push) => result,
            _ = local.read_u8() => return Ok(()),
        };
        let error = result.err().map(|error| error.to_string());
        time::timeout(WAIT, wire::write(&mut local, &error)).await??;
        return Ok(());
    }
    if !peer.browser {
        local.write_u8(0).await?;
        return Ok(());
    }
    let (mut send, receive) = time::timeout(WAIT, peer.connection.open_bi())
        .await
        .context("open paired window stream timed out")??;
    send.write_u8(STREAM).await?;
    local.write_u8(1).await?;
    bridge(local, send, receive).await
}

async fn bridge(
    mut local: TcpStream,
    mut send: quinn::SendStream,
    mut receive: quinn::RecvStream,
) -> Result<()> {
    let (mut from_viewer, mut to_viewer) = local.split();
    tokio::try_join!(
        async {
            tokio::io::copy(&mut from_viewer, &mut send).await?;
            send.finish()?;
            Ok::<_, anyhow::Error>(())
        },
        async {
            tokio::io::copy(&mut receive, &mut to_viewer).await?;
            to_viewer.shutdown().await?;
            Ok(())
        },
    )?;
    Ok(())
}
