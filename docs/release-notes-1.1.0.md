# 看直播 Rust 1.1.0

## 醒目留言点击修复

- 播放时点击 SC 卡片正文可以在完整卡片、单行和角标之间切换。点击右上角的 × 只关闭该条留言。
- 修复 Windows 对透明覆盖层的鼠标命中，以及播放器窗口移动后点击坐标偏移的问题。卡片之外的区域继续由播放器接收鼠标操作。

Windows x64 精简版使用已有的 mpv 或 PotPlayer。应用内离线更新使用本页的 `win-x64-lite.zip` 和 `channel.json`。

使用外部播放器时，推荐 shinchiro 最新成功构建的普通 Windows x64 版。打开[作者的构建列表](https://github.com/shinchiro/mpv-winbuild-cmake/actions/workflows/mpv_clang.yml)，选择最近一次普通 x64 作业成功的运行，登录 GitHub 后在 Artifacts 下载 `mpv-x86_64`。[11 月 25 日已核验的构建](https://github.com/shinchiro/mpv-winbuild-cmake/actions/runs/45514553107)对应上游提交 `d32c910be6`，含 Windows 全屏切换修正。

[发布页与附件](https://github.com/xinshengxia/jubo-live-rust/releases/tag/v1.1.0)
