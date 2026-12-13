# 看直播 Rust 1.0.13

## 播放器外观

打开「播放器与画质 → 播放外观」。mpv 和 PotPlayer 分别保存选择，默认沿用各自的原设置，下次打开播放器时生效。

- mpv 可选 ModernZ 中文控制栏、橙色进度条和 thumbfast 会话缩略图。已采样的小图可在直播缓冲滑过后继续预览，换片或正常退出时清理。
- PotPlayer 可选 Fluent Glass 橙色皮肤。生成器用本机安装的 64 位 PotPlayer 默认皮肤准备独立副本。首次生成需要 64 位 Python 3.10+ 和网络，已安装匹配皮肤时可以离线复用。
- 外观资源、生成器源码、第三方声明和许可证随包提供。[使用说明](https://github.com/xinshengxia/jubo-live-rust/blob/v1.0.13/docs/player-styles.md) · [第三方来源与许可](https://github.com/xinshengxia/jubo-live-rust/blob/v1.0.13/THIRD_PARTY_NOTICES.md)

Windows x64 用户下载 `jubo-live-rust-1.0.13-win-x64-lite.zip`，完整解压后运行 `live-hub-rust.exe`。播放器和 yt-dlp 需单独配置。发布页另附源码 ZIP，两份 ZIP 均提供 SHA-256 校验文件。

[发布页与附件](https://github.com/xinshengxia/jubo-live-rust/releases/tag/v1.0.13)
