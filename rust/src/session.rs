use crate::{
    config::{Mode, Profile, Screen},
    input::{Link, Shared},
    wire::{self, Event, Hello},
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
use std::{net::SocketAddr, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::lookup_host,
    sync::{mpsc, watch},
    time,
};
use x509_parser::{parse_x509_certificate, prelude::ASN1Time};

const HANDSHAKE: Duration = Duration::from_secs(5);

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
    config.max_concurrent_bidi_streams(3_u32.into());
    config.max_concurrent_uni_streams(0_u32.into());
    config.max_idle_timeout(Some(
        Duration::from_secs(4).try_into().expect("4s QUIC timeout"),
    ));
    config.keep_alive_interval(Some(Duration::from_secs(1)));
    config.datagram_receive_buffer_size(Some(128 << 10));
    config.datagram_send_buffer_size(16 << 10);
    Arc::new(config)
}

// This preview uses Ring for the existing Go P-256 certificate format. Keep
// provider selection here so a production build can enable hybrid key exchange.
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

fn local_hello(profile: &Profile) -> Hello {
    Hello {
        version: wire::VERSION,
        id: profile.id.clone(),
        name: profile.name.clone(),
        token: String::new(),
        codecs: vec!["pcm".into()],
        focus_ack: true,
        peer_input: true,
        screen_pair: Vec::new(),
    }
}

fn configured_pair(profile: &Profile, peer: &str) -> Vec<Screen> {
    profile
        .screens
        .iter()
        .filter(|s| s.name == profile.name || s.name == peer)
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
    layout: Vec<Screen>,
    send: SendStream,
    receive: RecvStream,
    _clipboard_send: SendStream,
    clipboard_receive: RecvStream,
}

async fn authenticate(
    connection: &Connection,
    profile: &Profile,
    peer_filter: Option<&str>,
) -> Result<Session> {
    let mut hello = local_hello(profile);
    let (send, receive, peer, layout) = match profile.mode {
        Mode::Hub => {
            let (mut send, mut receive) = connection.accept_bi().await?;
            let peer: Hello = wire::read(&mut receive).await?;
            peer.validate()?;
            ensure!(
                bool::from(peer.token.as_bytes().ct_eq(profile.secret.as_bytes())),
                "pairing token rejected"
            );
            let layout = configured_pair(profile, &peer.name);
            check_peer(profile, &peer, &layout, peer_filter)?;
            hello.screen_pair = layout.clone();
            wire::write(&mut send, &hello).await?;
            (send, receive, peer, layout)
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
            check_peer(profile, &peer, &layout, peer_filter)?;
            (send, receive, peer, layout)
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
        peer: peer.name,
        layout,
        send,
        receive,
        _clipboard_send: clipboard_send,
        clipboard_receive,
    })
}

fn check_peer(
    profile: &Profile,
    peer: &Hello,
    layout: &[Screen],
    filter: Option<&str>,
) -> Result<()> {
    ensure!(
        peer.id != profile.id && peer.name != profile.name,
        "duplicate device identity"
    );
    ensure!(
        filter.is_none_or(|name| peer.name == name),
        "peer is outside this preview session"
    );
    ensure!(
        usable_pair(layout, &profile.name, &peer.name),
        "paired device is missing from the saved layout"
    );
    Ok(())
}

async fn serve(
    connection: Connection,
    session: Session,
    input: &Shared,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let Session {
        peer,
        layout,
        mut send,
        mut receive,
        _clipboard_send,
        mut clipboard_receive,
    } = session;
    let (reliable, mut reliable_rx) = mpsc::channel::<Event>(128);
    let (motion, mut motion_rx) = watch::channel::<Option<Event>>(None);
    let (stop, mut stop_rx) = watch::channel(false);
    let positions: Vec<_> = layout
        .iter()
        .map(|s| format!("{} ({}, {})", s.name, s.x, s.y))
        .collect();
    eprintln!("peer connected: {peer}; layout: {}", positions.join(", "));
    input.lock().expect("input state").connect(
        Link {
            name: peer.clone(),
            reliable,
            motion,
            stop,
        },
        layout,
    );
    let result = tokio::select! {
        _ = shutdown.wait_for(|stop| *stop) => Ok(()),
        _ = stop_rx.wait_for(|stop| *stop) => Err(anyhow!("input queue overflow")),
        _ = connection.closed() => Ok(()),
        result = async {
            loop {
                let event = wire::read::<Event>(&mut receive).await?.validate()?;
                input.lock().expect("input state").receive(event);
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
                    input.lock().expect("input state").receive(event);
                }
            }
        } => result,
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
        } => result,
        result = async {
            loop {
                // The clipboard stream is part of the Go handshake even when clipboard
                // sharing is disabled. Discard its frames without parsing their contents.
                let size = clipboard_receive.read_u32().await? as u64;
                ensure!((1..=1 << 20).contains(&size), "invalid clipboard frame");
                let mut frame = (&mut clipboard_receive).take(size);
                let copied = tokio::io::copy(&mut frame, &mut tokio::io::sink()).await?;
                ensure!(copied == size, "truncated clipboard frame");
            }
        } => result,
    };
    connection.close(0_u32.into(), b"input session ended");
    input.lock().expect("input state").disconnect();
    eprintln!("peer disconnected: {peer}");
    result
}

async fn connect(
    endpoint: &Endpoint,
    profile: &Profile,
    peer_filter: Option<&str>,
) -> Result<(Connection, Session)> {
    for address in std::iter::once(&profile.server).chain(&profile.server_alternates) {
        let addresses = match time::timeout(HANDSHAKE, lookup_host(address)).await {
            Ok(Ok(addresses)) => addresses,
            _ => continue,
        };
        for address in addresses {
            let Ok(connecting) = endpoint.connect(address, "superflow") else {
                continue;
            };
            let Ok(Ok(connection)) = time::timeout(HANDSHAKE, connecting).await else {
                continue;
            };
            match time::timeout(HANDSHAKE, authenticate(&connection, profile, peer_filter)).await {
                Ok(Ok(session)) => return Ok((connection, session)),
                Ok(Err(err)) => eprintln!("paired handshake rejected: {err}"),
                Err(_) => eprintln!("paired handshake timed out"),
            }
            connection.close(1_u32.into(), b"handshake rejected");
        }
    }
    bail!("could not establish a session with the pinned hub")
}

pub async fn run(
    profile: Profile,
    input: Shared,
    mut shutdown: watch::Receiver<bool>,
    peer_filter: Option<String>,
) -> Result<()> {
    let peer_filter = peer_filter.as_deref();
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
            eprintln!("Rust input hub listening on {}", endpoint.local_addr()?);
            loop {
                let incoming = tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    incoming = endpoint.accept() => incoming.context("hub endpoint closed")?,
                };
                let accepted = async {
                    let connection = incoming.await?;
                    match authenticate(&connection, &profile, peer_filter).await {
                        Ok(session) => Ok((connection, session)),
                        Err(err) => {
                            connection.close(1_u32.into(), b"handshake rejected");
                            Err(err)
                        }
                    }
                };
                let result = tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    result = time::timeout(HANDSHAKE, accepted) => result,
                };
                match result {
                    Ok(Ok((connection, session))) => {
                        if let Err(err) = serve(connection, session, &input, shutdown.clone()).await
                        {
                            eprintln!("session ended: {err}");
                        }
                    }
                    Ok(Err(err)) => eprintln!("paired handshake rejected: {err}"),
                    Err(_) => eprintln!("paired handshake timed out"),
                }
            }
            endpoint.close(0_u32.into(), b"preview stopped");
            endpoint.wait_idle().await;
        }
        Mode::Node => {
            let mut endpoint = Endpoint::client("[::]:0".parse::<SocketAddr>()?)?;
            endpoint.set_default_client_config(client_config(&profile)?);
            loop {
                let result = tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    result = connect(&endpoint, &profile, peer_filter) => result,
                };
                match result {
                    Ok((connection, session)) => {
                        if let Err(err) = serve(connection, session, &input, shutdown.clone()).await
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
            endpoint.close(0_u32.into(), b"preview stopped");
            endpoint.wait_idle().await;
        }
    }
    Ok(())
}
