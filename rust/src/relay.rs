use crate::wire;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::{JoinHandle, JoinSet},
    time,
};

const STREAM_WINDOW: u8 = 3;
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
    peer: String,
}

#[derive(Clone, Default)]
pub struct Registry {
    peers: Arc<Mutex<HashMap<String, quinn::Connection>>>,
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
    pub fn register(&self, peer: &str, connection: &quinn::Connection) -> Lease {
        self.peers
            .lock()
            .expect("window peers")
            .insert(peer.into(), connection.clone());
        Lease {
            peers: self.clone(),
            peer: peer.into(),
        }
    }

    pub async fn start(shutdown: watch::Receiver<bool>) -> Result<(Self, Access, JoinHandle<()>)> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut random = [0; 32];
        getrandom::fill(&mut random)
            .map_err(|error| anyhow::anyhow!("create local viewer key: {error}"))?;
        let access = Access {
            address: listener.local_addr()?,
            token: URL_SAFE_NO_PAD.encode(random),
        };
        let peers = Self::default();
        let worker = tokio::spawn(run(listener, peers.clone(), access.token.clone(), shutdown));
        Ok((peers, access, worker))
    }
}

impl Access {
    #[cfg(feature = "desktop")]
    pub fn request(&self, peer: String) -> LocalRequest {
        LocalRequest {
            access: self.clone(),
            peer,
        }
    }
}

impl LocalRequest {
    pub async fn open(self) -> Result<TcpStream> {
        ensure!(
            self.access.address.ip().is_loopback(),
            "invalid local window relay address"
        );
        let mut stream = time::timeout(WAIT, TcpStream::connect(self.access.address)).await??;
        stream.set_nodelay(true)?;
        let request = Request {
            token: self.access.token,
            peer: self.peer,
        };
        time::timeout(WAIT, async {
            wire::write(&mut stream, &request).await?;
            ensure!(
                stream.read_u8().await? == 1,
                "the selected device cannot share windows"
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
    let connection = peers
        .peers
        .lock()
        .expect("window peers")
        .get(&request.peer)
        .cloned();
    let Some(connection) = connection else {
        local.write_u8(0).await?;
        return Ok(());
    };
    let (mut send, mut receive) = time::timeout(WAIT, connection.open_bi())
        .await
        .context("open paired window stream timed out")??;
    send.write_u8(STREAM_WINDOW).await?;
    local.write_u8(1).await?;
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
