<p align="center">
  <img src="docs/assets/superflow-logo.svg" width="250" alt="SuperFlow">
</p>

<h1 align="center">跨电脑共享键盘、鼠标与声音</h1>

<p align="center">
  在 macOS、Windows 和 Linux 之间跨屏操作、复制文本，或把多台电脑的系统声音和麦克风接入同一个工作空间。
</p>

<p align="center">
  <strong><a href="#下载">下载</a></strong>
  &nbsp;·&nbsp; <a href="#快速开始">快速开始</a>
  &nbsp;·&nbsp; <a href="#屏幕共享">屏幕共享</a>
  &nbsp;·&nbsp; <a href="README.md" lang="en">English</a>
</p>

<p align="center">
  <img src="docs/assets/workspace.png" width="880" alt="SuperFlow 0.8.0-alpha 的工作空间，Mac mini 和 Linux 工作站并排，已开启键鼠与剪贴板共享">
</p>

## 下载

Go 桌面版可[从源码构建](#从源码构建)。下方已发布的安装包为 **0.7.0-alpha**。 [发行说明与校验值](https://github.com/xavier-chen/superflow/releases/tag/v0.7.0-alpha)

| 系统 | 下载 |
| --- | --- |
| macOS 14+ | [Apple Silicon](https://github.com/xavier-chen/superflow/releases/download/v0.7.0-alpha/SuperFlow-0.7.0-alpha-macos-arm64.zip) |
| Windows 10+ | [x64](https://github.com/xavier-chen/superflow/releases/download/v0.7.0-alpha/SuperFlow-0.7.0-alpha-windows-x64.zip) |
| Linux | [x64](https://github.com/xavier-chen/superflow/releases/download/v0.7.0-alpha/SuperFlow-0.7.0-alpha-linux-x64.tar.gz) · [ARM64](https://github.com/xavier-chen/superflow/releases/download/v0.7.0-alpha/SuperFlow-0.7.0-alpha-linux-arm64.tar.gz) |

截图展示的是 **0.8.0-alpha** 的工作空间。

## 快速开始

1. 在接着键鼠的电脑打开 SuperFlow，选择 **使用这台电脑的键盘和鼠标**，并复制连接邀请。
2. 在另一台电脑打开 SuperFlow，选择 **连接另一台电脑**，粘贴邀请。地址和初始屏幕布局会自动填写。
3. 打开 **屏幕布局**，按桌面上的实际位置排列设备。把鼠标移过相邻屏幕边缘即可切换，按 `Ctrl+Alt+Esc` 返回本机。

| 功能 | 用法 |
| --- | --- |
| **键盘与鼠标** | 跨屏移动鼠标，并在当前电脑上输入和操作。 |
| **系统声音** | 混合多台电脑的声音，并分别调整音量。 |
| **麦克风** | 根据需要单独启用和设置麦克风路由。 |
| **文本剪贴板** | 在已配对的设备之间复制和粘贴文本。 |
| **托盘与菜单栏** | 在后台管理共享。Mac 关闭窗口后，可从菜单栏图标打开。 |

在 **声音与麦克风** 中，从来源电脑共享系统声音，再在收听端播放。界面默认跟随系统，可在 **设置 → 界面语言** 切换简体中文或英文。

## 屏幕共享

在 Go 桌面版中，打开 **设备 → 远端窗口**，可以查看已配对电脑上的单个应用窗口。选择 **远端桌面** 可以查看整个显示器。查看器支持匹配本地窗口分辨率、按原始像素显示，以及按需操作键盘和鼠标。

macOS 14+ 和 Linux X11 可以分享窗口与显示器。Windows 可以接收已发起的共享。画面通过现有加密连接以 H.264 传输。直接配对的两台电脑都可以用自己的键鼠发起跨屏切换。 [屏幕共享设置](docs/GO.md#远程窗口与桌面)

## 从源码构建

安装 **Go 1.26 或更新版本**及对应系统的图形工具链，在仓库根目录运行下面的命令。

```sh
go run ./cmd/superflow-build --desktop
```

生成的桌面安装包位于 `dist/`。可用 `go test ./...` 运行 Go 测试，或用 `go run ./cmd/superflow-build --all` 构建无界面的核心程序。

[Rust 键鼠预览版](rust/README.md)支持 macOS 与 Linux X11 的键鼠共享，可以沿用现有配对和屏幕布局，与 Go 版互通。

<details>
<summary>系统要求</summary>

- **macOS** 构建需要 Xcode 命令行工具。键鼠共享需要辅助功能和输入监控权限，录制屏幕需要屏幕录制权限。采集本机系统声音或为其他应用提供远端麦克风时，需要虚拟音频设备。
- **Windows** 构建需要 MinGW。系统声音采集使用 WASAPI 回环。
- **Linux** 构建需要 C 编译器和 OpenGL/X11 开发库。桌面界面使用 X11 或 Xwayland。Wayland 键鼠共享仍处于实验阶段，可能需要 evdev 与 uinput 访问权限。

</details>

## 项目链接

[开发与配置指南](docs/GO.md) · [测试记录](docs/GO-TESTING.md) · [反馈问题](https://github.com/xavier-chen/superflow/issues/new) · [开源致谢](ACKNOWLEDGMENTS.md#开源致谢) · [品牌素材](docs/assets/)
