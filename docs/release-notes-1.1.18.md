# 看直播 Rust 1.1.18

## 播放恢复与多开

- 观看会话新增播放异常提示。确认画面停住时可单独重开这一场，保留原播放器、画质、缓冲和弹幕选项。主动暂停时可选择保持暂停。
- mpv 播放过程中若长时间读不到进度，会尝试刷新当前直播。暂停、拖动或切换其他媒体时不会因此刷新。
- PotPlayer 根据实际时移总长与位置变化识别滚动窗口，显示距可寻址窗口尾部的时间。
- 收藏页的「画质增强」新增「多开省资源」，可用较简单的缩放降低渲染负担，仅本次运行有效。
- 诊断页可查看播放异常和恢复耗时，观看会话显示中转视频输入与播放器写入情况。

## 下载和更新

已有版本可用应用内「检查更新」。首次使用请下载 win-x64-lite.zip 并完整解压，缺少 mpv 时可在应用内安装。source.zip 是源码。

[使用说明](https://github.com/xinshengxia/jubo-live-rust/blob/v1.1.18/docs/getting-started.md) · [历次版本](https://github.com/xinshengxia/jubo-live-rust/blob/main/docs/releases.md)
