<div align="center">

# 看直播 · Rust 版

**跨平台收藏主播，用 mpv 或 PotPlayer 看直播和弹幕。**

B站　·　虎牙　·　斗鱼　·　抖音

[**下载 Windows x64 版**](https://github.com/xinshengxia/jubo-live-rust/releases/latest)　 · 　[9 秒看操作](docs/tour.md)　 · 　[使用指南](docs/getting-started.md)　 · 　[反馈问题](https://github.com/xinshengxia/jubo-live-rust/issues)

</div>

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/showcase/light.png">
  <img src="docs/showcase/dark.png" width="100%" alt="收藏工作台，左侧按开播状态展示主播，右侧可从最近播放返回房间">
</picture>

<sub>应用实际界面。主播、房间、状态和历史均为演示数据。 [深色大图](docs/showcase/dark.png) · [浅色大图](docs/showcase/light.png)</sub>

## 第一次看直播

1. 下载以 **win-x64-lite.zip** 结尾的文件，完整解压，运行 `live-hub-rust.exe`。Rust 版不自带播放器。
2. 在 **我的收藏** 粘贴直播间链接，按回车打开。默认使用 mpv，也可选择 **用 PotPlayer 打开** 或为已收藏的房间指定播放器。
3. 没有 mpv 时，点 **下载并校验 mpv**，也可以点 **选择播放器并继续**，选中已有程序或快捷方式。

在主界面左下角点 **更新 mpv**，首次使用也能一键安装。应用从 [shinchiro 正式发布页](https://github.com/shinchiro/mpv-winbuild-cmake/releases) 查找近期可用的普通 Windows x64 构建（约 35 MB），跳过仅有其他架构或编译日志的版本，核对大小和 SHA-256，检测 OpenAL 后切换播放器。取消或失败时保留原设置。

推荐 [20261210](https://github.com/shinchiro/mpv-winbuild-cmake/releases/tag/20261210) 或后续正式版。GitHub 接口限流时使用内置的 20261210 信息。可在「播放器与画质」手动选回已有的 mpv.exe。

遇到平台验证提示时再登录。PotPlayer 需要自备。

全屏按 **i** 查看 mpv 统计。**Ctrl+i** 可切换[实验性完整全屏计时](docs/tool-setup.md#mpv-全屏计时)，仅适用于说明中列出的特定构建。

## 命令行更新

从 **1.1.17** 起，在解压后的程序目录打开 PowerShell，按需执行下面任意一条。更新聚播前，请先退出其他实例。

```powershell
# 只检查聚播版本，显示 current 和 latest
.\live-hub-rust.exe --check-update | Out-Host

# 更新聚播，沿用当前安装类型并在安装后重启
.\live-hub-rust.exe --update | Out-Host

# 只安装或更新 mpv，与主界面「更新 mpv」按钮相同
.\live-hub-rust.exe --update-mpv | Out-Host
```

运行后输入 `$LASTEXITCODE` 查看结果。非零表示命令失败。返回 0 时，按所用命令判断进度。

- **聚播**　`current` 是当前版本，`latest` 是签名通告中的版本。发现新版时，`--update` 校验安装包后退出，由安装器继续替换和重启。可查看输出中的状态文件，或在重启后再次检查版本。
- **mpv**　显示 `mpv=` 开头的路径，表示 OpenAL 检测通过，应用已保存播放器路径。两版聚播可以共用下载文件，各自保存选择。

## 三个常用操作

| 想做什么 | 在哪里操作 |
| --- | --- |
| 浏览收藏 | 在「我的收藏」顶部点「全部」「B站」「虎牙」「斗鱼」或「抖音」。默认选中「全部」。切换时保留搜索词、分组、「只看在播」和「特别关注」。 |
| 打开房间 | 只输房号时先选平台。选「全部」时沿用最近的平台，初始为 B站。完整链接和带前缀的房号按实际来源打开。右键卡片设置偏好，双击或按 `Enter` 按偏好打开，按 `Shift + Enter` 用 PotPlayer。 |
| 找回上次的直播间 | 点 **最近播放**，切换平台，从记录右侧选择播放器。 |
| 看清画面又保留弹幕 | 在 **弹幕与 SC 设置** 调小字号、限制显示区域或合并重复弹幕，调整后记得保存。 |

<details>
<summary>展开界面演示 · 收藏 → 最近播放 → 弹幕设置</summary>

![每三秒切换一个实际界面的操作演示](docs/showcase/tour.png)

[逐步查看操作说明](docs/tour.md)

</details>

## 播放器与数据

- 已有播放器可以沿用原来的设置。[手动配置说明](docs/tool-setup.md) · [播放器外观](docs/player-styles.md)
- 收藏和历史保存在本机。两个版本的数据独立，换版本前请备份并主动导出收藏。
- 只从本仓库发布页下载。反馈时请附版本、平台和错误提示，勿附登录凭据、个人数据或带签名的直播地址。

[当前版本说明](https://github.com/xinshengxia/jubo-live-rust/releases/latest) · [历次发布说明](https://github.com/xinshengxia/jubo-live-rust/blob/main/docs/releases.md)

## 开发与验证

[性能基准和原始样本](bench/README.md) · [自动化检查](https://github.com/xinshengxia/jubo-live-rust/actions) · [许可证](LICENSE) · [第三方声明](THIRD_PARTY_NOTICES.md)

[登录与验证](docs/login.md) · [中转与播放](docs/relay-playback.md) · [验证记录](docs/validation.md) · [架构](docs/architecture.md)

项目跟随 Rust 最新稳定版。Windows 使用 x64 GNU 工具链。在仓库根目录运行 `rustup toolchain install stable-x86_64-pc-windows-gnu --profile minimal --component clippy --component rustfmt` 安装或更新，再用 `scripts/Build.ps1 -Release` 构建、`scripts/Test.ps1` 执行离线测试。
