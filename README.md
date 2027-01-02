<div align="center">

# 聚播（Jubo Live） · Rust 版

**在 Windows 上收藏 B站、虎牙、斗鱼和抖音的主播，用 mpv 或 PotPlayer 看直播和弹幕。**

[**下载 Rust 版 · Windows x64**](https://github.com/xinshengxia/jubo-live-rust/releases/latest)　 · 　[9 秒看操作](docs/tour.md)　 · 　[使用指南](docs/getting-started.md)　 · 　[反馈问题](https://github.com/xinshengxia/jubo-live-rust/issues)

</div>

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/showcase/light.png">
  <img src="docs/showcase/dark.png" width="100%" alt="聚播 Rust 版收藏首页。选中全部平台，可按直播状态、分组和特别关注筛选，右侧可重新打开最近播放的房间。">
</picture>

<sub>聚播 Rust 版实际界面 · 主播、房间、状态和历史均为演示数据 · [深色大图](docs/showcase/dark.png) · [浅色大图](docs/showcase/light.png)</sub>

## 选择下载包

聚播原名“看直播”。两版支持相同的四个平台，独立安装和更新。已有用户可以直接在原来的应用里点「检查更新」。

| 使用需求 | 下载入口 | 播放器 |
| --- | --- | --- |
| 解压就能看 | [C# 完整版](https://github.com/xinshengxia/jubo-live/releases/latest) · `win-x64-full.zip` | 自带 mpv |
| 使用 Rust 版 | [Rust 轻量版](https://github.com/xinshengxia/jubo-live-rust/releases/latest) · `win-x64-lite.zip` | 可选已有播放器或在应用内安装 mpv |
| 已有播放器，继续使用 C# | [C# 轻量版](https://github.com/xinshengxia/jubo-live/releases/latest) · `win-x64-lite.zip` | 同样可以在应用内安装 mpv |

## 第一次打开直播

1. 选 `win-x64-lite.zip`。源码包只用于构建。完整解压后运行 `live-hub-rust.exe`。为兼容原有快捷方式和更新流程，保留这个程序文件名。
2. 在「我的收藏」粘贴直播间链接，或选中平台输入房号，按回车。没有 mpv 时，点「下载并校验 mpv（约 35 MB）后继续」或「选择播放器并继续」。PotPlayer 需要自备。
3. 点「加入收藏」。用房间设置保存常用画质、播放器和弹幕偏好。下次双击或按回车使用房间偏好，未指定时默认用 mpv。按 Shift + 回车临时用 PotPlayer。

<details>
<summary>9 秒演示 · 只看在播、房间设置和最近播放</summary>

![从全部收藏筛选在播，查看房间设置，再切到最近播放](docs/showcase/tour.png)

演示取自 2.1.0。新版侧栏可在「界面与字体」调整正文，在「弹幕与 SC 设置」调整弹幕字体。

[逐步查看操作说明](docs/tour.md)

</details>

## 每天常用的操作

| 想做什么 | 操作 |
| --- | --- |
| 找正在直播的主播 | 在「全部」下点「只看在播」，也可叠加搜索、分组和特别关注。未确认的房间会在确认开播后出现。 |
| 同时看多场 | 在「观看会话 → 多看管理」保存 2 至 4 个房间。PotPlayer 可加入组合，批量控制限受聚播管理的 mpv。 |
| 找回上次的直播 | 在「最近播放」切换平台，选择房间。想换播放器或线路可在「观看会话」点「换个方式」。 |
| 调整弹幕 | 在「弹幕与 SC 设置」调整字号、速度、显示区域或重复合并，保存后生效。 |

## 更新、换电脑与反馈

- **原版升级无需导入导出。** 在原来的 Rust 版或 C# 版里点「检查更新」，就能保留安装位置和个人资料。
- **换电脑或在两版间切换时**，可选「导出收藏 → 保存迁移文件」。两边都是 2.1 或更高版本时，可带走分组、开播提醒和播放偏好。导入前可预览，历史默认不导入。两版各自保存数据。
- 仅从正式发布页下载。可用 `Get-FileHash -Algorithm SHA256 .\下载包.zip` 核对同名 `.sha256` 文件，替换为实际文件名。应用内更新还会校验发布者签名通告。当前启动器未附 Windows Authenticode 签名。
- 反馈播放问题时，在「观看会话」选择房间，再点「反馈摘要」。请先核对文字，勿贴登录凭据、私人截图、原始日志或完整的直播地址。

[当前版本说明](https://github.com/xinshengxia/jubo-live-rust/releases/latest) · [历次发布说明](https://github.com/xinshengxia/jubo-live-rust/blob/main/docs/releases.md) · [功能对照](docs/editions.md)

<details>
<summary>命令行更新与播放器管理</summary>

## 命令行更新

在解压后的程序目录打开 PowerShell，按需执行下面任意一条。更新聚播前，请先退出其他实例。

```powershell
# 显示本机聚播版本
.\live-hub-rust.exe --version | Out-Host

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

</details>

## 开发与验证

[性能基准和原始样本](https://github.com/xinshengxia/jubo-live-rust/blob/main/bench/README.md) · [自动化检查](https://github.com/xinshengxia/jubo-live-rust/actions) · [许可证](LICENSE) · [第三方声明](THIRD_PARTY_NOTICES.md)

[登录与验证](docs/login.md) · [中转与播放](docs/relay-playback.md) · [验证记录](docs/validation.md) · [架构](docs/architecture.md)

项目跟随 Rust 最新稳定版。Windows 使用 x64 GNU 工具链。在仓库根目录运行 `rustup toolchain install stable-x86_64-pc-windows-gnu --profile minimal --component clippy --component rustfmt` 安装或更新，再用 `scripts/Build.ps1 -Release` 构建、`scripts/Test.ps1` 执行离线测试。
