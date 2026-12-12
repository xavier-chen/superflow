# Open-source acknowledgments

Thank you to the maintainers and contributors who make SuperFlow's desktop, networking, and audio features possible.

| Project | Contribution |
| --- | --- |
| [Fyne](https://github.com/fyne-io/fyne) and [fyne.io/systray](https://github.com/fyne-io/systray) | Shared desktop UI and native tray integration |
| [quic-go](https://github.com/quic-go/quic-go) | QUIC streams and datagrams for input, clipboard, and audio |
| [go.264](https://github.com/oops1/go.264) | Go H.264 video codec for portable builds |
| [Opus](https://opus-codec.org/) | Audio compression and packet loss concealment |
| [purego](https://github.com/ebitengine/purego) and [go-wca](https://github.com/moutend/go-wca) | Native system calls and Windows Core Audio integration |
| [Go PulseAudio client](https://github.com/jfreymuth/pulse), [XGB](https://github.com/jezek/xgb), and [godbus](https://github.com/godbus/dbus) | Linux audio, X11 input, and D-Bus integration |
| [winres](https://github.com/tc-hib/winres) | Windows executable icons, manifests, and version resources |
| [Go fonts](https://go.dev/blog/go-fonts) by Bigelow & Holmes | Typeface used for the documentation wordmark |
| [egui](https://github.com/emilk/egui), [winit](https://github.com/rust-windowing/winit), and [softbuffer](https://github.com/rust-windowing/softbuffer) | Rust desktop workspace and remote window display |
| [Quinn](https://github.com/quinn-rs/quinn) and [rustls](https://github.com/rustls/rustls) | Rust QUIC and TLS transport |
| [CPAL](https://github.com/RustAudio/cpal), [ruopus](https://crates.io/crates/ruopus), and [OxideAV H.264](https://crates.io/crates/oxideav-h264) | Rust audio I/O and built-in codecs |

[Deskflow](https://github.com/deskflow/deskflow) inspired the multi-computer keyboard and mouse workflow. The current Rust dependencies are listed in [Cargo.lock](rust/Cargo.lock), and the previous Go implementation records its dependencies in [go.mod](go.mod). Release archives include third-party license texts in `THIRD_PARTY_NOTICES.txt`. The wordmark's font notice is included with the [brand assets](docs/assets/GO-FONT-LICENSE.txt).

## 开源致谢

感谢维护者和贡献者。Fyne 与 systray 提供界面和托盘，quic-go 提供网络传输，Opus 提供音频压缩与丢包补偿，go.264 提供便携版的 H.264 视频编解码。purego、go-wca、Go PulseAudio 客户端、XGB 和 godbus 支撑各平台系统接口，winres 用于生成 Windows 应用资源。文档字标采用 Bigelow & Holmes 为 Go 设计的字体。

感谢 Deskflow 对多电脑键鼠工作流的启发。Go 版的依赖见 [go.mod](go.mod)。

Rust 版使用 egui、winit、softbuffer、Quinn、rustls、CPAL、ruopus 和 OxideAV H.264 等开源依赖。版本与许可随发行包提供，完整依赖树见 [Cargo.lock](rust/Cargo.lock)。
