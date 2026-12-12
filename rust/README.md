# SuperFlow Rust preview

The Rust preview exchanges keyboard, mouse, and clipboard text with the v2 Go
build. It has native input backends for macOS, Linux X11, and Windows. Windows
input currently has build coverage. Audio, screen sharing, discovery, and the
desktop app are available in the Go build.

## Run on a paired Mac

```sh
cargo build --locked --release --manifest-path rust/Cargo.toml
rust/target/release/superflow-rust \
  --config "$HOME/Library/Application Support/SuperFlow/v2.json" \
  --peer "Name of the paired computer"
```

Stop the Go process on the Mac before starting the preview so both apps do not
try to capture the same input or listen on the same port. Keep the paired Go
app running on the second computer. The Mac preview needs Accessibility and
Input Monitoring for its signed application.

The preview reads the existing profile without changing it. It reuses the
device identity, pairing token, pinned certificate, and saved screen layout.
When the Rust preview joins as a node, it uses the coordinates supplied by
the paired hub. A Rust hub can accept multiple paired devices and grants
keyboard and mouse focus to one device at a time. Automatic placement lasts
for the hub process lifetime. Press Ctrl+Alt+Esc to return to the local
desktop during an outbound handoff.

## Run on Linux X11

Build the preview with the same Cargo command and launch it from the X11
session, passing `"$HOME/.config/SuperFlow/v2.json"` to `--config`. Stop the Go
instance on that computer first. The backend uses XInput 2.1 for capture,
XTEST for injection, and XFixes for cursor visibility. Ctrl+Alt+Esc releases
the capture if an outbound handoff is active.

## Run on Windows

Build with Cargo and launch `superflow-rust.exe --config
"%APPDATA%\SuperFlow\v2.json"` from Command Prompt. Stop the Go instance on
that computer first. The backend uses native Win32 hooks and SendInput.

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
back to the sender.

For a physical test, use each machine's own mouse to cross into the other
machine. Check left Shift, right Shift, and releasing one while the other
stays held. Verify that the Mac pointer returns without touching the Dock.
Disconnect during a held Shift and check that the receiving desktop no
longer reports that key pressed. The optional `--diagnostics` mode reports
handoffs, Shift transitions, and cleanup counts without logging ordinary
typing or pairing credentials.
