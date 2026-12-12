use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::HashSet,
    env, fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    process::Command,
};

#[path = "../src/x11_runtime.rs"]
mod x11_runtime;

const ICON: &[u8] = include_bytes!("../../docs/assets/app-icon.png");
const APP: &str = "SuperFlow Rust Preview.app";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const ROOT: &str = env!("CARGO_MANIFEST_DIR");

fn main() -> Result<()> {
    let [binary, target, output] = env::args_os()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| {
            anyhow::anyhow!("usage: superflow-package BUILT_BINARY TARGET_TRIPLE OUTPUT_DIRECTORY")
        })?;
    let (binary, output) = (PathBuf::from(binary), PathBuf::from(output));
    let target = target
        .into_string()
        .map_err(|_| anyhow::anyhow!("invalid target triple"))?;
    let (architecture, platform, extension) = match target.as_str() {
        "aarch64-apple-darwin" => ("arm64", "macos", "zip"),
        "x86_64-apple-darwin" => ("amd64", "macos", "zip"),
        "aarch64-pc-windows-msvc" => ("arm64", "windows", "zip"),
        "x86_64-pc-windows-msvc" | "x86_64-pc-windows-gnu" => ("amd64", "windows", "zip"),
        "aarch64-unknown-linux-gnu" => ("arm64", "linux", "tar.gz"),
        "x86_64-unknown-linux-gnu" => ("amd64", "linux", "tar.gz"),
        _ => bail!("unsupported desktop target {target}"),
    };
    validate_binary(&binary, architecture, platform)?;
    fs::create_dir_all(&output)?;
    let output = fs::canonicalize(output)?;
    let base = format!("SuperFlow-Rust-Preview-{VERSION}-{platform}-{architecture}");
    let filename = format!("{base}.{extension}");
    let stage = tempfile::Builder::new()
        .prefix(".superflow-package-")
        .tempdir_in(&output)?;
    let package = stage.path().join(&base);
    fs::create_dir(&package)?;
    let notices = package.join("THIRD_PARTY_NOTICES.txt");
    write_notices(&target, &notices)?;
    fs::write(
        package.join("QUICK_START.txt"),
        include_str!("quick-start.txt"),
    )?;
    if platform == "macos" {
        mac_bundle(&package, &binary, &notices)?;
    } else {
        let name = if platform == "windows" {
            "superflow-rust.exe"
        } else {
            "superflow-rust"
        };
        fs::copy(&binary, package.join(name))?;
        fs::write(package.join("SuperFlow.png"), ICON)?;
        if platform == "linux" {
            linux_runtime(&package, architecture)?;
        }
    }
    let staged_archive = stage.path().join(&filename);
    if platform == "macos" {
        command(
            Command::new("ditto")
                .args(["-c", "-k", "--keepParent", "--sequesterRsrc"])
                .arg(&package)
                .arg(&staged_archive),
        )?;
    } else {
        command(
            Command::new("tar")
                .args([if platform == "windows" {
                    "-caf"
                } else {
                    "-czf"
                }])
                .arg(&staged_archive)
                .arg("-C")
                .arg(stage.path())
                .arg(&base),
        )?;
    }
    let archive = output.join(filename);
    fs::rename(staged_archive, &archive)?;
    println!("{}", archive.display());
    Ok(())
}

fn linux_runtime(package: &Path, architecture: &str) -> Result<()> {
    let source = env::var_os("SUPERFLOW_LINUX_X11_RUNTIME")
        .map(PathBuf::from)
        .context(
            "set SUPERFLOW_LINUX_X11_RUNTIME to the target X11 keyboard libraries directory",
        )?;
    let libraries = package.join("lib");
    fs::create_dir(&libraries)?;
    for library in x11_runtime::LIBRARIES {
        let binary = source.join(library);
        validate_binary(&binary, architecture, "linux")
            .with_context(|| format!("validate {library}"))?;
        fs::copy(binary, libraries.join(library))?;
    }
    fs::copy(
        source.join("X11_RUNTIME_NOTICES.txt"),
        package.join("X11_RUNTIME_NOTICES.txt"),
    )
    .context("copy the X11 keyboard library copyright and licenses")?;
    Ok(())
}

fn validate_binary(binary: &Path, arch: &str, platform: &str) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(binary)?;
    let mut header = [0; 64];
    file.read_exact(&mut header)?;
    let valid = match platform {
        "linux" if header.starts_with(b"\x7fELF\x02\x01") => {
            header[18..20] == if arch == "amd64" { [62, 0] } else { [183, 0] }
        }
        "macos" if header.starts_with(&[0xcf, 0xfa, 0xed, 0xfe]) => {
            header[4..8]
                == if arch == "amd64" {
                    [7, 0, 0, 1]
                } else {
                    [12, 0, 0, 1]
                }
        }
        "windows" if header.starts_with(b"MZ") => {
            let offset = u32::from_le_bytes(header[60..64].try_into()?);
            file.seek(SeekFrom::Start(u64::from(offset)))?;
            file.read_exact(&mut header[..6])?;
            header[..6]
                == if arch == "amd64" {
                    *b"PE\0\0\x64\x86"
                } else {
                    *b"PE\0\0\x64\xaa"
                }
        }
        _ => false,
    };
    ensure!(valid, "binary format does not match {platform}/{arch}");
    Ok(())
}

fn mac_bundle(package: &Path, binary: &Path, notices: &Path) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "create and sign the Mac bundle on macOS"
    );
    let app = package.join(APP);
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    let chinese = resources.join("zh-Hans.lproj");
    fs::create_dir_all(&macos)?;
    fs::create_dir_all(&chinese)?;
    fs::copy(binary, macos.join("superflow-rust"))?;
    fs::copy(notices, resources.join("THIRD_PARTY_NOTICES.txt"))?;
    fs::write(
        contents.join("Info.plist"),
        include_str!("Info.plist").replace("@VERSION@", VERSION),
    )?;
    fs::write(
        chinese.join("InfoPlist.strings"),
        include_str!("InfoPlist.zh-Hans.strings"),
    )?;
    let mut icon = b"icns".to_vec();
    icon.extend_from_slice(&u32::try_from(16 + ICON.len())?.to_be_bytes());
    icon.extend_from_slice(b"ic09"); // 512 × 512 PNG
    icon.extend_from_slice(&u32::try_from(8 + ICON.len())?.to_be_bytes());
    icon.extend_from_slice(ICON);
    fs::write(resources.join("SuperFlow.icns"), icon)?;
    let identity = env::var("SUPERFLOW_MAC_SIGNING_IDENTITY").unwrap_or_else(|_| "-".into());
    let mut sign = Command::new("codesign");
    if identity != "-" {
        sign.args(["--options", "runtime", "--timestamp"]);
    }
    command(sign.arg("--sign").arg(identity).arg(&app))?;
    command(
        Command::new("codesign")
            .args(["--verify", "--strict"])
            .arg(&app),
    )
}

fn command(command: &mut Command) -> Result<()> {
    let name = command.get_program().to_string_lossy().into_owned();
    let status = command.status().with_context(|| format!("run {name}"))?;
    ensure!(status.success(), "{name} failed ({status})");
    Ok(())
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    resolve: Resolve,
}

#[derive(Deserialize)]
struct Resolve {
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
}

#[derive(Deserialize)]
struct Package {
    id: String,
    name: String,
    version: String,
    manifest_path: PathBuf,
    license: Option<String>,
    license_file: Option<PathBuf>,
    repository: Option<String>,
    source: Option<String>,
}

fn write_notices(target: &str, path: &Path) -> Result<()> {
    let cargo =
        env::var_os("CARGO").unwrap_or_else(|| option_env!("CARGO").unwrap_or("cargo").into());
    let result = Command::new(cargo)
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--format-version",
            "1",
            "--features",
            "desktop",
            "--filter-platform",
            target,
        ])
        .current_dir(ROOT)
        .output()
        .context("read Cargo dependency metadata for the selected target")?;
    ensure!(
        result.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut metadata: Metadata = serde_json::from_slice(&result.stdout)?;
    let active: HashSet<_> = metadata
        .resolve
        .nodes
        .into_iter()
        .map(|node| node.id)
        .collect();
    metadata
        .packages
        .sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    let mut output = BufWriter::new(fs::File::create(path)?);
    writeln!(
        output,
        "SuperFlow Rust Preview {VERSION}\nThird-party packages for {target}\n"
    )?;
    write!(
        output,
        "{}\n\n{}\n",
        include_str!("../../ACKNOWLEDGMENTS.md"),
        include_str!("../../docs/assets/GO-FONT-LICENSE.txt")
    )?;
    for package in metadata
        .packages
        .into_iter()
        .filter(|package| package.source.is_some() && active.contains(&package.id))
    {
        writeln!(
            output,
            "\n{} {}\n{}",
            package.name,
            package.version,
            package.license.as_deref().unwrap_or("See license text")
        )?;
        if let Some(repository) = &package.repository {
            writeln!(output, "{repository}")?;
        }
        let directory = package
            .manifest_path
            .parent()
            .context("crate manifest has no directory")?;
        let mut licenses = Vec::new();
        for item in fs::read_dir(directory)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().to_ascii_uppercase();
            if item.file_type()?.is_file()
                && [
                    "LICENSE",
                    "LICENCE",
                    "COPYING",
                    "NOTICE",
                    "COPYRIGHT",
                    "UNLICENSE",
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                licenses.push(item.path());
            }
        }
        if let Some(license) = package.license_file {
            let license = directory.join(license);
            if !licenses.contains(&license) {
                licenses.push(license);
            }
        }
        licenses.sort_unstable();
        for license in licenses {
            let name = license.file_name().context("license has no name")?;
            writeln!(output, "\n{}", name.to_string_lossy())?;
            io::copy(&mut fs::File::open(license)?, &mut output)?;
            writeln!(output)?;
        }
    }
    output.flush()?;
    Ok(())
}
