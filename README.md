<p align="center">
  <img src="docs/assets/superflow-logo.svg" width="250" alt="SuperFlow">
</p>

<h1 align="center">Share your keyboard, mouse, and audio across computers</h1>

<p align="center">
  Move between macOS, Windows, and Linux from one desk. Copy text across devices and bring their sound and microphones into the same workspace.
</p>

<p align="center">
  <strong><a href="#download">Download</a></strong>
  &nbsp;·&nbsp; <a href="#quick-start">Quick start</a>
  &nbsp;·&nbsp; <a href="#screen-sharing">Screen sharing</a>
  &nbsp;·&nbsp; <a href="README.zh-CN.md" lang="zh-CN">简体中文</a>
</p>

<p align="center">
  <img src="docs/assets/workspace.png" width="880" alt="SuperFlow 0.8.0-alpha workspace showing a Mac mini and a Linux workstation side by side, with keyboard, mouse, and clipboard sharing enabled">
</p>

## Download

The Go desktop app is available to [build from source](#build-from-source). The published installers below are for **0.7.0-alpha**. [Release notes and checksums](https://github.com/xavier-chen/superflow/releases/tag/v0.7.0-alpha)

| Platform | Download |
| --- | --- |
| macOS 14+ | [Apple Silicon](https://github.com/xavier-chen/superflow/releases/download/v0.7.0-alpha/SuperFlow-0.7.0-alpha-macos-arm64.zip) |
| Windows 10+ | [x64](https://github.com/xavier-chen/superflow/releases/download/v0.7.0-alpha/SuperFlow-0.7.0-alpha-windows-x64.zip) |
| Linux | [x64](https://github.com/xavier-chen/superflow/releases/download/v0.7.0-alpha/SuperFlow-0.7.0-alpha-linux-x64.tar.gz) · [ARM64](https://github.com/xavier-chen/superflow/releases/download/v0.7.0-alpha/SuperFlow-0.7.0-alpha-linux-arm64.tar.gz) |

The screenshot shows the workspace in **0.8.0-alpha**.

## Quick start

1. Open SuperFlow on the computer with your keyboard and mouse. Choose **Use this keyboard and mouse** and copy the connection invitation.
2. On the other computer, choose **Connect to another computer** and paste the invitation. SuperFlow sets the address and initial screen layout.
3. Open **Screen layout** to match the arrangement on your desk, then move your pointer across a shared edge. Press `Ctrl+Alt+Esc` to return to the local computer.

| Feature | What you can do |
| --- | --- |
| **Keyboard and mouse** | Move between computers at screen edges and type on the active computer. |
| **System audio** | Mix audio from several computers and set the volume for each source. |
| **Microphone** | Route a microphone independently when you enable sharing. |
| **Text clipboard** | Copy and paste text across paired computers. |
| **Tray and menu bar** | Manage sharing in the background. On macOS, reopen the window from the menu bar icon. |

Use **Audio & microphone** to share system sound on the source computer and play it on the destination. The app follows your system language, with a manual switch under **Settings → Language**.

## Screen sharing

In the Go desktop app, choose **Devices → Remote windows** to open an application window from a paired computer. Choose **Remote desktop** to view an entire display. The viewer can match its resolution to the local window, show the original pixels, and send keyboard and mouse input when enabled.

macOS 14+ and Linux X11 can share windows and displays. Windows can view an incoming share. Video travels over the existing encrypted connection using H.264. Either computer in a directly paired set can start an edge crossing with its own keyboard and mouse.

## Build from source

Install **Go 1.26 or later** and the graphics toolchain for your platform, then run this command from the repository root.

```sh
go run ./cmd/superflow-build --desktop
```

The desktop package is written to `dist/`. Run `go test ./...` for the Go test suite. For a headless build, use `go run ./cmd/superflow-build --all`.

The [Rust input preview](rust/README.md) supports keyboard and mouse sharing on macOS and Linux X11. It can connect to the Go app using the same pairing and screen layout.

<details>
<summary>Platform requirements</summary>

- **macOS** requires Xcode Command Line Tools to build. Enable Accessibility and Input Monitoring for local input sharing. Screen capture requires Screen Recording permission. A virtual audio device is required to capture system audio or expose a remote microphone to other apps.
- **Windows** builds with MinGW. System audio capture uses WASAPI loopback.
- **Linux** builds with a C compiler and OpenGL/X11 development libraries. The desktop UI uses X11 or Xwayland. Wayland input sharing is experimental and can require access to evdev and uinput.

</details>

<details>
<summary>Network and audio</summary>

SuperFlow pairs computers over QUIC and pins the invitation host’s TLS certificate. Input, clipboard, and screen sharing use separate reliable streams. Pointer motion and audio use datagrams. Audio negotiates Opus when available and falls back to PCM.

</details>

## Project links

[Report an issue](https://github.com/xavier-chen/superflow/issues/new) · [Open-source credits](ACKNOWLEDGMENTS.md) · [Brand assets](docs/assets/)
