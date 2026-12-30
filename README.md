<p align="center">
  <img src="docs/assets/superflow-logo.svg" width="218" alt="SuperFlow">
</p>

<h1 align="center">One keyboard and mouse across your computers</h1>

<p align="center">
  Move the pointer from a Mac to a Linux workstation or a Windows PC.<br>
  Copy text, route audio and your microphone, or bring a remote window onto your screen.
</p>

<p align="center">
  <strong><a href="#download">Download</a></strong>
  &nbsp;·&nbsp; <a href="#quick-start">Quick start</a>
  &nbsp;·&nbsp; <a href="#windows-and-displays">Screen sharing</a>
  &nbsp;·&nbsp; <a href="#build-from-source">Build from source</a>
  &nbsp;·&nbsp; <a href="README.zh-CN.md" lang="zh-CN">简体中文</a>
</p>

<p align="center">
  <a href="docs/assets/workspace.png"><img src="docs/assets/workspace.png" width="960" alt="SuperFlow Overview with a studio laptop between two connected computers, live network statistics and sharing controls"></a>
</p>

<p align="center">
  <sub>SuperFlow 1.0.1 · Overview with three devices in a local test session</sub>
</p>

## Download

**New in 1.0.1** · See your screen layout, connection quality and sharing controls in one view. On Linux, the update fixes a black window when reopening SuperFlow from the tray on [Wayland](#linux-and-wayland).

| Platform | SuperFlow 1.0.1 |
| --- | --- |
| macOS 14.2+ | [Apple silicon](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SuperFlow-1.0.1-macos-arm64.zip) |
| Windows 10+ | [x64](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SuperFlow-1.0.1-windows-amd64.zip) |
| Linux | [x64 · glibc 2.39+](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SuperFlow-1.0.1-linux-amd64.tar.gz) · [ARM64 · glibc 2.31+](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SuperFlow-1.0.1-linux-arm64.tar.gz) |

[Release notes](https://github.com/xavier-chen/superflow/releases/tag/v1.0.1) · [SHA-256 checksums](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SHA256SUMS.txt)

The macOS app is ad hoc signed and has not been notarized. [Apple’s guide to opening downloaded apps](https://support.apple.com/en-us/102445)

## Quick start

Extract the archive and open SuperFlow on each computer. To keep the app in your applications list, choose **Settings → Install for this user** after setup.

1. **Create a workspace.** Open SuperFlow on your first computer and choose **Create a workspace**. Select **Add device → Copy invitation**.
2. **Pair a second computer.** Choose **Join with an invitation**, paste the invitation and select **Connect**. Share invitations only with devices you trust.
3. **Arrange the screens.** On the first computer, open **Overview → Arrange screens** and drag the devices into the same positions as your monitors. Choose **Save layout**.

Move the pointer across a shared edge to switch computers. Press <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Esc</kbd> to return to the local computer.

**Upgrading from Go?** Quit the old app on the computer you are upgrading. The Rust app reuses your v2 profile, including pairing, screen positions and audio settings. You can upgrade one computer at a time.

## The new workspace

**Overview** shows which devices are online, the average round-trip time and current transfer rates. The sidebar folds into icons in smaller windows so the layout and sharing controls stay in view. If the first computer manages your layout, **View layout** shows the positions it supplied when you connected.

| Open | What you can do |
| --- | --- |
| **Devices** | Pick a connected computer to view its windows or share your screen. |
| **Audio & microphone** | Send system audio, route the microphone separately and adjust the volume for each device. |
| **Input & clipboard** | Turn keyboard and mouse sharing or text clipboard sync on and off independently. |
| **Settings** | Start sharing at sign-in and choose English, Simplified Chinese or the system language. |

Close the window to keep sharing in the background. Reopen it from the macOS menu bar or the system tray.

### Linux and Wayland

On Wayland, SuperFlow uses **XWayland** for the workspace window when available. This fixes a blank window when reopening from the tray. On a Wayland-only desktop, the window minimizes instead. Restore it from the desktop overview.

Keyboard and mouse sharing continues to use **evdev** and **uinput** in both cases. It requires access to the selected input devices and `/dev/uinput`. [Linux setup](rust/README.md#run-on-linux)

## Windows and displays

Open **Devices → Remote windows** next to the computer you want to use. Choose **Windows** for a single app or **Displays** for a full desktop. Enable **Allow control** to interact with the source. For an individual window, you can also match its size to the viewer.

SuperFlow sends H.264 video over the existing encrypted connection. macOS and Linux X11 can share windows and displays. Windows can receive, view and control incoming shares. XWayland support for the workspace does not enable native Wayland screen capture.

On macOS, allow **Screen & System Audio Recording** for capture and **Accessibility** and **Input Monitoring** for keyboard and mouse sharing.

## Build from source

Install Rust and the [platform dependencies](rust/README.md), then run these commands from the repository root.

```sh
cargo build --locked --release --features desktop --bin superflow-rust --manifest-path rust/Cargo.toml
rust/target/release/superflow-rust ui
```

[Rust developer guide](rust/README.md) · [Go developer guide](docs/GO.md) · [Report an issue](https://github.com/xavier-chen/superflow/issues/new) · [Open-source credits](ACKNOWLEDGMENTS.md)
