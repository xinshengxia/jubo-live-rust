# 第三方来源与许可

本项目是 live-hub 的独立 Rust 重构工程。保留原工程的 LICENSE 原文；本次重构不另行作出整套代码的许可变更或授权声明。Cargo package 设置为不可发布。

## 可选播放器外观

- **ModernZ v0.3.3** 由 Samillion 和贡献者维护，继承 mpv OSC、ModernX 等项目的工作。随包提供 LGPL-2.1 Lua 源码、语言文件和专用图标字体。字体包含 Google Material Symbols（Apache-2.0）与 Microsoft Fluent System Icons（MIT）图形。署名、许可原文与上游说明位于 `licenses/player-styles/ModernZ/`。[ModernZ](https://github.com/Samillion/ModernZ)
- **thumbfast** 基于 po5/thumbfast，随包提供 MPL-2.0 修改版 Lua 源码。修改包括网络取帧、会话磁盘缓存、重试和按本次选用的播放器启动取帧进程。许可见 `licenses/player-styles/thumbfast/MPL-2.0.txt`，可修改的源码位于 `assets/player-styles/mpv/scripts/thumbfast.lua`。[thumbfast](https://github.com/po5/thumbfast)
- **Fluent Glass** 生成器、Glass Orbit 图案与原创素材使用 MIT 许可，定制版调整了橙色进度条、黑色底栏、标题栏与本机准备流程。Lucide 0.468.0 图标使用 ISC 许可，源自 Feather 的部分保留 Cole Bemis 署名，完整 MIT 原文见 [Feather 许可证](licenses/player-styles/Feather-MIT.txt)。原创素材、预渲染资源与许可位于 `assets/player-styles/fluent-glass/`。应用离线读取已安装的 PotPlayer 默认资源并准备独立运行副本，无需安装 Python。[Fluent Glass](https://github.com/Elysia4319/potplayer-fluent-glass) · [Lucide](https://lucide.dev/license)

固定来源版本与内容哈希记录在 `licenses/SOURCES.json` 的 `player_styles` 字段中。

## Rust 运行依赖

使用 Cargo.lock 锁定版本与 registry 校验值。构建前核对上游声明，构建交付时由 scripts/Export-Licenses.ps1 从实际 Cargo 依赖图收集原始许可文件；收集目录与机器路径分离，公开清单只写 crate 名、版本、来源、commit（如有）、原相对路径与 SHA-256。尚未完成许可收集验收的构建不得视为可对外发布包。

主要直接依赖为 anyhow、base64、Jiff、clap、eframe/egui、flate2、fs2、image、md5、qrcode、reqwest、serde、serde_json、tempfile、tungstenite、unicode-segmentation（GUI 弹幕与 SC 的字素边界，MIT 或 Apache-2.0）、url、uuid，以及 Windows 目标下的 windows-sys。具体采用版本及完整传递依赖以 Cargo.lock 和收集清单为准，不以本文的概括替代其原文。

Windows 输入法适配基于 [egui-winit 0.34.3](https://github.com/emilk/egui/blob/0.34.3/crates/egui-winit/src/lib.rs)。本地适配在窗口失焦时清除输入法按键状态。该目录附上游 MIT 与 Apache-2.0 许可原文。

Windows 无障碍树由 egui-winit 和 [AccessKit](https://github.com/AccessKit/accesskit) 提供。AccessKit 的 crate 版本、许可证声明、上游许可原文及固定来源记录在 `Cargo.lock`、`licenses/upstream/SOURCES.json` 及构建生成的 `licenses/rust/SOURCES.json`。

## 平台协议与算法

- **Streamlink**：虎牙 anti-code / 斗鱼取流签名流程参考及适配。上游为 [streamlink/streamlink](https://github.com/streamlink/streamlink)，核对快照 `0045aae912972122b8a9c81cc4a0056d93b986c2`，BSD-2-Clause；版权 Christopher Rosell 与 Streamlink Team。见 licenses/streamlink-LICENSE.txt，适配范围为 src/platforms.rs。未携带 Python 运行时或 Streamlink 程序。
- **blivedm**：B站弹幕协议与消息模型参考，未引入 Python 程序或绘图引擎。上游 [xfgryujk/blivedm](https://github.com/xfgryujk/blivedm)，原工程核对快照 `3bf17fe862b8c2fc6bc04c81c3f0c5db95de93d6`；MIT，Copyright (c) 2018 xfgryujk。原文见 licenses/blivedm-LICENSE.txt，使用范围为原生协议客户端及相关测试。
- **抖音弹幕签名与协议**：纯算法 `frontierSign`/`X-Bogus` 签名、PushFrame、protobuf 字段布局与 WebSocket 生命周期
  由本仓库旧 C# 实现迁移；其中 DouyinSign 适配自 **今晚打打** 的上游实现（MIT，Copyright (c) 2025 今晚打打），
  许可原文见 `licenses/douyinLive-LICENSE.txt`。真实平台联调未包含在离线测试中。
- **抖音富事件协议定义**：抖音直播间 WebcastGiftMessage / WebcastMemberMessage / WebcastLikeMessage
  的 protobuf 字段布局（message、字段名、编号、类型）与事件路由语义参考两个独立维护的 MIT 公开实现；
  只采用协议定义与字段语义，未复制上游源码、未引入其运行时或第三方签名服务：
  - [lulajax/DouyinLiveJava](https://github.com/lulajax/DouyinLiveJava)，MIT，Copyright (c) 2026
    DouyinLiveJava contributors，核对快照 `b812242787ae9b5f4bbbf4e2239e4eec43318119`；依据
    `client/src/main/proto/douyin.proto`（SHA-256 `3ecf4474c9608aa048bc438a039d0210d7a9292bc5c936df5de280178cb2f1c0`）
    与 `client/src/main/java/com/douyinlive/mapper/MessageRouter.java`；许可原文见
    `licenses/DouyinLiveJava-LICENSE.txt`。
  - [jwwsjlm/douyinlive-proto](https://github.com/jwwsjlm/douyinlive-proto)，MIT，Copyright (c) 2026 jwwsjlm，
    核对快照 `0d661be57c8f80947054b2ef0cd1ac2fdce3cc4b`；依据 `protobuf/new_douyin.proto`
    （SHA-256 `d00e9d8dd59df4fc8925172d2a9d5fa9a129a96ee567bdff2e4a9e74deefa2ef`）；许可原文见
    `licenses/douyinlive-proto-LICENSE.txt`。两来源在实现使用的字段编号上逐项一致；本轮只用合成
    protobuf 向量验证，未做真实平台联调，不能据此声称富事件已在真实房间验收。
- **弹幕富媒体与 mpv 脚本移植**：表情代码字典、图片表情头尺寸校验、emoji 清单解析/分段、SC/勋章/等级等消息字段
  移植自本仓库旧 C# 实现（同一作者，同一 GPL-3.0 项目家族）；其中 emoji 区段为 Unicode 标准数据。彩色表情使用 [Noto Color Emoji 2.057](https://github.com/googlefonts/noto-emoji/tree/99701e07d3d1fe1bdbcdb14964547f0fd592966f/2D/fonts) 的字形，Copyright 2022 Google Inc.。包内分发渲染后的图集与码点映射。字体适用 SIL Open Font License 1.1，原文见 `licenses/NotoColorEmoji-LICENSE.txt`。字体、图集、清单和许可的摘要见 `licenses/SOURCES.json` 中的 `emojiAtlas`。可通过 `LIVE_HUB_EMOJI_SHEET` 指定本地图集，透明格回到普通文字渲染。assets/lua/live-title.lua、assets/lua/live-resync.lua
  同样移植自旧 C# 工程 lua/ 目录，随预览包分发并只在 mpv 播放路径加载。
- **虎牙弹幕协议**：Tars/JCE 子集、匿名 WebSocket 订阅与心跳、聊天字段解析按本仓库旧 C# 实现的实测记录编写，
  并用公开协议研究参考交叉核对（hwenjie/huya_danmu、BacooTang/huya-danmu、biliup-start/VideoPlayer）。
  仅参考消息号与收发路径，未复制第三方代码，故不附额外许可原文。Tars 为腾讯协议格式（Tencent/Tars，BSD-3-Clause），
  本工程只实现观察到的线上子集。
- **虎牙、斗鱼表情映射**：虎牙默认 39 项及已知补充/覆盖项、斗鱼默认 250 项由旧 C# 同项目实现迁移；名称与 CDN URL 来源于各平台官方网页。源码仅保留映射，平台图片在运行时按需加载，不随包捆绑或另行授权。
- FLV framing 和时间线处理按媒体格式实现，使用合成测试夹具，不复制真实直播内容。

## 许可收集与发布边界

`licenses/rust/SOURCES.json` 由 `scripts/Export-Licenses.ps1` 按 Cargo.lock 的实际依赖图生成并记录哈希；
其中 13 个 crate 的上游发布包不自带许可原文，对应原文与固定 revision 快照记录在
`licenses/upstream/SOURCES.json`（仅许可文本，未引入第三方代码）。构建/打包对外发布前仍必须：
核对 Cargo.lock 未变、重新生成清单、检查最终包内容和本文件，不能仅凭本仓库已有清单视为已通过发布验收。

2026-10-29 的许可审计（隔离工具链实际运行 `scripts/Export-Licenses.ps1`）：Cargo.lock 解析出的
207 个实际依赖均已收集到许可原文，缺失 0；`licenses/rust/SOURCES.json` 与重新导出的清单逐文件哈希一致；
13 个上游快照 crate 的 9 个许可文件哈希、字体与 3 个平台算法许可原文哈希均与清单一致。
预览包清单与内容规则由 `scripts/Test-Preview.ps1` 校验（含确定性排序、路径越界、链接与凭据文件名）。

## 字体

0.2.0新增二维码生成和PNG/JPEG/WebP解码依赖；2026-10-30重新从实际Cargo依赖图收集209个依赖，缺失许可原文0。具体逐文件哈希保存在`licenses/rust/SOURCES.json`。图片内容仅运行时按允许的平台CDN加载，不捆绑或重新授权平台头像、表情和直播内容。

本软件使用 **HarmonyOS Sans Fonts**，Copyright 2021 Huawei Device Co., Ltd.。随程序嵌入未修改的 HarmonyOS Sans SC Regular，许可原文见 assets/fonts/LICENSE.txt。字体不得独立再分发或修改；该许可声明不扩大到其他第三方素材。

## 外部程序

用户可自行提供 mpv、PotPlayer 和 yt-dlp，或主动从 [shinchiro](https://github.com/shinchiro/mpv-winbuild-cmake/releases) 下载单独运行的 [mpv](https://github.com/mpv-player/mpv/blob/afd386480c27e8556e9fdef503a9ca82ab754d4f/Copyright)。本工程的源码及预览构建不打包这些程序，使用时各自适用原许可。尤其不能将支持 PotPlayer 误认为获得其再分发权。新工程也不携带原应用的凭据、配置、收藏、历史或浏览器 profile。

## mpv 统计与呈现反馈

`assets/player-styles/mpv/scripts/stats.lua` 在运行时加载所选播放器内置的统计页。可选的 Windows 计时适配参考 mpv/MPlayer/mplayer2 作者和贡献者维护的 [mpv 源码](https://github.com/mpv-player/mpv/tree/afd386480c27e8556e9fdef503a9ca82ab754d4f) 中的帧记录、Lua 上下文与 D3D11 输出布局，以及 Microsoft DXGI 的帧统计接口。适配脚本没有复制 mpv 内置统计页源码。上游声明及 GPL、LGPL 原文见 `licenses/mpv-Copyright.txt`、`licenses/mpv-LICENSE.GPL.txt` 与 `licenses/mpv-LICENSE.LGPL.txt`。

## 直播协议资料

[PureLive](https://github.com/wzgrx/PureLive/tree/9406589397c9a2983f0582b0cfcb4a293f252fdb)（wzgrx 与项目贡献者，AGPL-3.0）作为 B 站游客 HLS 清单和抖音公开直播分区的协议查证来源。聚播在 `src/platforms/bilibili.rs`、`src/platforms/douyin_directory.rs` 中独立处理平台响应。未移植或分发该项目代码、资源或其依赖。平台内容归各自权利人所有。
