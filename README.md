# 看直播 · Rust 版

用 mpv 或 PotPlayer 看 **B站、虎牙、斗鱼、抖音**。跨平台收藏主播，在播放器上看弹幕、醒目留言和直播事件。

[下载 Windows x64 版](https://github.com/xinshengxia/jubo-live-rust/releases/latest) · [使用指南](docs/getting-started.md) · [反馈问题](https://github.com/xinshengxia/jubo-live-rust/issues)

<img src="docs/images/workbench.png" width="760" alt="看直播工作台，演示数据为空">

## 打开第一个直播间

1. 下载文件名以 **win-x64-lite.zip** 结尾的压缩包，完整解压后运行 **live-hub-rust.exe**。
2. 粘贴直播间链接，点击用 **mpv** 播放。
3. 还没有播放器时，点击 **下载并校验 mpv**。完成后会继续打开刚才的房间。已有播放器也可以直接选择程序或快捷方式。

下载需要连接 GitHub，约 83 MB。只提取播放器和许可说明。网络受限时可[手动配置](docs/tool-setup.md)，或选用已有的 PotPlayer。程序未做 Windows 代码签名，请从本仓库下载。

## 按你的习惯看直播

- **找主播**　搜索主播、收藏房间，从最近播放返回直播间。收藏和历史保存在本机。
- **看多场直播**　在观看会话里查看播放器状态和实时指标，按需调整画质和缓冲。
- **播放器外观**　可以沿用自己的配置，也可以选择[附带的外观](docs/player-styles.md)。
- **需要时再登录**　可先尝试公开直播间。遇到验证提示时到[账号与登录](docs/login.md)操作，登录不保证额外画质。凭据由 Windows DPAPI 加密。

## 更新和故障排查

在左下角检查更新，安装前会等待播放结束。手动升级请先备份数据，详见[数据目录和升级说明](docs/getting-started.md)。反馈时请附平台、版本和现象，勿提交登录信息或带签名的播放地址。

[播放与中转](docs/relay-playback.md) · [验证范围](docs/validation.md) · [架构](docs/architecture.md) · [许可证](LICENSE) · [第三方声明](THIRD_PARTY_NOTICES.md)

开发者可用 Rust Windows GNU 工具链运行 scripts/Build.ps1 -Release，离线回归入口为 scripts/Test.ps1。
