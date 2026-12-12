<p align="center">
  <img src="docs/assets/superflow-logo.svg" width="250" alt="SuperFlow">
</p>

<h1 align="center">让多台电脑共用一个工作空间</h1>

<p align="center">
  在 macOS、Windows 和 Linux 之间共享键鼠、剪贴板和声音。打开已配对电脑上的窗口或桌面，直接在本机查看和操作。
</p>

<p align="center">
  <strong><a href="#下载">下载 1.0</a></strong>
  &nbsp;·&nbsp; <a href="#快速开始">快速开始</a>
  &nbsp;·&nbsp; <a href="#屏幕共享">屏幕共享</a>
  &nbsp;·&nbsp; <a href="README.md" lang="en">English</a>
</p>

## 下载

**SuperFlow 1.0** 已使用 Rust 实现。 [发行说明与 SHA-256 校验值](https://github.com/xavier-chen/superflow/releases/tag/v1.0.0)

| 系统 | 下载 |
| --- | --- |
| macOS 14.2+ | [Apple 芯片](https://github.com/xavier-chen/superflow/releases/download/v1.0.0/SuperFlow-1.0.0-macos-arm64.zip) |
| Windows 10+ | [x64](https://github.com/xavier-chen/superflow/releases/download/v1.0.0/SuperFlow-1.0.0-windows-amd64.zip) |
| Linux | [x64](https://github.com/xavier-chen/superflow/releases/download/v1.0.0/SuperFlow-1.0.0-linux-amd64.tar.gz) · [ARM64](https://github.com/xavier-chen/superflow/releases/download/v1.0.0/SuperFlow-1.0.0-linux-arm64.tar.gz) |

Linux x64 包要求 glibc 2.39 或更新版本，ARM64 包要求 glibc 2.31 或更新版本。macOS 包使用临时签名，尚未通过 Apple 公证。 [Apple 关于打开下载应用的说明](https://support.apple.com/zh-cn/102445)

## 快速开始

1. 解压并打开 SuperFlow。选择 **设置 → 安装到当前用户**，将应用添加到本机。
2. 在第一台电脑选择 **创建工作区**，再选择 **添加设备 → 复制邀请**。在另一台电脑选择 **通过邀请加入**，粘贴邀请并连接。
3. 在 **设备 → 设备布局 → 调整布局** 中按实际摆放排列屏幕。将鼠标移过相邻屏幕的边缘即可切换。按 `Ctrl+Alt+Esc` 返回本机。

| 功能 | 用法 |
| --- | --- |
| **键盘与鼠标** | 跨屏移动鼠标，在当前电脑上输入和操作。 |
| **文本剪贴板** | 在已配对的电脑之间复制和粘贴文本。 |
| **声音与麦克风** | 收听或发送系统声音，混合多台设备的声音并分别调整音量，也可以单独设置麦克风路由。 |
| **托盘与菜单栏** | 关闭工作区窗口后继续共享，从托盘或菜单栏重新打开。 |
| **界面语言** | 跟随系统语言，或在设置中选择简体中文与英文。 |

**从 Go 版升级**时，请先退出这台设备上的旧应用，再打开 1.0。SuperFlow 会沿用 v2 配置，保留设备身份、配对、音频设置和屏幕布局。仍运行 Go 版的设备可以继续配对使用。

## 屏幕共享

在 **设备** 页选择 **远端窗口**，再选 **窗口** 或 **桌面**。打开后可启用键鼠操作，也可以让源窗口匹配本机查看器尺寸。H.264 画面通过已配对设备之间的加密连接传输。

macOS 和 Linux X11 支持发起窗口与桌面共享。Windows 支持接收、查看和操作共享画面。macOS 采集需要屏幕与系统音频录制权限，键鼠共享需要辅助功能和输入监控权限。Linux Wayland 的键鼠共享需要访问已配置的输入设备和 `/dev/uinput`。 [平台设置与屏幕共享说明](rust/README.md)

## 从源码构建

安装 Rust 和 Cargo 后，在仓库根目录运行下面的命令。

```sh
cargo build --locked --release --features desktop --bin superflow-rust --manifest-path rust/Cargo.toml
rust/target/release/superflow-rust ui
```

构建依赖、打包、音频路由和互通测试见 [Rust 开发指南](rust/README.md)。旧版实现见 [Go 开发指南](docs/GO.md)。

## 项目链接

[发行记录](https://github.com/xavier-chen/superflow/releases) · [反馈问题](https://github.com/xavier-chen/superflow/issues/new) · [开源致谢](ACKNOWLEDGMENTS.md#开源致谢)
