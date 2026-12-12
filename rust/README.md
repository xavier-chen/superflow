# SuperFlow Rust input preview

This is the first migration step. The macOS Rust executable exchanges keyboard
and mouse events with the v2 Go build. The existing Go app supplies the native
backend on the other machine.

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
the paired hub. It accepts one keyboard and mouse session at a time. Press
Ctrl+Alt+Esc to return to the local Mac during an outbound handoff.

The release build is an input-only command-line preview. Audio, clipboard
sync, screen sharing, discovery, and the GUI continue to live in the Go app.
Rust has a native macOS backend in this step. Its headless protocol probe can
also run on other supported Rust targets.

## Tests

Run these commands from the repository root.

```sh
cargo test --locked --manifest-path rust/Cargo.toml
cargo build --locked --manifest-path rust/Cargo.toml
SUPERFLOW_RUST_BINARY="$PWD/rust/target/debug/superflow-rust" go test -v ./tests/interop
```

The interoperability test creates temporary identities on loopback, tests
both Go/Rust role assignments, and exercises focus acknowledgment, paired
coordinates, and disconnect cleanup with one Shift key still held. The
headless probe does not capture or inject OS input.

For a physical test, use each machine's own mouse to cross into the other
machine. Check left Shift, right Shift, and releasing one while the other
stays held. Verify that the Mac pointer returns without touching the Dock.
Disconnect during a held Shift and check that the receiving desktop no
longer reports that key pressed. The optional `--diagnostics` mode reports
handoffs, Shift transitions, and cleanup counts without logging ordinary
typing or pairing credentials.
