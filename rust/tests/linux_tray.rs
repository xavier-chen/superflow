#![cfg(all(target_os = "linux", feature = "desktop"))]

use anyhow::{Result, ensure};
use std::{
    fs,
    process::{Child, Command},
    thread::sleep,
    time::{Duration, Instant},
};
use x11rb::{connection::Connection, protocol::xproto::*};

struct Desktop(Child);

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires isolated Xvfb, dbus-run-session and gdbus"]
fn tray_activation_repaints_the_workspace() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let profile = dir.path().join("v2.json");
    let binary = env!("CARGO_BIN_EXE_superflow-rust");
    let status = Command::new(binary)
        .args([
            "init",
            "--name",
            "Tray test",
            "--listen",
            "127.0.0.1:0",
            "--config",
        ])
        .arg(&profile)
        .status()?;
    ensure!(status.success());
    let mut settings: serde_json::Value = serde_json::from_slice(&fs::read(&profile)?)?;
    settings["input"] = false.into();
    settings["clipboard"] = false.into();
    fs::write(&profile, serde_json::to_vec(&settings)?)?;

    let (x, index) = x11rb::connect(None)?;
    let root = x.setup().roots[index].root;
    let pid = x.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
    // Both display variables are present, but only X11 can map the tray window.
    let mut app = Desktop(
        Command::new(binary)
            .env("WAYLAND_DISPLAY", dir.path().join("no-wayland"))
            .args(["ui", "--background", "--config"])
            .arg(&profile)
            .spawn()?,
    );
    let destination = format!("org.kde.StatusNotifierItem-{}-1", app.0.id());
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut activated = false;
    while Instant::now() < deadline {
        sleep(Duration::from_millis(60));
        ensure!(app.0.try_wait()?.is_none(), "desktop exited early");
        for id in x.query_tree(root)?.reply()?.children {
            let owner = x
                .get_property(false, id, pid, AtomEnum::CARDINAL, 0, 1)?
                .reply()?;
            if owner.value32().and_then(|mut v| v.next()) != Some(app.0.id())
                || x.get_property(false, id, AtomEnum::WM_NAME, AtomEnum::ANY, 0, 48)?
                    .reply()?
                    .value
                    != b"SuperFlow"
            {
                continue;
            }
            let visible = x.get_window_attributes(id)?.reply()?.map_state == MapState::VIEWABLE;
            if !activated && !visible {
                activated = Command::new("gdbus")
                    .args([
                        "call",
                        "--session",
                        "--dest",
                        &destination,
                        "--object-path",
                        "/StatusNotifierItem",
                        "--method",
                        "org.kde.StatusNotifierItem.Activate",
                        "0",
                        "0",
                    ])
                    .output()?
                    .status
                    .success();
            } else if activated && visible {
                // A mapped window alone can still be a blank surface. Check for
                // a light workspace with dark text in the isolated 24-bit display.
                let g = x.get_geometry(id)?.reply()?;
                let image = x
                    .get_image(ImageFormat::Z_PIXMAP, id, 0, 0, g.width, g.height, u32::MAX)?
                    .reply()?;
                let pixels = image.data.chunks_exact(4);
                let light = pixels
                    .clone()
                    .filter(|p| p[..3].iter().all(|&v| v > 210))
                    .count();
                let dark = pixels
                    .clone()
                    .filter(|p| p[..3].iter().all(|&v| v < 95))
                    .count();
                if light > pixels.len() / 2 && dark > 150 {
                    return Ok(());
                }
            }
        }
    }
    anyhow::bail!("no painted workspace after tray activation (activated={activated})")
}
