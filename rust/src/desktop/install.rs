use crate::settings;
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

#[cfg(not(target_os = "windows"))]
use std::io::Write as _;
#[cfg(not(target_os = "windows"))]
const APP_ID: &str = "io.github.xavier-chen.superflow.rust-preview";
const NAME: &str = "SuperFlow";

pub fn cli() -> Result<bool> {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    let command = match command.as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("install") => "install",
        Some("autostart") => "autostart",
        _ => return Ok(false),
    };
    let mut path = None;
    let mut enable = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") => {
                path = Some(PathBuf::from(args.next().context("missing profile path")?))
            }
            Some("enable") if command == "autostart" => enable = Some(true),
            Some("disable") if command == "autostart" => enable = Some(false),
            _ => bail!("unknown installer argument"),
        }
    }
    let profile = path.map_or_else(settings::default_path, Ok)?;
    if command == "install" {
        println!("{}", install(&profile)?.display());
    } else if let Some(enable) = enable {
        set_autostart(&profile, enable)?;
    } else {
        println!(
            "{}",
            if autostart_enabled()? {
                "enabled"
            } else {
                "disabled"
            }
        );
    }
    Ok(true)
}

struct Locations {
    executable: PathBuf,
    autostart: PathBuf,
    #[cfg(not(target_os = "macos"))]
    launcher: PathBuf,
    #[cfg(target_os = "linux")]
    icon: PathBuf,
}

fn variable(name: &str) -> Result<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .with_context(|| format!("{name} is unavailable"))
}

#[cfg(target_os = "linux")]
fn optional_base(variable: &str, default: PathBuf) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or(default)
}

fn locations() -> Result<Locations> {
    #[cfg(target_os = "linux")]
    {
        let home = variable("HOME")?;
        let config = optional_base("XDG_CONFIG_HOME", home.join(".config"));
        let data = optional_base("XDG_DATA_HOME", home.join(".local/share"));
        Ok(Locations {
            executable: data.join("superflow-rust-preview").join("superflow-rust"),
            launcher: data.join("applications").join(format!("{APP_ID}.desktop")),
            autostart: config.join("autostart").join(format!("{APP_ID}.desktop")),
            icon: data
                .join("icons/hicolor/256x256/apps")
                .join(format!("{APP_ID}.png")),
        })
    }
    #[cfg(target_os = "macos")]
    {
        let home = variable("HOME")?;
        let applications = home.join("Applications");
        let previous = applications.join("SuperFlow Rust Preview.app");
        let bundle = if previous.is_dir() {
            previous
        } else {
            applications.join(format!("{NAME}.app"))
        };
        Ok(Locations {
            executable: bundle.join("Contents/MacOS/superflow-rust"),
            autostart: home
                .join("Library/LaunchAgents")
                .join(format!("{APP_ID}.plist")),
        })
    }
    #[cfg(target_os = "windows")]
    {
        let local = variable("LOCALAPPDATA")?;
        let programs = variable("APPDATA")?.join("Microsoft/Windows/Start Menu/Programs");
        Ok(Locations {
            executable: local
                .join("SuperFlowRustPreview")
                .join("superflow-rust.exe"),
            launcher: programs.join(format!("{NAME}.lnk")),
            autostart: programs.join("Startup").join(format!("{NAME}.lnk")),
        })
    }
}

pub fn autostart_enabled() -> Result<bool> {
    Ok(locations()?.autostart.is_file())
}

pub fn install(profile: &Path) -> Result<PathBuf> {
    let target = locations()?;
    let source = env::current_exe()?;
    let profile = std::path::absolute(profile)?;
    install_files(&source, &target)?;
    #[cfg(target_os = "linux")]
    {
        write_atomic(&target.icon, |output| {
            output.write_all(include_bytes!("../../../docs/assets/app-icon.png"))
        })?;
        write_launcher(&target, &target.launcher, &profile, false)?;
    }
    #[cfg(target_os = "windows")]
    write_launcher(&target, &target.launcher, &profile, false)?;
    #[cfg(target_os = "macos")]
    let _ = profile;
    Ok(target.executable)
}

pub fn set_autostart(profile: &Path, enabled: bool) -> Result<()> {
    let target = locations()?;
    if !enabled {
        return match fs::remove_file(&target.autostart) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        };
    }
    settings::load_compatible(profile)?;
    install(profile)?;
    write_launcher(
        &target,
        &target.autostart,
        &std::path::absolute(profile)?,
        true,
    )
}

#[cfg(not(target_os = "macos"))]
fn install_files(executable: &Path, target: &Locations) -> Result<()> {
    if fs::canonicalize(&target.executable).ok() == fs::canonicalize(executable).ok() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        let source = executable
            .parent()
            .context("missing application directory")?
            .join("lib");
        let destination = target
            .executable
            .parent()
            .context("missing installation directory")?
            .join("lib");
        for library in crate::x11_runtime::LIBRARIES {
            let candidate = source.join(library);
            if candidate.is_file() {
                write_atomic(&destination.join(library), |out| {
                    io::copy(&mut File::open(candidate)?, out)?;
                    Ok(())
                })?;
            }
        }
        let notices = source.with_file_name("X11_RUNTIME_NOTICES.txt");
        if notices.is_file() {
            write_atomic(
                &destination.with_file_name("X11_RUNTIME_NOTICES.txt"),
                |out| {
                    io::copy(&mut File::open(notices)?, out)?;
                    Ok(())
                },
            )?;
        }
    }
    let permissions = fs::metadata(executable)?.permissions();
    write_atomic(&target.executable, |out| {
        io::copy(&mut File::open(executable)?, out)?;
        out.set_permissions(permissions)?;
        Ok(())
    })
}

#[cfg(target_os = "macos")]
fn install_files(executable: &Path, target: &Locations) -> Result<()> {
    fn bundle(executable: &Path) -> Result<&Path> {
        executable
            .ancestors()
            .nth(3)
            .filter(|path| path.extension().is_some_and(|ext| ext == "app"))
            .context("install from a packaged SuperFlow.app")
    }
    let source = bundle(executable)?;
    let destination = bundle(&target.executable)?;
    if fs::canonicalize(source)? == destination {
        return Ok(());
    }
    ensure!(
        source.join("Contents/Info.plist").is_file()
            && source.join("Contents/MacOS/superflow-rust").is_file(),
        "the application bundle is incomplete"
    );
    let parent = destination
        .parent()
        .context("missing Applications folder")?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".superflow-install-")
        .tempdir_in(parent)?;
    let next = staging.path().join("incoming.app");
    copy_bundle(source, &next)?;
    let previous = staging.path().join("previous.app");
    if destination.exists() {
        fs::rename(destination, &previous)?;
    }
    if let Err(error) = fs::rename(&next, destination) {
        if previous.exists()
            && let Err(restore) = fs::rename(&previous, destination)
        {
            let backup = staging.keep();
            bail!(
                "install failed: {error}; previous bundle could not be restored: {restore}; backup at {}",
                backup.display()
            );
        }
        return Err(error.into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn copy_bundle(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let destination = target.join(entry.file_name());
        if kind.is_dir() {
            copy_bundle(&entry.path(), &destination)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), destination)?;
        } else {
            bail!("the application bundle contains an unsupported entry")
        }
    }
    Ok(())
}

fn write_atomic(path: &Path, content: impl FnOnce(&mut File) -> io::Result<()>) -> Result<()> {
    let parent = path.parent().context("missing installation directory")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    content(file.as_file_mut())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn desktop_arg(path: &Path) -> Result<String> {
    let path = path.to_str().context("desktop paths must be UTF-8")?;
    ensure!(
        !path.chars().any(char::is_control),
        "invalid character in the desktop path"
    );
    Ok(format!(
        "\"{}\"",
        path.replace('\\', "\\\\\\\\")
            .replace('"', "\\\\\"")
            .replace('$', "\\\\$")
            .replace('`', "\\\\`")
            .replace('%', "%%")
    ))
}

#[cfg(target_os = "linux")]
fn write_launcher(target: &Locations, path: &Path, profile: &Path, background: bool) -> Result<()> {
    let executable = desktop_arg(&target.executable)?;
    let profile = desktop_arg(profile)?;
    let icon = target.icon.to_str().context("icon path must be UTF-8")?;
    ensure!(
        !icon.chars().any(char::is_control),
        "invalid character in the icon path"
    );
    let flag = if background { "--background " } else { "" };
    let text = format!(
        "[Desktop Entry]\nType=Application\nName={NAME}\nExec={executable} ui {flag}--config {profile}\nIcon={icon}\nTerminal=false\nCategories=Network;RemoteAccess;\n"
    );
    write_atomic(path, |file| file.write_all(text.as_bytes()))
}

#[cfg(target_os = "macos")]
fn write_launcher(
    target: &Locations,
    path: &Path,
    profile: &Path,
    _background: bool,
) -> Result<()> {
    let mut fields = String::new();
    for argument in [
        target.executable.as_path(),
        Path::new("ui"),
        Path::new("--background"),
        Path::new("--config"),
        profile,
    ] {
        let value = argument.to_str().context("launch paths must be UTF-8")?;
        ensure!(
            !value.chars().any(char::is_control),
            "invalid character in the launch path"
        );
        let escaped = value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        fields.push_str(&format!("<string>{escaped}</string>"));
    }
    let text = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>Label</key><string>{APP_ID}</string><key>ProgramArguments</key><array>{fields}</array><key>RunAtLoad</key><true/></dict></plist>\n"
    );
    write_atomic(path, |file| file.write_all(text.as_bytes()))
}

#[cfg(target_os = "windows")]
fn write_launcher(target: &Locations, path: &Path, profile: &Path, background: bool) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::{
            System::Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, IPersistFile,
            },
            UI::Shell::{IShellLinkW, ShellLink},
        },
        core::{HSTRING, Interface, PCWSTR},
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // Every successful initialization is paired with one uninitialize.
            unsafe { CoUninitialize() }
        }
    }
    fs::create_dir_all(path.parent().context("missing shortcuts folder")?)?;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let executable: Vec<u16> = target
        .executable
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let profile = profile
        .to_str()
        .context("shortcut profile path must be UTF-8")?;
    let profile = profile.trim_end_matches('\\');
    ensure!(
        !profile.contains('"') && !profile.chars().any(char::is_control),
        "invalid shortcut profile path"
    );
    let flag = if background { "--background " } else { "" };
    let arguments = HSTRING::from(format!("ui {flag}--config \"{profile}\""));
    // The COM object only persists the shortcut at the chosen user path.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(executable.as_ptr()))?;
        link.SetArguments(&arguments)?;
        link.cast::<IPersistFile>()?
            .Save(PCWSTR(path.as_ptr()), true)?;
    }
    Ok(())
}
