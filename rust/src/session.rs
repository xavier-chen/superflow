use crate::{
    audio, clipboard,
    config::{Mode, Profile, Screen},
    discovery,
    input::{Link, Shared},
    relay, settings, windowshare,
    wire::{self, ClipboardText, Event, Hello, Kind},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use quinn::{Connection, Endpoint, RecvStream, SendStream, TransportConfig};
use rustls::{
    DigitallySignedStruct, Error as TlsError, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::lookup_host,
    sync::{broadcast, mpsc, watch},
    task::JoinSet,
    time,
};
use x509_parser::{parse_x509_certificate, prelude::ASN1Time};

const HANDSHAKE: Duration = Duration::from_secs(5);
const MAX_CONNECTIONS: usize = 32;
const MAX_SCREEN_COUNT: usize = 64;

type SharedDirectory = Arc<Mutex<Directory>>;

struct Directory {
    active: HashMap<String, String>,
    layout: Vec<Screen>,
}

struct PeerLease {
    directory: SharedDirectory,
    name: String,
}

impl Drop for PeerLease {
    fn drop(&mut self) {
        self.directory
            .lock()
            .expect("peer directory")
            .active
            .remove(&self.name);
    }
}

#[derive(Debug)]
struct PinnedCertificate {
    fingerprint: [u8; 32],
    signatures: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        use rustls::CertificateError;
        let actual: [u8; 32] = Sha256::digest(cert.as_ref()).into();
        if !chain.is_empty() || !bool::from(actual.ct_eq(&self.fingerprint)) {
            return Err(TlsError::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        }
        let (tail, cert) = parse_x509_certificate(cert.as_ref())
            .map_err(|_| TlsError::InvalidCertificate(CertificateError::BadEncoding))?;
        let now = i64::try_from(now.as_secs())
            .ok()
            .and_then(|seconds| ASN1Time::from_timestamp(seconds).ok())
            .filter(|_| tail.is_empty())
            .ok_or(TlsError::InvalidCertificate(CertificateError::BadEncoding))?;
        if now < cert.validity().not_before {
            return Err(TlsError::InvalidCertificate(CertificateError::NotValidYet));
        }
        if now > cert.validity().not_after {
            return Err(TlsError::InvalidCertificate(CertificateError::Expired));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, signed, &self.signatures)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, signed, &self.signatures)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.signatures.supported_schemes()
    }
}

fn transport() -> Arc<TransportConfig> {
    let mut config = TransportConfig::default();
    config.max_concurrent_bidi_streams(6_u32.into());
    config.max_concurrent_uni_streams(0_u32.into());
    config.max_idle_timeout(Some(
        Duration::from_secs(4).try_into().expect("4s QUIC timeout"),
    ));
    config.keep_alive_interval(Some(Duration::from_secs(1)));
    config.datagram_receive_buffer_size(Some(128 << 10));
    config.datagram_send_buffer_size(16 << 10);
    Arc::new(config)
}

// Keep provider selection here for compatibility with Go's P-256 certificate
// format and to allow a future build to enable hybrid key exchange.
#[allow(deprecated)]
fn crypto_provider() -> rustls::crypto::CryptoProvider {
    ring::default_provider()
}

fn server_config(profile: &Profile) -> Result<quinn::ServerConfig> {
    let cert: CertificateDer<'static> =
        CertificateDer::from_pem_slice(profile.certificate.as_bytes())
            .context("invalid Go hub certificate")?;
    let actual: [u8; 32] = Sha256::digest(cert.as_ref()).into();
    let fingerprint = profile.fingerprint()?;
    ensure!(
        bool::from(actual.ct_eq(&fingerprint)),
        "Go hub certificate does not match its pin"
    );
    let key = PrivateKeyDer::from_pem_slice(profile.private_key.as_bytes())
        .context("invalid Go hub private key")?;
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(crypto_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    tls.alpn_protocols = vec![wire::ALPN.to_vec()];
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(tls)?,
    ));
    config.transport_config(transport());
    Ok(config)
}

fn client_config(profile: &Profile) -> Result<quinn::ClientConfig> {
    let provider = crypto_provider();
    let verifier = PinnedCertificate {
        fingerprint: profile.fingerprint()?,
        signatures: provider.signature_verification_algorithms,
    };
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    tls.alpn_protocols = vec![wire::ALPN.to_vec()];
    let mut config = quinn::ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(tls)?,
    ));
    config.transport_config(transport());
    Ok(config)
}

fn local_hello(profile: &Profile, share: bool, viewer: bool) -> Hello {
    Hello {
        version: wire::VERSION,
        id: profile.id.clone(),
        name: profile.name.clone(),
        token: String::new(),
        codecs: vec!["opus".into(), "pcm".into()],
        focus_ack: true,
        peer_input: profile.input,
        window: share || viewer,
        window_browser: share,
        window_scopes: share,
        screen_pair: Vec::new(),
    }
}

fn configured_pair(profile: &Profile, peer: &str) -> Vec<Screen> {
    screen_pair(&profile.screens, &profile.name, peer)
}

fn screen_pair(screens: &[Screen], local: &str, peer: &str) -> Vec<Screen> {
    screens
        .iter()
        .filter(|s| s.name == local || s.name == peer)
        .cloned()
        .collect()
}

fn usable_pair(pair: &[Screen], local: &str, peer: &str) -> bool {
    pair.len() == 2
        && pair.iter().any(|s| s.name == local)
        && pair.iter().any(|s| s.name == peer)
        && (pair[0].x, pair[0].y) != (pair[1].x, pair[1].y)
}

struct Session {
    peer: String,
    opus: bool,
    layout: Vec<Screen>,
    input_enabled: bool,
    window: bool,
    window_browser: bool,
    send: SendStream,
    receive: RecvStream,
    clipboard_send: SendStream,
    clipboard_receive: RecvStream,
    lease: Option<PeerLease>,
}

fn admit(
    directory: &SharedDirectory,
    profile: &Profile,
    peer: &Hello,
    peer_filter: Option<&str>,
) -> Result<(Vec<Screen>, PeerLease)> {
    check_identity(profile, peer, peer_filter)?;
    let mut state = directory.lock().expect("peer directory");
    ensure!(
        !state.active.contains_key(&peer.name) && !state.active.values().any(|id| id == &peer.id),
        "device already connected"
    );
    let mut layout = screen_pair(&state.layout, &profile.name, &peer.name);
    if layout.len() == 1 && profile.auto_layout && state.layout.len() < MAX_SCREEN_COUNT {
        let local = &layout[0];
        if let Some(x) = (1..=MAX_SCREEN_COUNT as i32 + 1)
            .filter_map(|step| local.x.checked_add(step))
            .find(|x| !state.layout.iter().any(|s| s.x == *x && s.y == local.y))
        {
            let screen = Screen {
                name: peer.name.clone(),
                x,
                y: local.y,
            };
            if let Some(path) = &profile.storage_path
                && let Err(error) =
                    settings::remember_screen(path, &profile.id, &state.layout, &screen)
            {
                eprintln!("could not save automatic screen placement: {error}");
            }
            state.layout.push(screen.clone());
            layout.push(screen);
        }
    }
    check_layout(profile, peer, &layout)?;
    state.active.insert(peer.name.clone(), peer.id.clone());
    Ok((
        layout,
        PeerLease {
            directory: directory.clone(),
            name: peer.name.clone(),
        },
    ))
}

async fn authenticate(
    connection: &Connection,
    profile: &Profile,
    peer_filter: Option<&str>,
    directory: Option<&SharedDirectory>,
    share: bool,
    viewer: bool,
) -> Result<Session> {
    let mut hello = local_hello(profile, share, viewer);
    let (send, receive, peer, layout, lease) = match profile.mode {
        Mode::Hub => {
            let (mut send, mut receive) = connection.accept_bi().await?;
            let peer: Hello = wire::read(&mut receive).await?;
            peer.validate()?;
            ensure!(
                bool::from(peer.token.as_bytes().ct_eq(profile.secret.as_bytes())),
                "pairing token rejected"
            );
            let (layout, lease) = admit(
                directory.context("hub peer directory unavailable")?,
                profile,
                &peer,
                peer_filter,
            )?;
            hello.screen_pair = layout.clone();
            wire::write(&mut send, &hello).await?;
            (send, receive, peer, layout, Some(lease))
        }
        Mode::Node => {
            let (mut send, mut receive) = connection.open_bi().await?;
            hello.token.clone_from(&profile.secret);
            wire::write(&mut send, &hello).await?;
            let peer: Hello = wire::read(&mut receive).await?;
            peer.validate()?;
            let layout = if usable_pair(&peer.screen_pair, &profile.name, &peer.name) {
                peer.screen_pair.clone()
            } else {
                configured_pair(profile, &peer.name)
            };
            check_identity(profile, &peer, peer_filter)?;
            check_layout(profile, &peer, &layout)?;
            (send, receive, peer, layout, None)
        }
    };
    let (clipboard_send, clipboard_receive) = match profile.mode {
        Mode::Hub => {
            let (send, mut receive) = connection.accept_bi().await?;
            ensure!(
                receive.read_u8().await? == wire::CLIPBOARD_STREAM,
                "unexpected clipboard stream marker"
            );
            (send, receive)
        }
        Mode::Node => {
            let (mut send, receive) = connection.open_bi().await?;
            send.write_u8(wire::CLIPBOARD_STREAM).await?;
            (send, receive)
        }
    };
    send.set_priority(10)?;
    Ok(Session {
        opus: peer.codecs.iter().any(|codec| codec == "opus"),
        input_enabled: profile.input && peer.peer_input && peer.focus_ack,
        window: peer.window,
        window_browser: peer.window_browser,
        peer: peer.name,
        layout,
        send,
        receive,
        clipboard_send,
        clipboard_receive,
        lease,
    })
}

fn check_identity(profile: &Profile, peer: &Hello, filter: Option<&str>) -> Result<()> {
    ensure!(
        peer.id != profile.id && peer.name != profile.name,
        "duplicate device identity"
    );
    ensure!(
        filter.is_none_or(|name| peer.name == name),
        "peer is outside this session"
    );
    Ok(())
}

fn check_layout(profile: &Profile, peer: &Hello, layout: &[Screen]) -> Result<()> {
    ensure!(
        !profile.input
            || !peer.peer_input
            || !peer.focus_ack
            || usable_pair(layout, &profile.name, &peer.name),
        "paired device is missing from the saved layout"
    );
    Ok(())
}

#[derive(Clone)]
struct Services {
    input: Shared,
    clipboard: Option<clipboard::Bridge>,
    audio: Option<Arc<audio::Router>>,
    windows: Option<windowshare::Service>,
    relay: Option<relay::Registry>,
}

async fn serve(
    connection: Connection,
    session: Session,
    services: &Services,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let (input, clipboard, audio, windows) = (
        &services.input,
        services.clipboard.as_ref(),
        services.audio.as_deref(),
        services.windows.as_ref(),
    );
    let Session {
        peer,
        opus,
        layout,
        input_enabled,
        window,
        window_browser,
        mut send,
        mut receive,
        mut clipboard_send,
        mut clipboard_receive,
        lease: _lease,
    } = session;
    let _viewer = services
        .relay
        .as_ref()
        .filter(|_| window || window_browser)
        .map(|registry| registry.register(&peer, &connection, window_browser, window));
    let (reliable, mut reliable_rx) = mpsc::channel::<Event>(128);
    let (motion, mut motion_rx) = watch::channel::<Option<Event>>(None);
    let (stop, mut stop_rx) = watch::channel(false);
    let positions: Vec<_> = layout
        .iter()
        .map(|s| format!("{} ({}, {})", s.name, s.x, s.y))
        .collect();
    eprintln!("peer connected: {peer}; layout: {}", positions.join(", "));
    // Nodes may only have their own screen on disk. Give the desktop the same
    // negotiated coordinates as the input engine, without changing the profile.
    if services.relay.is_some() && _lease.is_none() && layout.len() == 2 {
        eprintln!("node layout: {}", serde_json::to_string(&layout)?);
    }
    let mut clipboard_updates = clipboard.map(clipboard::Bridge::subscribe);
    let peer_name: Arc<str> = Arc::from(peer.as_str());
    let mut audio_packets = audio.and_then(|router| router.connect(peer_name.clone(), opus));
    if input_enabled {
        input.lock().expect("input state").connect(
            Link {
                name: peer.clone(),
                reliable: reliable.clone(),
                motion,
                stop: stop.clone(),
            },
            layout,
        );
    }
    let result = tokio::select! {
        _ = shutdown.wait_for(|stop| *stop) => Ok(()),
        _ = stop_rx.wait_for(|stop| *stop) => Err(anyhow!("input queue overflow")),
        _ = connection.closed() => Ok(()),
        result = async {
            let mut clock = time::interval(Duration::from_millis(500));
            clock.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            loop {
                clock.tick().await;
                relay::report(&peer, &connection);
            }
        }, if services.relay.is_some() => result,
        result = windowshare::accept(&connection, windows, services.relay.as_ref()),
            if window && (windows.is_some() || services.relay.is_some()) => result,
        result = async {
            loop {
                let event = wire::read::<Event>(&mut receive).await?.validate()?;
                if input_enabled {
                    input.lock().expect("input state").receive(&peer, event);
                } else if event.kind == Kind::Focus && event.epoch != 0 {
                    let denied = Event { epoch: event.epoch, ..Event::new(Kind::FocusDenied) };
                    reliable.try_send(denied)?;
                }
            }
        } => result,
        result = async {
            loop {
                let Some(event) = reliable_rx.recv().await else { break };
                time::timeout(Duration::from_secs(2), wire::write(&mut send, &event)).await??;
            }
            Ok(())
        } => result,
        result = async {
            loop {
                let bytes = connection.read_datagram().await?;
                if let Some(event) = Event::read_motion(&bytes) {
                    if input_enabled {
                        input.lock().expect("input state").receive(&peer, event);
                    }
                } else if let Some(router) = audio {
                    router.receive(&peer_name, bytes);
                }
            }
        } => result,
        result = async {
            let packets = audio_packets.as_mut().expect("audio branch is enabled");
            loop {
                match packets.recv().await {
                    Ok(packet) => {
                        match connection.send_datagram(packet) {
                            Ok(()) | Err(quinn::SendDatagramError::TooLarge)
                                | Err(quinn::SendDatagramError::UnsupportedByPeer) => {},
                            Err(error) => return Err(error.into()),
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            Ok(())
        }, if audio_packets.is_some() => result,
        result = async {
            let mut ticker = time::interval(Duration::from_secs_f64(1.0 / 120.0));
            ticker.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            while motion_rx.changed().await.is_ok() {
                ticker.tick().await;
                let event = *motion_rx.borrow_and_update();
                if let Some(event) = event {
                    connection.send_datagram(event.motion().to_vec().into())?;
                }
            }
            Ok(())
        }, if input_enabled => result,
        result = async {
            loop {
                if let Some(bridge) = clipboard {
                    let text: ClipboardText = wire::read(&mut clipboard_receive).await?;
                    if text.text.len() <= wire::MAX_CLIPBOARD_TEXT {
                        bridge.apply(peer_name.clone(), text);
                    }
                } else {
                    // Clipboard is required by the v2 handshake. Drain without
                    // parsing or touching the system clipboard when disabled.
                    let size = clipboard_receive.read_u32().await? as u64;
                    ensure!((1..=wire::MAX_FRAME as u64).contains(&size), "invalid clipboard frame");
                    let mut frame = (&mut clipboard_receive).take(size);
                    let copied = tokio::io::copy(&mut frame, &mut tokio::io::sink()).await?;
                    ensure!(copied == size, "truncated clipboard frame");
                }
            }
        } => result,
        result = async {
            let updates = clipboard_updates.as_mut().expect("clipboard branch is enabled");
            loop {
                match updates.recv().await {
                    Ok(change) => {
                        if change.source.as_deref() != Some(peer.as_str()) {
                            time::timeout(Duration::from_secs(3), wire::write(&mut clipboard_send, change.text.as_ref())).await??;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            Ok(())
        }, if clipboard_updates.is_some() => result,
    };
    connection.close(0_u32.into(), b"input session ended");
    if input_enabled {
        input.lock().expect("input state").disconnect(&peer);
    }
    if let Some(router) = audio {
        router.disconnect(&peer);
    }
    eprintln!("peer disconnected: {peer}");
    result
}

async fn connect(
    endpoint: &Endpoint,
    profile: &Profile,
    peer_filter: Option<&str>,
    browser: &discovery::Browser,
    share: bool,
    viewer: bool,
) -> Result<(Connection, Session)> {
    let mut unique = HashSet::new();
    let candidates = browser
        .resolve(&profile.pin)
        .into_iter()
        .map(|address| address.to_string())
        .chain(std::iter::once(profile.server.clone()))
        .chain(profile.server_alternates.iter().cloned())
        .filter(|address| unique.insert(address.clone()));
    let mut dials = JoinSet::new();
    for (index, address) in candidates.enumerate() {
        let endpoint = endpoint.clone();
        dials.spawn(async move {
            time::sleep(Duration::from_millis((index as u64 * 120).min(720))).await;
            time::timeout(HANDSHAKE, dial(endpoint, address))
                .await
                .ok()
                .flatten()
        });
    }
    while let Some(result) = dials.join_next().await {
        let Ok(Some(connection)) = result else {
            continue;
        };
        match time::timeout(
            HANDSHAKE,
            authenticate(&connection, profile, peer_filter, None, share, viewer),
        )
        .await
        {
            Ok(Ok(session)) => return Ok((connection, session)),
            Ok(Err(err)) => eprintln!("paired handshake rejected: {err}"),
            Err(_) => eprintln!("paired handshake timed out"),
        }
        connection.close(1_u32.into(), b"handshake rejected");
    }
    bail!("could not establish a session with the pinned hub")
}

async fn dial(endpoint: Endpoint, address: String) -> Option<Connection> {
    let mut attempts = JoinSet::new();
    for address in lookup_host(address).await.ok()?.take(8) {
        if let Ok(connecting) = endpoint.connect(address, "superflow") {
            attempts.spawn(connecting);
        }
    }
    while let Some(attempt) = attempts.join_next().await {
        if let Ok(Ok(connection)) = attempt {
            return Some(connection);
        }
    }
    None
}

pub struct RunOptions {
    pub discover: bool,
    pub desktop: bool,
    pub window_input: bool,
    pub screen_cancellation: watch::Receiver<u64>,
}

pub async fn run(
    profile: Profile,
    input: Shared,
    clipboard: Option<clipboard::Bridge>,
    audio: Option<Arc<audio::Router>>,
    mut shutdown: watch::Receiver<bool>,
    peer_filter: Option<String>,
    options: RunOptions,
) -> Result<()> {
    let discover = options.discover;
    let windows =
        windowshare::Service::new(discover, options.window_input, options.screen_cancellation);
    let registry = if options.desktop {
        match relay::Registry::start(windows.clone(), shutdown.clone()).await {
            Ok((registry, access, _worker)) => {
                use std::io::Write as _;
                writeln!(
                    std::io::stdout().lock(),
                    "viewer {}",
                    serde_json::to_string(&access)?
                )?;
                Some(registry)
            }
            Err(error) => {
                eprintln!("local window viewer unavailable: {error}");
                None
            }
        }
    } else {
        None
    };
    let services = Services {
        input,
        clipboard,
        audio,
        windows,
        relay: registry,
    };
    match profile.mode {
        Mode::Hub => {
            let address = if profile.listen.starts_with(':') {
                format!("[::]{}", profile.listen)
            } else {
                profile.listen.clone()
            };
            let mut addresses = lookup_host(&address)
                .await
                .context("resolve hub listen address")?;
            let address = addresses.next().context("no hub listen address")?;
            let endpoint = Endpoint::server(server_config(&profile)?, address)?;
            let bound = endpoint.local_addr()?;
            let announcement = if discover && !bound.ip().is_loopback() {
                start_discovery(
                    &profile,
                    Some(discovery::Advertise {
                        profile: &profile,
                        port: bound.port(),
                    }),
                    shutdown.clone(),
                )
                .1
            } else {
                None
            };
            let directory = Arc::new(Mutex::new(Directory {
                active: HashMap::new(),
                layout: profile.screens.clone(),
            }));
            let profile = Arc::new(profile);
            let mut workers = JoinSet::new();
            eprintln!("Rust input hub listening on {}", endpoint.local_addr()?);
            loop {
                let incoming = tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    _ = workers.join_next(), if !workers.is_empty() => continue,
                    incoming = endpoint.accept() => incoming.context("hub endpoint closed")?,
                };
                if workers.len() >= MAX_CONNECTIONS {
                    incoming.refuse();
                    continue;
                }
                let (profile, directory, services, peer_filter, mut shutdown) = (
                    profile.clone(),
                    directory.clone(),
                    services.clone(),
                    peer_filter.clone(),
                    shutdown.clone(),
                );
                workers.spawn(async move {
                    let accepted = async {
                        let connection = incoming.await?;
                        match authenticate(
                            &connection,
                            &profile,
                            peer_filter.as_deref(),
                            Some(&directory),
                            services.windows.is_some(),
                            services.relay.is_some(),
                        )
                        .await
                        {
                            Ok(session) => Ok((connection, session)),
                            Err(err) => {
                                connection.close(1_u32.into(), b"handshake rejected");
                                Err(err)
                            }
                        }
                    };
                    let result = tokio::select! {
                        _ = shutdown.wait_for(|stop| *stop) => return,
                        result = time::timeout(HANDSHAKE, accepted) => result,
                    };
                    match result {
                        Ok(Ok((connection, session))) => {
                            if let Err(err) = serve(connection, session, &services, shutdown).await
                            {
                                eprintln!("session ended: {err}");
                            }
                        }
                        Ok(Err(err)) => eprintln!("paired handshake rejected: {err}"),
                        Err(_) => eprintln!("paired handshake timed out"),
                    }
                });
            }
            endpoint.close(0_u32.into(), b"SuperFlow stopped");
            if let Some(task) = announcement {
                task.abort();
            }
            while workers.join_next().await.is_some() {}
            endpoint.wait_idle().await;
        }
        Mode::Node => {
            let mut endpoint = Endpoint::client("[::]:0".parse::<SocketAddr>()?)?;
            endpoint.set_default_client_config(client_config(&profile)?);
            let loopback = profile
                .server
                .parse::<SocketAddr>()
                .is_ok_and(|address| address.ip().is_loopback());
            let (browser, discovery) = if discover && !loopback {
                start_discovery(&profile, None, shutdown.clone())
            } else {
                (discovery::Browser::default(), None)
            };
            loop {
                let result = tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    result = connect(&endpoint, &profile, peer_filter.as_deref(), &browser, services.windows.is_some(), services.relay.is_some()) => result,
                };
                match result {
                    Ok((connection, session)) => {
                        if let Err(err) =
                            serve(connection, session, &services, shutdown.clone()).await
                        {
                            eprintln!("session ended: {err}");
                        }
                    }
                    Err(err) => eprintln!("{err}"),
                }
                tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    _ = time::sleep(Duration::from_secs(1)) => {}
                }
            }
            endpoint.close(0_u32.into(), b"SuperFlow stopped");
            if let Some(task) = discovery {
                task.abort();
            }
            endpoint.wait_idle().await;
        }
    }
    Ok(())
}

pub struct ViewingSession {
    pub connection: Connection,
    _endpoint: Endpoint,
    _session: Session,
}

pub async fn connect_viewer(mut profile: Profile) -> Result<ViewingSession> {
    ensure!(
        profile.mode == Mode::Node && !profile.server.is_empty(),
        "use the paired node's profile"
    );
    profile.input = false;
    let mut endpoint = Endpoint::client("[::]:0".parse::<SocketAddr>()?)?;
    endpoint.set_default_client_config(client_config(&profile)?);
    let (_stop, shutdown) = watch::channel(false);
    let loopback = profile
        .server
        .parse::<SocketAddr>()
        .is_ok_and(|address| address.ip().is_loopback());
    let (browser, task) = if loopback {
        (discovery::Browser::default(), None)
    } else {
        start_discovery(&profile, None, shutdown)
    };
    let result = connect(&endpoint, &profile, None, &browser, false, true).await;
    if let Some(task) = task {
        task.abort();
    }
    let (connection, session) = result?;
    ensure!(
        session.window_browser,
        "the paired desktop does not offer a window or display list"
    );
    Ok(ViewingSession {
        connection,
        _endpoint: endpoint,
        _session: session,
    })
}

fn start_discovery(
    profile: &Profile,
    advertise: Option<discovery::Advertise<'_>>,
    shutdown: watch::Receiver<bool>,
) -> (discovery::Browser, Option<tokio::task::JoinHandle<()>>) {
    match discovery::Browser::start(profile.id.clone(), advertise, shutdown) {
        Ok((browser, task)) => (browser, Some(task)),
        Err(err) => {
            eprintln!("local discovery unavailable: {err}");
            (discovery::Browser::default(), None)
        }
    }
}
