<p align="center">
  <img src="docs/assets/superflow-logo.svg" width="250" alt="SuperFlow">
</p>

<h1 align="center">One workspace across your computers</h1>

<p align="center">
  Share a keyboard, mouse, clipboard, and audio across macOS, Windows, and Linux. Open a window or display from a paired computer and control it from your desk.
</p>

<p align="center">
  <strong><a href="#download">Download 1.0</a></strong>
  &nbsp;·&nbsp; <a href="#quick-start">Quick start</a>
  &nbsp;·&nbsp; <a href="#screen-sharing">Screen sharing</a>
  &nbsp;·&nbsp; <a href="README.zh-CN.md" lang="zh-CN">简体中文</a>
</p>

## Download

**SuperFlow 1.0** is the Rust release. [Release notes and SHA-256 checksums](https://github.com/xavier-chen/superflow/releases/tag/v1.0.0)

| Platform | Download |
| --- | --- |
| macOS 14.2+ | [Apple silicon](https://github.com/xavier-chen/superflow/releases/download/v1.0.0/SuperFlow-1.0.0-macos-arm64.zip) |
| Windows 10+ | [x64](https://github.com/xavier-chen/superflow/releases/download/v1.0.0/SuperFlow-1.0.0-windows-amd64.zip) |
| Linux | [x64](https://github.com/xavier-chen/superflow/releases/download/v1.0.0/SuperFlow-1.0.0-linux-amd64.tar.gz) · [ARM64](https://github.com/xavier-chen/superflow/releases/download/v1.0.0/SuperFlow-1.0.0-linux-arm64.tar.gz) |

Linux packages target glibc 2.39+ on x64 and glibc 2.31+ on ARM64. The macOS archive is ad-hoc signed. Apple notarization is pending. [Apple guidance on opening downloaded apps](https://support.apple.com/en-us/102445)

## Quick start

1. Extract the archive and open SuperFlow. Use **Settings → Install for this user** to add it to your applications.
2. Choose **Create a workspace**, then use **Add device → Copy invitation**. On the second computer, choose **Join with an invitation**, paste it, and connect.
3. Open **Devices → Screen layout → Adjust** and arrange the screens as they sit on your desk. Move the pointer across a shared edge. Press `Ctrl+Alt+Esc` to return to the local computer.

| Feature | What you can do |
| --- | --- |
| **Keyboard and mouse** | Move across screens and type on the active computer. |
| **Text clipboard** | Copy and paste text between paired computers. |
| **Audio and microphone** | Send or listen to system sound, mix devices, adjust their volume, and route the microphone independently. |
| **Tray and menu bar** | Keep sharing in the background and reopen the workspace from the tray. |
| **Language** | Follow the system language or select English or Simplified Chinese in **Settings**. |

**Upgrading from Go?** Quit the old app on the device you are upgrading, then open 1.0. SuperFlow reuses your v2 profile, including device identities, pairing, audio settings, and screen layout. Devices running the Go version can stay paired during the upgrade.

## Screen sharing

On **Devices**, choose **Remote windows** and select **Windows** or **Displays**. You can enable keyboard and mouse control and match the source window to the local viewer size. The H.264 video stream uses the existing encrypted connection to the paired device.

macOS and Linux X11 can share application windows and displays. Windows can receive, view, and control an incoming share. On macOS, grant Screen & System Audio Recording permission for capture and Accessibility and Input Monitoring for keyboard and mouse sharing. Linux Wayland keyboard and mouse sharing requires access to the configured input devices and `/dev/uinput`. [Platform setup and screen-sharing controls](rust/README.md)

## Build from source

Install Rust and Cargo, then run these commands from the repository root.

```sh
cargo build --locked --release --features desktop --bin superflow-rust --manifest-path rust/Cargo.toml
rust/target/release/superflow-rust ui
```

For platform dependencies, packaging, audio routing, and interoperability tests, see the [Rust developer guide](rust/README.md). The [Go developer guide](docs/GO.md) covers the previous implementation.

## Project links

[Releases](https://github.com/xavier-chen/superflow/releases) · [Report an issue](https://github.com/xavier-chen/superflow/issues/new) · [Open-source credits](ACKNOWLEDGMENTS.md)
