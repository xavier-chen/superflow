<p align="center">
  <img src="docs/assets/superflow-logo.svg" width="218" alt="SuperFlow">
</p>

<h1 align="center">让多台电脑共用一套键鼠</h1>

<p align="center">
  把鼠标移过屏幕边缘，就能在 Mac、Linux 工作站和 Windows 电脑之间切换。<br>
  跨设备复制文本、共享声音和麦克风，或在本机打开另一台电脑上的应用窗口。
</p>

<p align="center">
  <strong><a href="#下载">下载</a></strong>
  &nbsp;·&nbsp; <a href="#快速开始">快速开始</a>
  &nbsp;·&nbsp; <a href="#共享窗口与桌面">屏幕共享</a>
  &nbsp;·&nbsp; <a href="#从源码构建">从源码构建</a>
  &nbsp;·&nbsp; <a href="README.md" lang="en">English</a>
</p>

<p align="center">
  <a href="docs/assets/workspace.zh-CN.png"><img src="docs/assets/workspace.zh-CN.png" width="960" alt="SuperFlow 概览展示三台电脑的相对位置、两台已连接设备、实时网络状态和共享功能"></a>
</p>

<p align="center">
  <sub>SuperFlow 1.0.1 概览 · 截图来自三台示例设备组成的本地测试环境</sub>
</p>

## 下载

**1.0.1 更新** · 在概览页即可查看屏幕布局、连接质量和共享开关。Linux 版修复了在 [Wayland 桌面](#linux-与-wayland)上从托盘重新打开窗口时出现的黑屏。

| 平台 | SuperFlow 1.0.1 |
| --- | --- |
| macOS 14.2+ | [Apple 芯片](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SuperFlow-1.0.1-macos-arm64.zip) |
| Windows 10+ | [x64](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SuperFlow-1.0.1-windows-amd64.zip) |
| Linux | [x64 · glibc 2.39+](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SuperFlow-1.0.1-linux-amd64.tar.gz) · [ARM64 · glibc 2.31+](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SuperFlow-1.0.1-linux-arm64.tar.gz) |

[发行说明](https://github.com/xavier-chen/superflow/releases/tag/v1.0.1) · [SHA-256 校验值](https://github.com/xavier-chen/superflow/releases/download/v1.0.1/SHA256SUMS.txt)

macOS 应用使用临时签名，尚未通过 Apple 公证。[Apple 关于打开下载应用的说明](https://support.apple.com/zh-cn/102445)

## 快速开始

在每台电脑上解压并打开 SuperFlow。完成首次设置后，可选择 **设置 → 安装到当前用户**，将应用添加到本机应用列表。

1. **创建工作区。** 在第一台电脑上打开 SuperFlow，选择 **创建工作区**，再点 **添加设备 → 复制邀请**。
2. **连接第二台电脑。** 选择 **通过邀请加入**，粘贴邀请并点击 **连接**。请仅向你信任的设备发送邀请。
3. **排列屏幕。** 在第一台电脑上打开 **概览 → 调整布局**，按桌上显示器的实际位置拖动设备，然后点击 **保存布局**。

把鼠标移过相邻屏幕的边缘即可切换电脑。按 <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Esc</kbd> 随时返回本机。

**从 Go 版升级**时，请先退出当前电脑上的旧应用。Rust 版会沿用 v2 配置，保留配对、屏幕位置和音频设置。你可以逐台升级。

## 新版工作区

**概览**集中显示设备位置、在线状态、平均往返延迟和实时传输速率。缩小窗口后，侧边栏自动收起为图标，设备布局和共享功能入口仍在同一屏内。如果屏幕位置由第一台电脑管理，点击 **查看布局** 即可看到连接时收到的排列方式。

| 入口 | 用法 |
| --- | --- |
| **设备** | 选择一台已连接的电脑，查看它的窗口，或向它共享本机画面。 |
| **声音与麦克风** | 发送系统声音，单独设置麦克风的传输方向，并为每台设备调整音量。 |
| **键鼠与剪贴板** | 分别开关键鼠共享和文本剪贴板同步。 |
| **设置** | 设置登录后自动共享，选择简体中文、英文或跟随系统语言。 |

关闭窗口后，共享可在后台继续运行。点击 macOS 菜单栏或系统托盘中的 SuperFlow 图标即可重新打开。

### Linux 与 Wayland

在 Wayland 桌面上，SuperFlow 会优先通过 **XWayland** 显示工作区，修复从托盘恢复窗口时出现的黑屏。没有 XWayland 时，窗口会最小化，可从系统的窗口概览中恢复。

这两种情况下，键鼠共享都继续使用 **evdev** 和 **uinput**。需要允许访问选定的输入设备和 `/dev/uinput`。详见 [Linux 配置指南](rust/README.md#run-on-linux)。

## 共享窗口与桌面

在 **设备** 页找到目标电脑，点击 **远端窗口**。选择 **窗口** 只打开一个应用窗口，选择 **桌面** 则查看整个显示器。勾选 **允许操作** 后，即可用本机键鼠控制远端。共享单个窗口时，还可以让源窗口匹配本机查看器的尺寸。

SuperFlow 通过现有的加密连接传输 H.264 视频。macOS 和 Linux X11 可以共享窗口与桌面，Windows 可以接收、查看和操作共享画面。XWayland 兼容仅针对工作区窗口，目前还不支持采集原生 Wayland 桌面。

macOS 共享画面需要开启 **屏幕与系统音频录制** 权限，共享键鼠需要开启 **辅助功能** 和 **输入监控** 权限。

## 从源码构建

安装 Rust 和[对应平台的依赖](rust/README.md)后，在仓库根目录运行以下命令。

```sh
cargo build --locked --release --features desktop --bin superflow-rust --manifest-path rust/Cargo.toml
rust/target/release/superflow-rust ui
```

[Rust 开发指南](rust/README.md) · [Go 开发指南](docs/GO.md) · [反馈问题](https://github.com/xavier-chen/superflow/issues/new) · [开源致谢](ACKNOWLEDGMENTS.md#开源致谢)
