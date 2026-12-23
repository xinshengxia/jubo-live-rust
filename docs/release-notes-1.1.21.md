# 看直播 Rust 1.1.21

## 恢复醒目留言

按 F10 隐藏 SC 后，留言继续计时。再按 F10 时，仍然有效的卡片立即显示。在 B 站直播间，聚播还会后台查询当前置顶的留言，按剩余时间补回漏收的卡片。查询失败不影响已收到的留言。

## mpv 统计页

使用 mpv 时，如果起播或还原窗口后暂时缺少 Presentation 读数，统计页会在四秒内短暂重试。播放器提供真实反馈后自动刷新。无反馈时保持空缺，播放速度和同步设置不变。

## 下载和更新

已安装的用户可在聚播里点「检查更新」。首次使用请下载 win-x64-lite.zip，完整解压后运行。缺少 mpv 时可在应用内安装。source.zip 为源码。

[使用说明](https://github.com/xinshengxia/jubo-live-rust/blob/v1.1.21/docs/getting-started.md) · [历次版本](https://github.com/xinshengxia/jubo-live-rust/blob/main/docs/releases.md)
