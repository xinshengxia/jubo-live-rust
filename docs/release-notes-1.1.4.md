# 看直播 Rust 1.1.4

修复 mpv 外置弹幕在调整窗口大小或退出全屏后可能盖黑视频的问题。逐条合成现在会重建透明背景，保留原有的滚动弹幕和醒目留言。

逐条合成失败时会在同一窗口回退到位图绘制。位图窗口意外丢失分层样式时，播放器会恢复该样式并重新提交完整画面。

本版提供 Windows x64 精简包，沿用已配置的 mpv 或 PotPlayer。

[发布页与附件](https://github.com/xinshengxia/jubo-live-rust/releases/tag/v1.1.4)
