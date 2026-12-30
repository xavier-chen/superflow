# SuperFlow Rust developer guide

The Rust implementation exchanges keyboard, mouse, clipboard text, system audio, and
microphone audio with the v2 Go build. It has native input and audio backends
for macOS, Linux X11, and Windows. Windows currently has build coverage.
On Linux X11, SuperFlow can send a window or a display to a paired
Go viewer over H.264. It supports viewport matching, resizing an application
window, and controlling the shared source. The Rust viewer can open windows
or displays from a paired Go or Rust hub.
On macOS 14.2 or later, SuperFlow can send a window or display using
ScreenCaptureKit. Capturing requires Screen & System Audio Recording
permission. Accessibility permission enables input to the focused source
and resizing for application windows. The Mac uses VideoToolbox for H.264
encoding and decoding, with a built-in software fallback. [Apple VideoToolbox](https://developer.apple.com/documentation/videotoolbox/vtcompressionsession-api-collection)

## Desktop app

```sh
cargo build --locked --release --features desktop --manifest-path rust/Cargo.toml
rust/target/release/superflow-rust ui
```

On the computer that created the workspace, choose **Overview → Arrange
screens** to position devices. A node with only its own screen in its saved
profile displays the pair of screens negotiated at connection time. The
desktop clears this preview on disconnect and leaves the profile unchanged.

**Overview** shows round-trip latency and transfer rates. **Audio &
microphone** offers separate volume controls for connected peers. Choose the
system language, English or Simplified Chinese in **Settings**. On first
launch, the Rust app inherits the Go app's language and reconnect preference.

Use the tray menu to reopen the workspace or quit. When a Linux desktop
has no tray service, launching SuperFlow again reveals the hidden window
and keeps its connections active. The desktop binary also supports the
headless commands for testing and background nodes.

Open **Remote windows** from the workspace to browse a connected device's
windows or displays while keyboard, mouse, clipboard, and audio stay active.
Use **Share screen** on macOS or Linux X11 to send a window or display to a
connected device. The receiver opens the viewer when the offer arrives.
Use **Stop screen share** from the tray to end capture and release any keys
held in the shared window.

Use `superflow-rust install` to install SuperFlow for the current user.
On macOS, run it from a packaged `SuperFlow.app`. Use
`superflow-rust autostart enable` or `autostart disable` to control background
sharing at sign-in.

## Package the desktop app

Build the target binary with the `desktop` feature and pass it to the Rust
packager. For example, on an Apple silicon Mac:

```sh
MACOSX_DEPLOYMENT_TARGET=14.2 cargo build --locked --release \
  --features desktop --bin superflow-rust --target aarch64-apple-darwin \
  --manifest-path rust/Cargo.toml
cargo run --locked --bin superflow-package --manifest-path rust/Cargo.toml -- \
  rust/target/aarch64-apple-darwin/release/superflow-rust \
  aarch64-apple-darwin dist/superflow
```

Use the target executable and matching Rust target triple for Windows or
Linux. Windows ZIP packaging uses the system `tar` with ZIP support. Linux
uses `.tar.gz`. For Linux packaging, set `SUPERFLOW_LINUX_X11_RUNTIME` to a
directory containing `libxkbcommon.so.0`, `libxkbcommon-x11.so.0`,
`libxcb-xkb.so.1`, and their combined `X11_RUNTIME_NOTICES.txt`, built for
the same target and supported distribution baseline. The archive carries
these libraries for X11 viewing. The macOS ZIP contains an application bundle signed locally.
For a Developer ID build, pass `SUPERFLOW_MAC_SIGNING_IDENTITY` to the
packager and notarize the resulting archive before distributing it. Each
archive contains setup instructions and third-party notices generated from
the target's locked dependencies.

## Create a workspace

```sh
superflow-rust init --name "Desk"
superflow-rust invitation
```

Copy the invitation to the other device, run `superflow-rust pair --name "Laptop"`,
and paste the invitation into the prompt. Start both devices with
`superflow-rust run`. The default profile is in the user configuration
directory under `SuperFlow`. Initialization and pairing preserve any
existing profile. Use `--config` to create a separate workspace.

`superflow-rust discover` lists active SuperFlow hubs on the local network.
Already-paired nodes can follow an address change by matching the certificate
fingerprint in the signed TLS handshake. Explicit addresses from the
invitation remain available for fallback.

## Run on a paired Mac

```sh
cargo build --locked --release --manifest-path rust/Cargo.toml
rust/target/release/superflow-rust \
  --config "$HOME/Library/Application Support/SuperFlow/v2.json" \
  --peer "Name of the paired computer"
```

Stop the Go process on the Mac before starting the Rust app so both apps do not
try to capture the same input or listen on the same port. Keep the paired Go
app running on the second computer. The Mac app needs Accessibility and
Input Monitoring for its signed application.

SuperFlow reuses the existing device identity, pairing token, pinned
certificate, and saved screen layout.
When the Rust app joins as a node, it uses the coordinates supplied by
the paired hub. A Rust hub can accept multiple paired devices and grants
keyboard and mouse focus to one device at a time. New paired devices are
added to the saved layout when automatic placement is enabled. Press
Ctrl+Alt+Esc to return to the local desktop during an outbound handoff.

## Run on Linux

Build SuperFlow with the same Cargo command and launch it from the X11
session, passing `"$HOME/.config/SuperFlow/v2.json"` to `--config`. Stop the Go
instance on that computer first. The backend uses XInput 2.1 for capture,
XTEST for injection, and XFixes for cursor visibility. Ctrl+Alt+Esc releases
the capture if an outbound handoff is active.
Linux window and display capture use X11 shared memory when available and
can also capture through a regular X11 connection. [X.Org MIT-SHM guide](https://www.x.org/releases/X11R7.6-RC1/doc/xextproto/shm.pdf#page=6)

On Wayland, SuperFlow checks that it can connect to the X display before
selecting XWayland for the main window. This lets the tray hide and restore
the window. Without XWayland, restore the minimized window from the desktop
overview. The sharing process keeps `WAYLAND_DISPLAY` and uses evdev and
uinput in both cases. Window and display capture still requires an X11 session.

Set `input_devices` to the readable keyboard and mouse paths
under `/dev/input/by-id` and grant the user access to `/dev/uinput`.
Set `screen_width` and `screen_height` when an XWayland display is unavailable.
Use Ctrl+Alt+F12 to switch to the first available peer and Ctrl+Alt+Esc to
return. Capture starts with the configured physical devices.

## Run on Windows

Build with Cargo and launch `superflow-rust.exe --config
"%APPDATA%\SuperFlow\v2.json"` from Command Prompt. Stop the Go instance on
that computer first. The backend uses native Win32 hooks and SendInput.

## Audio

SuperFlow reads the existing four audio routes, destination, system audio
gains, codec, and buffer duration from the v2 profile. Capture is active only
while the configured destination is connected. The Rust Opus codec is built
into the executable.

`superflow-rust audio-devices` lists capture and playback devices with the
same IDs used in Go profiles. Routes starting with `@self audio-capture` or
`@self audio-play` use the built-in audio backend. Both subcommands use
48 kHz stereo signed 16-bit little-endian PCM. On Linux, the program uses the
desktop's PulseAudio or PipeWire-Pulse service. Building on Debian-family
distributions requires `pkg-config` and `libasound2-dev`.

The **Share system sound** preset uses the selected system output's native
loopback. On macOS, that requires macOS 14.6 or later and the system audio
permission. An existing Go route for a virtual audio input continues to
work. [CPAL platform requirements](https://github.com/RustAudio/cpal/blob/v0.18.2/README.md)

## View a remote window

Use the paired node's profile while the node's background service is stopped.

```sh
superflow-rust window-list --kind window
superflow-rust window-view --id 123 --control --resize
```

Pass `--kind display` to either command for a desktop display. To view without
control, omit `--control` and `--resize`. The viewer preserves the source
aspect ratio and requests a stream at the window's pixel size. Press
Ctrl+Alt+F10 to switch between matching and original pixels. Press
Ctrl+Alt+F11 to toggle full screen. On Debian-family
systems, source builds use the `libxkbcommon-x11-0` package. Linux release archives bundle the runtime.

## Tests

Run these commands from the repository root.

```sh
cargo test --locked --manifest-path rust/Cargo.toml
cargo build --locked --manifest-path rust/Cargo.toml
SUPERFLOW_RUST_BINARY="$PWD/rust/target/debug/superflow-rust" go test -v ./tests/interop
```

The interoperability test creates temporary identities on loopback, tests
both Go/Rust role assignments, and exercises focus acknowledgment, paired
coordinates, multi-device focus, and disconnect cleanup with one Shift key
still held. The headless probe does not access local input or the clipboard.

On Linux, verify native input in an isolated X11 server.

```sh
SUPERFLOW_X11_TEST=1 xvfb-run -a cargo test --locked --manifest-path rust/Cargo.toml isolated_x11_capture_and_release
SUPERFLOW_RUST_BINARY="$PWD/rust/target/debug/superflow-rust" SUPERFLOW_RUST_X11=1 \
  SUPERFLOW_RUST_CLIPBOARD_X11=1 \
  xvfb-run -a go test -v ./tests/interop
```

These tests check overlapping left and right Shift, cleanup, and whether
another client can grab the pointer after SuperFlow releases it. The native
interoperability test also verifies the X11 key state after the Go peer
disconnects with right Shift still held. The clipboard test requires `xclip`
as a test fixture and checks that text reaches either side without echoing
back to the sender. The audio fixture sends a synthetic system audio signal
from Rust to Go and a synthetic microphone signal from Go to Rust using
PCM and Opus.

Set `SUPERFLOW_RUST_WINDOW_X11=1` in the isolated Xvfb environment to verify
that the Go viewer can decode a Rust H.264 capture of a selected window at
the requested size, control the focused window, and release keys when the
stream closes. The test also checks that the native Rust viewer displays a
frame from a Go sender.

Set `SUPERFLOW_RUST_DESKTOP_X11=1` with the desktop build, Xvfb, and a separate
D-Bus session to verify that the workspace hides on close and reopens only
from its tray icon.

To check that the window also paints its contents after a background launch
with both display variables set, install `gdbus` and run

```sh
dbus-run-session -- xvfb-run -a -s "-screen 0 1280x800x24 -noreset" \
  cargo test --locked --manifest-path rust/Cargo.toml --features desktop --test linux_tray -- --ignored
```

Set `SUPERFLOW_RUST_DISCOVERY=1` in a test environment with an isolated
multicast-capable network to test discovery with the Go build.

For a physical test, use each machine's own mouse to cross into the other
machine. Check left Shift, right Shift, and releasing one while the other
stays held. Verify that the Mac pointer returns without touching the Dock.
Disconnect during a held Shift and check that the receiving desktop no
longer reports that key pressed. The optional `--diagnostics` mode reports
handoffs, Shift transitions, and cleanup counts without logging ordinary
typing or pairing credentials.
