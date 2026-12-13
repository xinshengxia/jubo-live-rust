# 工具配置与获取

## mpv

在主界面左下角点 **更新 mpv**，首次使用也能一键安装。应用从 [shinchiro 正式发布页](https://github.com/shinchiro/mpv-winbuild-cmake/releases/latest) 获取普通 Windows x64 构建（约 35 MB），核对大小和 SHA-256，检测 OpenAL 后切换播放器。取消或失败时保留原设置。

推荐 [20261210](https://github.com/shinchiro/mpv-winbuild-cmake/releases/tag/20261210) 或后续正式版。GitHub 接口限流时使用内置的 20261210 信息。可在「播放器与画质」手动选回已有的 mpv.exe。

自动下载使用系统 tar.exe 提取 mpv.exe，文件按版本存放在 `%LOCALAPPDATA%/JuboLive/Players`。手动安装时下载 `mpv-x86_64-20261210-git-afd386480c.7z`，解压后选择 mpv.exe。

在程序目录中运行 `live-hub-rust.exe --check-update` 检查聚播版本，运行 `live-hub-rust.exe --update` 更新聚播，运行 `live-hub-rust.exe --update-mpv` 只安装或更新 mpv。

聚播更新沿用签名通告和原安装类型。请先退出其他实例。命令返回 0 表示无需更新或已校验安装包并交给安装器，安装器随后替换程序、重启并检查启动结果。可重定向标准输出查看版本和交接记录。mpv 更新等到检测和路径保存完成才返回 0。

## PotPlayer

[官方入口](https://potplayer.daum.net/)。选择 `PotPlayerMini64.exe` / `PotPlayerMini.exe` 或直接指向它的快捷方式。PotPlayer 不走 mpv 的 OpenAL 检查，程序身份检查不等于实际起播或长时同步已通过。

## yt-dlp

官方 GitHub 项目：**[yt-dlp/yt-dlp](https://github.com/yt-dlp/yt-dlp)** · [官方 Releases](https://github.com/yt-dlp/yt-dlp/releases)。

源码调用链：`platforms::resolve_with_hints` 中，只有 B站原生解析出现 Transport / InvalidResponse / ReplayUnavailable 等部分失败且已配置工具时才调用 yt-dlp。虎牙、斗鱼、抖音直接使用各自适配器，搜索及弹幕也不以 yt-dlp 为前置条件。

已有程序：选择 `yt-dlp.exe` / 快捷方式，或粘贴路径后检测并保存。自动发现检查程序目录、包内 bin、PATH、常见安装目录，包括每用户 `Programs/mpv` 和 `Programs/yt-dlp`，不递归扫描磁盘。

没有时：“下载并配置”会先显示组件、用途、版本、约 23.6 MB 大小及来源，用户触发后下载。受维护清单固定 Windows x64 **2026.10.26**，来源 [yt-dlp 官方 Release](https://github.com/yt-dlp/yt-dlp/releases/tag/2026.10.26)，官方资产大小 23,575,744 字节，SHA-256 `f5389d3698ecde4ef06f4e6b1ce0294fe9ac1396228c8990b8d3416d6d177a7d`。

仅允许官方 HTTPS 分发跳转，完整校验后才启用。后台进度、取消和重试入口保留；临时文件不作为安装成功，失败不替换旧版本。保存到本应用数据目录的 tools 子目录，不改系统 PATH、不要求管理员、不安装 Deno/FFmpeg。固定清单需要应用后续维护；它不声称永远最新。

程序或快捷方式导入统一走检测流程。脚本、网页 `.url`、安装器包装和特殊商店入口不支持。快捷方式参数与工作目录不继承；程序实际位置会回显，版本探测通过也不表示全平台解析测试通过。
