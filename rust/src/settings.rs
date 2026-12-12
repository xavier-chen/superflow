use crate::{
    config::{Audio, Mode, Profile, Screen, valid_address, valid_id, valid_name},
    wire,
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rcgen::{CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::DirBuilder,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
};
use time::{Duration, OffsetDateTime};

pub const DEFAULT_LISTEN: &str = ":42800";
const CODE_PREFIX: &str = "SF2-";
const INVITATION_PREFIX: &str = "superflow://connect/";
static PROFILE_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Serialize, Deserialize)]
struct Invitation {
    name: String,
    id: String,
    addresses: Vec<String>,
    code: String,
}

impl Invitation {
    fn parse(value: &str) -> Result<Self> {
        ensure!(value.len() <= 8192, "invitation is too long");
        let encoded = value
            .strip_prefix(INVITATION_PREFIX)
            .context("invalid SuperFlow invitation")?;
        let invitation: Self = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded)?)?;
        invitation.validate()?;
        Ok(invitation)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            valid_id(&self.id) && valid_name(&self.name),
            "invalid invitation identity"
        );
        ensure!(
            (1..=16).contains(&self.addresses.len())
                && self.addresses.iter().all(|a| valid_address(a, false)),
            "invalid invitation addresses"
        );
        decode_code(&self.code)?;
        Ok(())
    }

    fn encode(&self) -> Result<String> {
        self.validate()?;
        Ok(format!(
            "{INVITATION_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?)
        ))
    }
}

pub fn default_path() -> Result<PathBuf> {
    #[cfg(target_os = "windows")]
    let dir = env::var_os("APPDATA")
        .map(PathBuf::from)
        .context("APPDATA is unavailable")?;
    #[cfg(target_os = "macos")]
    let dir = env::var_os("HOME")
        .map(PathBuf::from)
        .context("home directory is unavailable")?
        .join("Library")
        .join("Application Support");
    #[cfg(target_os = "linux")]
    let dir = match env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(dir) => dir,
        None => env::var_os("HOME")
            .map(PathBuf::from)
            .context("home directory is unavailable")?
            .join(".config"),
    };
    Ok(dir.join("SuperFlow").join("v2.json"))
}

pub fn load_compatible(path: &Path) -> Result<Profile> {
    let result = Profile::load(path);
    if result
        .as_ref()
        .err()
        .and_then(|e| e.downcast_ref::<io::Error>())
        .is_none_or(|e| e.kind() != io::ErrorKind::NotFound)
        || !default_path().is_ok_and(|default| default == path)
    {
        return result;
    }
    let root = path
        .parent()
        .and_then(Path::parent)
        .context("invalid default profile path")?;
    let previous = root.join("SoundFlow").join("v2.json");
    let profile = match Profile::load(&previous) {
        Ok(profile) => profile,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return result;
        }
        Err(error) => return Err(error),
    };
    match save_new(path, &profile) {
        Ok(()) => Profile::load(path),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists) =>
        {
            Profile::load(path)
        }
        Err(error) => Err(error.context("migrate the existing SuperFlow configuration")),
    }
}

pub fn new_profile(mode: Mode, name: String, listen: String) -> Result<Profile> {
    let mut identity = [0; 16];
    let mut secret = [0; 32];
    getrandom::fill(&mut identity)
        .map_err(|err| anyhow::anyhow!("create device identity: {err}"))?;
    getrandom::fill(&mut secret).map_err(|err| anyhow::anyhow!("create pairing secret: {err}"))?;
    let mut profile = Profile {
        storage_path: None,
        version: wire::VERSION,
        id: hex::encode(identity),
        name: name.clone(),
        mode,
        listen,
        server: String::new(),
        server_alternates: Vec::new(),
        secret: URL_SAFE_NO_PAD.encode(secret),
        pin: String::new(),
        certificate: String::new(),
        private_key: String::new(),
        input: true,
        input_devices: Vec::new(),
        screen_width: 0,
        screen_height: 0,
        clipboard: false,
        auto_layout: true,
        screens: vec![Screen { name, x: 0, y: 0 }],
        audio: Audio::default(),
        extra: Default::default(),
    };
    if mode == Mode::Hub {
        let key = KeyPair::generate()?;
        let mut params = CertificateParams::new(vec!["superflow".into()])?;
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::hours(1);
        params.not_after = now + Duration::days(5 * 365);
        params
            .distinguished_name
            .push(DnType::CommonName, "SuperFlow v2");
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let cert = params.self_signed(&key)?;
        profile.pin = hex::encode(Sha256::digest(cert.der()));
        profile.certificate = cert.pem();
        profile.private_key = key.serialize_pem();
    }
    profile.validate()?;
    Ok(profile)
}

pub fn save_new(path: &Path, profile: &Profile) -> Result<()> {
    save(path, profile, false)
}

pub fn remember_screen(
    path: &Path,
    profile_id: &str,
    layout: &[Screen],
    screen: &Screen,
) -> Result<()> {
    let _operation = PROFILE_WRITE.lock().expect("profile update");
    let mut current = Profile::load(path)?;
    ensure!(
        current.id == profile_id && current.auto_layout && current.screens == layout,
        "layout changed on disk; reload the settings to update placements"
    );
    current.screens.push(screen.clone());
    save(path, &current, true)
}

pub fn remember_gain(path: &Path, id: &str, peer: &str, gain: f64) -> Result<()> {
    let _operation = PROFILE_WRITE.lock().expect("profile update");
    let mut current = Profile::load(path)?;
    ensure!(
        current.id == id,
        "the configured identity changed; reload it"
    );
    current.audio.gains.insert(peer.into(), gain);
    save(path, &current, true)
}

fn save(path: &Path, profile: &Profile, replace: bool) -> Result<()> {
    profile.validate()?;
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)?;
    let mut file = tempfile::Builder::new()
        .prefix(".superflow-new-")
        .tempfile_in(directory)?;
    serde_json::to_writer_pretty(file.as_file_mut(), profile)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(path)
    } else {
        file.persist_noclobber(path)
    }
    .map_err(|error| error.error)
    .with_context(|| format!("write profile {}", path.display()))?;
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    Ok(())
}

fn decode_code(value: &str) -> Result<[u8; 64]> {
    let code = value
        .strip_prefix(CODE_PREFIX)
        .context("a SuperFlow pairing code must start with SF2-")?;
    URL_SAFE_NO_PAD
        .decode(code)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid pairing code"))
}

fn pairing_code(profile: &Profile) -> Result<String> {
    ensure!(
        profile.mode == Mode::Hub,
        "only a hub can issue a pairing code"
    );
    let mut data = URL_SAFE_NO_PAD.decode(&profile.secret)?;
    data.extend_from_slice(&profile.fingerprint()?);
    Ok(format!("{CODE_PREFIX}{}", URL_SAFE_NO_PAD.encode(data)))
}

fn apply_pair(profile: &mut Profile, code: &str, addresses: Vec<String>) -> Result<()> {
    let material = decode_code(code)?;
    let mut addresses = addresses.into_iter();
    profile.server = addresses.next().context("provide a hub address")?;
    profile.server_alternates = addresses.collect();
    profile.secret = URL_SAFE_NO_PAD.encode(&material[..32]);
    profile.pin = hex::encode(&material[32..]);
    profile.validate()
}

pub fn pair_invitation(profile: &mut Profile, value: &str, server: Option<String>) -> Result<()> {
    let invitation = Invitation::parse(value)?;
    let mut addresses = invitation.addresses;
    if let Some(server) = server {
        addresses.retain(|address| *address != server);
        addresses.insert(0, server);
        addresses.truncate(16);
    }
    let hub = Screen {
        name: invitation.name,
        x: -1,
        y: 0,
    };
    profile.screens.push(hub);
    apply_pair(profile, &invitation.code, addresses)
}

pub fn pair(profile: &mut Profile, value: &str, server: Option<String>) -> Result<()> {
    if value.starts_with(INVITATION_PREFIX) {
        pair_invitation(profile, value, server)
    } else {
        let server =
            server.context("enter the host and port when pairing with a SuperFlow code")?;
        apply_pair(profile, value, vec![server])
    }
}

pub fn invitation_for(profile: &Profile, mut addresses: Vec<String>) -> Result<String> {
    let code = pairing_code(profile)?;
    if addresses.is_empty() {
        let (host, port) = profile
            .listen
            .rsplit_once(':')
            .context("invalid listen address")?;
        if host.is_empty() || matches!(host, "0.0.0.0" | "[::]") {
            addresses.extend(
                crate::discovery::interfaces()
                    .into_iter()
                    .take(16)
                    .map(|ip| format!("{ip}:{port}")),
            );
        } else {
            addresses.push(profile.listen.clone());
        }
    }
    let invitation = Invitation {
        name: profile.name.clone(),
        id: profile.id.clone(),
        addresses,
        code,
    };
    invitation.encode()
}

#[cfg(feature = "desktop")]
pub fn replace(path: &Path, profile: &Profile) -> Result<()> {
    let existing = Profile::load(path)?;
    ensure!(
        existing.id == profile.id,
        "the configured identity changed; reload it"
    );
    save(path, profile, true)
}

#[derive(Default)]
struct Options {
    path: Option<PathBuf>,
    name: Option<String>,
    mode: Option<Mode>,
    listen: Option<String>,
    peers: Vec<String>,
    addresses: Vec<String>,
    server: Option<String>,
}

fn parse(command: &str, args: impl Iterator<Item = std::ffi::OsString>) -> Result<Options> {
    let mut options = Options::default();
    let mut args = args;
    while let Some(arg) = args.next() {
        let Some(arg) = arg.to_str() else {
            bail!("invalid option")
        };
        let value = args
            .next()
            .with_context(|| format!("missing value for {arg}"))?;
        if arg == "--config" {
            options.path = Some(PathBuf::from(value));
            continue;
        }
        let value = value
            .into_string()
            .map_err(|_| anyhow::anyhow!("option must be UTF-8"))?;
        match (command, arg) {
            ("init" | "pair", "--name") => options.name = Some(value),
            ("init", "--mode") => {
                options.mode = Some(match value.as_str() {
                    "hub" => Mode::Hub,
                    "node" => Mode::Node,
                    _ => bail!("mode must be hub or node"),
                })
            }
            ("init", "--listen") => options.listen = Some(value),
            ("init", "--peer") => options.peers.push(value),
            ("pair", "--server") => options.server = Some(value),
            ("invitation", "--address") => options.addresses.push(value),
            _ => bail!("unknown {command} option {arg}"),
        }
    }
    Ok(options)
}

pub fn cli() -> Result<bool> {
    let mut args = env::args_os().skip(1);
    let Some(command) = args.next() else {
        return Ok(false);
    };
    let Some(command) = command.to_str() else {
        return Ok(false);
    };
    if command == "version" {
        ensure!(args.next().is_none(), "version takes no arguments");
        println!("SuperFlow Rust preview {}", env!("CARGO_PKG_VERSION"));
        return Ok(true);
    }
    if command == "discover" {
        ensure!(args.next().is_none(), "discover takes no arguments");
        crate::discovery::cli()?;
        return Ok(true);
    }
    if !matches!(command, "init" | "pair" | "code" | "invitation" | "doctor") {
        return Ok(false);
    }
    let options = parse(command, args)?;
    let path = options.path.map_or_else(default_path, Ok)?;
    match command {
        "init" | "pair" => {
            let name = match options.name {
                Some(name) => name,
                None => hostname::get()?.to_string_lossy().into_owned(),
            };
            let mode = options.mode.unwrap_or(if command == "pair" {
                Mode::Node
            } else {
                Mode::Hub
            });
            let mut profile = new_profile(
                mode,
                name,
                options.listen.unwrap_or_else(|| DEFAULT_LISTEN.into()),
            )?;
            if command == "pair" {
                eprintln!("Paste the SuperFlow invitation or pairing code:");
                let mut secret = String::new();
                BufReader::new(io::stdin().lock().take(8193)).read_line(&mut secret)?;
                ensure!(secret.len() <= 8192, "pairing input is too long");
                pair(&mut profile, secret.trim(), options.server)?;
            } else {
                ensure!(options.peers.len() < 64, "too many devices in the layout");
                for (index, peer) in options.peers.into_iter().enumerate() {
                    profile.screens.push(Screen {
                        name: peer,
                        x: index as i32 + 1,
                        y: 0,
                    });
                }
            }
            save_new(&path, &profile)?;
            println!("Saved profile at {}", path.display());
        }
        "code" => println!("{}", pairing_code(&load_compatible(&path)?)?),
        "invitation" => {
            let profile = load_compatible(&path)?;
            println!("{}", invitation_for(&profile, options.addresses)?);
        }
        "doctor" => {
            let profile = load_compatible(&path)?;
            println!(
                "SuperFlow Rust preview {}\nPlatform: {}/{}\nProfile: {}\nDevice: {} ({:?})\nKeyboard and mouse: {}\nClipboard: {}\nOpus: built in",
                env!("CARGO_PKG_VERSION"),
                env::consts::OS,
                env::consts::ARCH,
                path.display(),
                profile.name,
                profile.mode,
                profile.input,
                profile.clipboard
            );
            #[cfg(target_os = "linux")]
            if profile.input {
                match crate::linux::input_status(
                    &profile.input_devices,
                    (profile.screen_width, profile.screen_height),
                ) {
                    Ok(backend) => println!("Input backend: {backend}"),
                    Err(error) => println!("Input setup: {error:#}"),
                }
            }
            #[cfg(target_os = "macos")]
            if profile.input {
                println!(
                    "Accessibility and Input Monitoring: {}",
                    if crate::macos::input_permitted() {
                        "granted"
                    } else {
                        "permission required"
                    }
                );
            }
            if profile.clipboard
                && let Err(error) = arboard::Clipboard::new()
            {
                println!("Clipboard setup: {error}");
            }
        }
        _ => unreachable!(),
    }
    Ok(true)
}
