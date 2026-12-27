//! Native launcher UI. Network and persistence work run on worker threads.
//!
//! The launcher only reads files the user explicitly selects. It never scans
//! browser profiles, cookie databases, or the legacy application's directory.

use crate::auth::CookieVault;
use crate::core::{
    BufferMode, EmoteSizeMode, Enhancement, Favorite, HistoryEntry, OverlaySettings, PercentRect,
    Platform, PlaybackChange, PlaybackPreferences, Player, Quality, ScCorner, ScMode, Settings,
    Store, Target, TextBorderStyle,
};
use crate::{
    login, platforms, playback,
    sessions::{SessionManager, SessionPhase, SessionSnapshot},
};
use anyhow::{Context, Result, anyhow, ensure};
use eframe::egui::{
    self, Align, Color32, FontData, FontDefinitions, FontFamily, FontId, Layout, RichText,
    TextStyle,
};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

const ACCENT: Color32 = Color32::from_rgb(244, 137, 67);
const SIDEBAR: Color32 = Color32::from_rgb(20, 23, 31);
use crate::core::MAX_IMPORT_BYTES;
/// Hard cap for explicitly chosen credential text files, checked before parsing.
const MAX_CREDENTIAL_BYTES: u64 = 2 * 1024 * 1024;
mod accounts;
mod ai_panel;
pub mod badges;
pub mod data_page;
mod favorite_entry;
pub mod file_dialog;
mod multi;
pub mod observations;
mod room_options;
mod sessions_page;
pub mod theme;
mod tool_setup;
mod ui_shot;
mod updater;
mod verification_return;
pub use updater::update_from_cli;

pub fn update_mpv_from_cli(data: PathBuf) -> Result<()> {
    let mut store = Store::open(data)?;
    let path = tool_setup::install_mpv_for(
        &AtomicBool::new(false),
        &std::sync::atomic::AtomicU64::new(0),
        store.settings().mpv.as_deref(),
    )?;
    let report = tool_setup::probe(file_dialog::ToolKind::Mpv, &path)?;
    store.save_tool_paths([(crate::core::PlayerTool::Mpv, path.clone())])?;
    println!("mpv={} {report}", path.display());
    Ok(())
}

pub mod widgets;
mod window_frame;
mod work_queue;
mod workbench;
/// How often saved credentials are re-confirmed while the accounts page is
/// open. Network checks never run more often than this.
pub const AUTO_HEALTH_INTERVAL_SECS: u64 = 600;
/// Windows CREATE_NO_WINDOW: the overlay child must never open a console.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Original workbench design size: 1240x720 logical pixels.
pub const DESIGN_SIZE: [f32; 2] = [1240.0, 720.0];
/// Original workbench minimum size: 760x520 logical pixels.
pub const MIN_SIZE: [f32; 2] = [760.0, 520.0];

/// Launcher window title. Also the exact identity the Windows 11 corner install
/// uses to find the launcher's own HWND on its UI thread (see window_frame), so
/// a second launcher instance can never be mistaken for this one.
const WINDOW_TITLE: &str = "看直播 · Rust";

pub fn run(data_root: PathBuf) -> Result<()> {
    #[cfg(windows)]
    if updater::handoff_pending_recovery(&data_root)? {
        return Ok(());
    }
    crate::diag::init(data_root.join("logs"));
    let store = Store::open(data_root)?;
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(DESIGN_SIZE)
        .with_min_inner_size(MIN_SIZE)
        // The original C# workbench draws its own 34px chrome and traffic
        // lights, so the native title bar is removed; dragging, maximise and
        // close are handled by the custom shell. Windows 11 still rounds the
        // window corners through DWM (see window_frame::install).
        .with_decorations(false)
        .with_icon(app_icon());
    // Diagnostic-only seam used by the corner screenshot probe: create the real
    // window inactive and at a known position so the probe can photograph its
    // rounded corners without taking the user's foreground. A normal launch
    // never sets LIVE_HUB_WINDOW_PROBE and keeps the centered placement.
    let mut centered = true;
    if let Some(position) =
        window_frame::probe_placement(std::env::var("LIVE_HUB_WINDOW_PROBE").ok().as_deref())
    {
        viewport = viewport.with_position(position).with_active(false);
        centered = false;
    }
    let options = eframe::NativeOptions {
        viewport,
        // The default placement can put the window partly below the work area on
        // high-DPI displays; centering keeps the whole launcher visible on start.
        centered,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(move |context| {
            let mut launcher = Launcher::new(context, store);
            launcher.updater.enabled = true;
            Ok(Box::new(launcher))
        }),
    )
    .map_err(|error| anyhow!("无法打开应用窗口：{error}"))
}

/// One ui-shot capture request. The window is opened off-screen and inactive;
/// the renderer's own framebuffer is saved per page, so a diagnostic run never
/// steals the user's foreground window.
pub struct UiShotOptions {
    pub dir: PathBuf,
    pub pages: Vec<String>,
    pub width: f32,
    pub height: f32,
    pub settle_frames: u32,
    /// Optional forced theme for the capture: Some(true) = dark, Some(false) =
    /// light, None = the launcher default (dark).
    pub dark: Option<bool>,
}

pub fn run_ui_shot(data_root: PathBuf, options: UiShotOptions) -> Result<()> {
    let store = Store::open(data_root)?;
    let width = options.width.max(320.0);
    let height = options.height.max(240.0);
    let dark = options.dark;
    let driver = ui_shot::Driver::new(ui_shot::ShotOptions {
        dir: options.dir,
        pages: options.pages,
        width,
        height,
        settle_frames: options.settle_frames,
    });
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([width, height])
            .with_min_inner_size(MIN_SIZE)
            .with_decorations(false)
            .with_active(false)
            .with_position([-30000.0, -30000.0])
            .with_taskbar(false)
            .with_icon(app_icon()),
        centered: false,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "看直播 · Rust (ui-shot)",
        native,
        Box::new(move |context| {
            // from_context (not new) keeps badge networking off: a capture never
            // contacts a platform.
            let mut launcher = Launcher::from_context(&context.egui_ctx, store);
            // Diagnostic seam: pre-select the first favourite so the selected-card
            // state can be captured off-screen. Never used by a normal launch.
            if std::env::var_os("LIVE_HUB_UI_SHOT_SELECT").is_some()
                && let Some(entry) = launcher.snapshot.favorites.first().cloned()
            {
                launcher.favorite_selected = Some(0);
                launcher.platform = entry.target.platform;
                launcher.room_input = entry.target.room.clone();
            }
            // Diagnostic seam: inject synthetic live states so a screenshot shows
            // the room-state pill without any network request. The states cycle
            // live/offline/replay and are never used by a normal launch.
            if std::env::var_os("LIVE_HUB_UI_SHOT_FAKE_BADGES").is_some() {
                let states = [
                    crate::room_state::RoomState::Live,
                    crate::room_state::RoomState::Offline,
                    crate::room_state::RoomState::Replay,
                ];
                for (index, entry) in launcher.snapshot.favorites.iter().enumerate() {
                    let key = badges::room_key(&entry.target);
                    launcher.badge_times.insert(key.clone(), health_now());
                    launcher
                        .badges
                        .insert(key, badges::Badge::from_state(states[index % states.len()]));
                }
            }
            if std::env::var_os("LIVE_HUB_UI_SHOT_ROOM_SETTINGS").is_some()
                && let Some(entry) = launcher.snapshot.favorites.first().cloned()
            {
                launcher.open_room_settings(entry);
            }
            if std::env::var_os("LIVE_HUB_UI_SHOT_LIVE_ONLY").is_some() {
                launcher.favorite_view.live_only = true;
            }
            if let Some(dark) = dark {
                launcher.dark = dark;
                crate::gui::theme::apply(&context.egui_ctx, dark);
            }
            launcher.ui_shot = Some(driver);
            launcher.shot_mode = true;
            // Explicit diagnostic opt-in for real avatar/badge screenshots; a
            // normal capture stays fully offline.
            if std::env::var_os("LIVE_HUB_UI_SHOT_NETWORK").is_some() {
                launcher.badge_networking = true;
            }
            // Diagnostic opt-ins for lookup-page layout captures. They only exist in
            // the off-screen shot mode; a normal launch never reaches this code.
            if std::env::var_os("LIVE_HUB_UI_SHOT_LOOKUP_FAKE").is_some() {
                launcher.page = Page::Lookup;
                launcher.search_input = "花小龙".into();
                launcher.search_results = shot_lookup_candidates();
                launcher.search_caption =
                    "全部平台 · “花小龙” · 6 个候选 · B站 2 / 虎牙 1 / 斗鱼 1 / 抖音 2".into();
            }
            if std::env::var_os("LIVE_HUB_UI_SHOT_LOOKUP_PANEL").is_some() {
                launcher.page = Page::Lookup;
                launcher.ai_settings_open = true;
            }
            if std::env::var_os("LIVE_HUB_UI_SHOT_FAVORITES_HELP").is_some() {
                launcher.page = Page::Favorites;
                launcher.format_help_open = true;
            }
            if std::env::var_os("LIVE_HUB_UI_SHOT_FAVORITE_SELECTED").is_some()
                && !launcher.snapshot.favorites.is_empty()
            {
                launcher.page = Page::Favorites;
                launcher.favorite_selected = Some(0);
            }
            Ok(Box::new(launcher))
        }),
    )
    .map_err(|error| anyhow!("无法打开截图窗口：{error}"))
}

/// Synthetic candidates used only by the off-screen shot mode to capture the
/// lookup candidate-card layout (three lines, avatar placeholder, elision).
fn shot_lookup_candidates() -> Vec<platforms::LookupCandidate> {
    use platforms::LookupCandidate;
    let row =
        |platform, name: &str, room: &str, followers: u64, description: &str| LookupCandidate {
            name: name.to_owned(),
            room: room.to_owned(),
            platform,
            follower_count: Some(followers),
            description: description.to_owned(),
            account_id: (!room.is_empty()).then(|| room.to_owned()),
            ..LookupCandidate::default()
        };
    vec![
        row(
            Platform::Bili,
            "花小龙",
            "7777",
            12_345_678,
            "B站合成候选：明显更长的简介用于检查候选行第三行与省略号，不应压到下一行或溢出右边缘。",
        ),
        row(
            Platform::Bili,
            "花小龙的剪辑日常（粉丝向合成名）",
            "22839724",
            345_678,
            "B站合成候选：超长账号名与简介同时出现时的省略号行为。",
        ),
        row(
            Platform::Huya,
            "花小龙",
            "196645",
            4_567_890,
            "虎牙合成候选。",
        ),
        row(
            Platform::Douyu,
            "花小龙",
            "93589",
            987_654,
            "斗鱼合成候选。",
        ),
        row(
            Platform::Douyin,
            "花小龙",
            "",
            41_537_602,
            "抖音合成候选：仅有账号线索、房间待解析，第三行应显示身份与核验状态。",
        ),
        row(
            Platform::Douyin,
            "花小龙（合成账号）",
            "",
            12_345,
            "抖音合成候选：账号阶段行。",
        ),
    ]
}

/// Pages shown inside the launcher workbench.
///
/// The Rust preview's old "开始看直播" page is folded into the favourites
/// launch card, the old combined settings page is split into the original
/// "播放器与画质" and "弹幕与 SC 设置" pages, and the old "关于" page is folded
/// into the data/status page, so navigation keeps the original structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Favorites,
    Recent,
    Lookup,
    Sessions,
    Players,
    Danmaku,
    Accounts,
    Data,
    Updates,
}

impl Page {
    /// Main navigation followed by the fixed footer entry.
    pub const ALL: [Self; 9] = [
        Self::Favorites,
        Self::Recent,
        Self::Lookup,
        Self::Sessions,
        Self::Players,
        Self::Danmaku,
        Self::Accounts,
        Self::Data,
        Self::Updates,
    ];
    /// Index of the first "设置与账号" group entry in Self::ALL.
    const SETTINGS_GROUP: usize = 4;

    /// Stable key used by the ui-shot diagnostic and by tests.
    pub fn key(self) -> &'static str {
        match self {
            Self::Favorites => "favorites",
            Self::Recent => "recent",
            Self::Lookup => "lookup",
            Self::Sessions => "sessions",
            Self::Players => "players",
            Self::Danmaku => "danmaku",
            Self::Accounts => "accounts",
            Self::Updates => "updates",
            Self::Data => "data",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        let key = key.trim();
        Self::ALL.into_iter().find(|page| page.key() == key)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Favorites => "我的收藏",
            Self::Recent => "最近播放",
            Self::Lookup => "查找主播",
            Self::Sessions => "观看会话",
            Self::Players => "播放器与画质",
            Self::Danmaku => "弹幕与 SC 设置",
            Self::Accounts => "账号与登录",
            Self::Updates => "检查更新",
            Self::Data => "本地数据 / 平台状态",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Favorites => "在播放窗口按 Ctrl+R 刷新直播流（mpv / PotPlayer）。",
            Self::Recent => "选择熟悉的播放器，从最近的房间继续。",
            Self::Lookup => "查询、核验、收藏，找到喜欢的主播。",
            Self::Sessions => "查看正在观看的房间，按上次选项重新打开。",
            Self::Players => "选择程序路径，管理画质和播放偏好。",
            Self::Danmaku => "显示、过滤、SC 与更多覆盖层设置。",
            Self::Accounts => "四个平台的登录与 Cookie 状态，一处管理。",
            Self::Updates => "查看正式版并管理更新。",
            Self::Data => "浏览本地数据，查看解析、取流和弹幕运行状态。",
        }
    }

    /// Idle footer hint shown while no action has produced a status message.
    pub fn idle_hint(self) -> &'static str {
        match self {
            Self::Favorites => "在顶部选择「全部」或单个平台，再按分组、在播状态或关键词筛选。",
            Self::Recent => "选择一条记录，可用 mpv 或 PotPlayer 打开。",
            Self::Lookup => "输入昵称、房间链接或抖音号，回车查询。",
            Self::Sessions => "选择会话后可按原播放器和参数重新打开。",
            Self::Players => "两种播放器分别指定路径；画质增强仅对 mpv 生效。",
            Self::Danmaku => "编辑后保存，运行中的覆盖层会读取更新。",
            Self::Accounts => "登录与 Cookie 检测按平台独立管理。",
            Self::Updates => "安装更新会等待当前观看会话结束。",
            Self::Data => "只读查看本地数据；清理仅作用于缓存和日志。",
        }
    }
}

/// The transparent overlay now drives the shared danmaku receiver, which dispatches
/// to every platform transport; keep one gate here so a future platform change stays explicit.
pub fn overlay_platform_supported(platform: Platform) -> bool {
    Platform::ALL.contains(&platform)
}

/// Exact child arguments for the overlay subcommand:
/// overlay <platform:room> --player-pid <pid>
///
/// Pure on purpose: the command contract is unit-tested without launching any process.
pub fn overlay_arguments(target: &Target, player_pid: u32) -> Result<Vec<String>> {
    ensure!(player_pid != 0, "弹幕覆盖层需要有效播放器进程号");
    ensure!(
        overlay_platform_supported(target.platform),
        "{} 的弹幕覆盖层尚未接入",
        target.platform.label()
    );
    Ok(vec![
        "overlay".to_owned(),
        format!("{}:{}", target.platform, target.room),
        "--player-pid".to_owned(),
        player_pid.to_string(),
    ])
}

/// An automatically launched overlay must read this launcher's own saved
/// preferences and credential vault, including when a custom data root is used.
pub fn overlay_arguments_with_data_root(
    target: &Target,
    player_pid: u32,
    data_root: &Path,
) -> Result<Vec<OsString>> {
    ensure!(
        !data_root.as_os_str().is_empty(),
        "弹幕覆盖层需要明确的数据目录"
    );
    let mut arguments = vec![
        OsString::from("--data-dir"),
        data_root.as_os_str().to_owned(),
    ];
    arguments.extend(
        overlay_arguments(target, player_pid)?
            .into_iter()
            .map(OsString::from),
    );
    Ok(arguments)
}

/// Replace only the selected account after verification, never an unrelated
/// search result. The caller also rejects responses from an older search.
pub fn apply_verified_candidate(
    candidates: &mut [platforms::LookupCandidate],
    selected: &platforms::LookupCandidate,
    verified: platforms::LookupCandidate,
) -> Result<()> {
    ensure!(
        selected.platform == verified.platform,
        "核验结果平台与所选账号不一致"
    );
    let same_owner = selected
        .account_id
        .as_ref()
        .is_some_and(|id| Some(id) == verified.account_id.as_ref());
    let room_to_bili_owner = selected.platform == Platform::Bili
        && !selected.room.is_empty()
        && selected.profile_url.as_deref()
            == Some(&crate::search::room_input_url(
                Platform::Bili,
                &selected.room,
            ))
        && verified.account_id.as_deref().is_some_and(|id| {
            verified.profile_url.as_deref() == Some(&format!("https://space.bilibili.com/{id}"))
        });
    ensure!(
        selected.account_id.as_ref().is_none_or(|_| same_owner)
            && (selected.profile_url.is_some() && selected.profile_url == verified.profile_url
                || selected.profile_url.is_none() && same_owner
                || room_to_bili_owner),
        "核验结果与所选账号主页不一致"
    );
    Target::new(verified.platform, verified.room.clone()).context("核验尚未得到有效网页房间号")?;
    let index = candidates
        .iter()
        .position(|candidate| candidate == selected)
        .context("搜索结果已变化，请重新选择账号")?;
    candidates[index] = verified;
    Ok(())
}

/// Result of the automatic overlay launch that follows a successful playback launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayLaunch {
    /// The user turned the automatic overlay off.
    Disabled,
    /// The overlay child process was spawned; it decides on its own whether to show.
    Launched,
    /// This platform's danmaku receiver is not migrated yet.
    UnsupportedPlatform(Platform),
    /// The transparent overlay needs Windows APIs.
    UnsupportedSystem,
    Failed(String),
}

impl OverlayLaunch {
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failed(_))
    }
}

/// One status-bar sentence that reports the player first and the overlay second.
///
/// Playback success is never hidden: even a failed overlay spawn says playback
/// is unaffected.
pub fn overlay_status_text(title: &str, launch: &OverlayLaunch) -> String {
    match launch {
        OverlayLaunch::Disabled => format!("已启动播放器：{title}。"),
        OverlayLaunch::Launched => {
            format!("已启动播放器：{title}。弹幕覆盖层已启动，播放器窗口在前台时会跟随显示。")
        }
        OverlayLaunch::UnsupportedPlatform(platform) => format!(
            "已启动播放器：{title}。{} 的弹幕覆盖层尚未迁移，本次未启动；播放不受影响。",
            platform.label()
        ),
        OverlayLaunch::UnsupportedSystem => format!(
            "已启动播放器：{title}。弹幕覆盖层目前仅支持 Windows，本次未启动；播放不受影响。"
        ),
        OverlayLaunch::Failed(reason) => {
            format!("已启动播放器：{title}。弹幕覆盖层启动失败：{reason}；播放不受影响。")
        }
    }
}

/// Detects the platform of a pasted official room URL or an explicit platform:room
/// input. Bare room numbers return None so the visible platform picker stays
/// authoritative for them.
pub fn detected_platform(input: &str) -> Option<Platform> {
    let input = input.trim();
    if input.contains("://") {
        return Target::parse(input).ok().map(|target| target.platform);
    }
    let (prefix, room) = input.split_once(':')?;
    if room.trim().is_empty() {
        return None;
    }
    prefix.trim().parse::<Platform>().ok()
}

/// Help rows for the favourites launch card's "格式说明" dialog.
///
/// Kept as one pure string so the dialog body and the contract tests use the
/// same wording. A click must produce a visible surface: the footer alone is
/// too far from the launch card to read as a reply.
pub fn room_format_help_text() -> String {
    [
        "支持以下三种房间输入，回车即用当前播放器打开：",
        "",
        "1. 房间号：先在顶部选择平台。选「全部」时沿用最近的平台，初始为 B站。",
        "   例：B站 6732538 · 虎牙 196645 · 斗鱼 93589 · 抖音 46595453118",
        "",
        "2. 官方直播间链接：粘贴后自动识别平台（http/https，默认端口）。",
        "   https://live.bilibili.com/12345",
        "   https://www.huya.com/12345",
        "   https://www.douyu.com/12345",
        "   https://live.douyin.com/12345",
        "",
        "3. 平台:房间：bili:123 / huya:123 / douyu:123 / douyin:123",
        "",
        "B站、抖音房间号必须是纯数字；虎牙、斗鱼可用字母、数字、下划线和连字符。",
        "也可粘贴 B 站 b23.tv、抖音 v.douyin.com 或带直播间链接的分享文案，按回车解析后选择播放或收藏。",
    ]
    .join("\n")
}

/// Localized, actionable replacement for the domain layer's English room errors.
pub fn room_input_hint(input: &str, platform: Platform, error: &str) -> String {
    let input = input.trim();
    let detail = if input.is_empty() {
        "请输入房间号，或从浏览器粘贴官方直播间链接。".to_owned()
    } else if error.contains("numeric room ID") {
        format!(
            "{} 的房间号必须是纯数字，例如官方链接 https://live.bilibili.com/12345 里的 12345。",
            platform.label()
        )
    } else if error.contains("Room ID may contain only") {
        format!(
            "{} 的房间号只能包含字母、数字、下划线和连字符。",
            platform.label()
        )
    } else if error.contains("official live-room URL") {
        "只支持 http(s) 官方直播间链接，或“平台:房间号”写法。".to_owned()
    } else if error.contains("too long") || error.contains("Too long") || error.contains("too many")
    {
        "输入过长，请只填写房间号或完整直播间链接。".to_owned()
    } else if error.contains("Unsupported platform") {
        "无法识别平台；请先选平台再输入房间号，或粘贴官方直播间链接。".to_owned()
    } else {
        error.to_owned()
    };
    format!("房间输入有误：{detail}")
}

/// Maps a stored session error to platform-specific replay wording so a looping
/// room is never reported with another platform's terminology.
pub fn session_error_text(platform: Platform, error: &str) -> String {
    if crate::platforms::is_replay_error(error) {
        crate::platforms::replay_unavailable_message(platform, "")
    } else {
        error.to_owned()
    }
}

/// Whether a finished login flow is a successful Douyin web assist that should
/// trigger a one-shot search refresh. Pure so the decision is testable offline.
pub fn web_assist_refresh_allowed(assist: bool, error: bool, platform: Platform) -> bool {
    assist && !error && platform == Platform::Douyin
}

/// One extra line for a session that is currently observing a replay.
pub fn replay_wait_hint(platform: Platform) -> String {
    crate::platforms::replay_unavailable_message(platform, "房间处于重播，暂未取得可用媒体")
}

/// Cached credential availability read from the isolated vault only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CredentialState {
    /// Whether encrypted (Windows DPAPI) credential storage is usable here.
    pub supported: bool,
    /// Per-platform "has unexpired imported cookies" flags.
    pub imported: BTreeMap<Platform, bool>,
    /// First vault read problem, if any; never includes cookie material.
    pub error: Option<String>,
}

impl CredentialState {
    pub fn imported_for(&self, platform: Platform) -> bool {
        self.imported.get(&platform).copied().unwrap_or(false)
    }
}

/// Chooses the next saved platform whose login state should be confirmed with the
/// platform's own endpoint. Only imported credentials are checked, one platform at
/// a time, and a platform stays quiet for `interval_secs` after an attempt even
/// when that attempt failed.
pub fn next_health_check(
    credentials: &CredentialState,
    attempts: &BTreeMap<Platform, u64>,
    now: u64,
    interval_secs: u64,
) -> Option<Platform> {
    Platform::ALL.into_iter().find(|platform| {
        credentials.imported_for(*platform)
            && attempts.get(platform).is_none_or(|checked| {
                now < *checked || now.saturating_sub(*checked) >= interval_secs
            })
    })
}

/// Human-readable age of the last completed login health check.
pub fn health_age_text(checked_at: u64, now: u64) -> String {
    if checked_at > now {
        return "检查时间未知".to_owned();
    }
    let elapsed = now - checked_at;
    match elapsed {
        0..=59 => "刚刚检查".to_owned(),
        60..=3_599 => format!("{} 分钟前检查", elapsed / 60),
        3_600..=86_399 => format!("{} 小时前检查", elapsed / 3_600),
        _ => format!("{} 天前检查", elapsed / 86_400),
    }
}

/// Encrypted-credential fingerprint used only to discard outdated health results.
pub fn credential_stamp(data_root: &Path, platform: Platform) -> Option<String> {
    let vault_root = data_root.join("credentials");
    if !vault_root.is_dir() {
        return None;
    }
    CookieVault::open(vault_root)
        .ok()?
        .credential_stamp(platform)
        .ok()
        .flatten()
}

/// Clears attempt timestamps that are old enough for an explicit re-check, so the
/// automatic loop may run them now; recent attempts stay to enforce the 10 second
/// manual floor.
pub fn clear_due_health_attempts(
    attempts: &mut BTreeMap<Platform, u64>,
    credentials: &CredentialState,
    now: u64,
) -> usize {
    let mut cleared = 0;
    for platform in Platform::ALL {
        if !credentials.imported_for(platform) {
            // Attempts for a platform without saved credentials are stale state.
            attempts.remove(&platform);
            continue;
        }
        if login::check_allowed(
            attempts.get(&platform).copied(),
            now,
            login::MANUAL_CHECK_MIN_SECS,
        ) && attempts.remove(&platform).is_some()
        {
            cleared += 1;
        }
    }
    cleared
}

fn health_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// One line of the per-platform credential status list.
pub fn credential_platform_label(platform: Platform, state: &CredentialState) -> String {
    if state.imported_for(platform) {
        format!("{}：已导入（DPAPI 加密保存）", platform.label())
    } else if state.supported {
        format!("{}：未导入", platform.label())
    } else {
        format!(
            "{}：当前系统不支持加密存储（需要 Windows DPAPI）",
            platform.label()
        )
    }
}

/// Reads one explicitly selected credential text file.
///
/// Limit and encoding are checked before the vault parser sees the text, so a
/// huge or binary file cannot stall or reach the DPAPI path.
pub fn read_credential_text(path: &Path) -> Result<String> {
    let file = File::open(path).context("无法打开所选凭据文件")?;
    let metadata = file.metadata().context("无法读取所选凭据文件信息")?;
    ensure!(metadata.is_file(), "请选择普通凭据文本文件");
    ensure!(
        metadata.len() <= MAX_CREDENTIAL_BYTES,
        "凭据文件超过 2 MiB 限额"
    );
    let mut bytes = Vec::new();
    file.take(MAX_CREDENTIAL_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("读取凭据文件失败")?;
    ensure!(
        bytes.len() as u64 <= MAX_CREDENTIAL_BYTES,
        "凭据文件超过 2 MiB 限额"
    );
    let text = String::from_utf8(bytes).context("凭据文件必须使用 UTF-8 编码")?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

/// Feature summary shared by Settings and About so both pages stay consistent.
pub fn implemented_summary() -> &'static [&'static str] {
    &[
        "平台取流：B站、虎牙、斗鱼、抖音解析器与平台公开搜索；四个平台均完成匿名真实链路验证",
        "播放：mpv / PotPlayer 实际视频与弹幕已通过；FLV 默认经中转恢复，观看会话支持并行启动、取消、停止与故障状态",
        "弹幕覆盖层：四平台接收、SC、窗口跟随；mpv 实际像素、窗口/全屏鼠标穿透及退出回收已验收",
        "数据：独立数据目录、收藏、最近播放、显式 JSON 导入、本地数据只读清单与运行缓存/日志清理",
        "登录凭据：B站二维码、四平台专属浏览器与官方健康检测（启动/新凭据自动复核，有效 10 分钟后转待复查），DPAPI加密；B站扫码/官方有效/登录弹幕已实测",
        "富媒体与搜索：图片/WebP、礼物/进场、过滤合并延迟、跨平台搜索、补充线索排序与按平台近期缓存、可选DeepSeek原生联网研究",
        "稳定性：默认连续失败预算500跨503次有效重连回归、一小时8路合成测试通过",
        "启动器：Enter 播放、粘贴官方链接自动识别平台、设置与关于页状态信息；真实窗口启动与图标已实机验收（单显示器、单倍率）",
    ]
}

/// Known gaps, stated plainly so no page claims more than the code does.
pub fn pending_summary() -> &'static [&'static str] {
    &[
        "弹幕：原版全部表情映射、徽章/头像、复杂SC样式及虎牙/抖音全部富事件未迁移",
        "登录：虎牙、斗鱼、抖音专属浏览器登录需真实平台验收；账号页自动复核真实账号触发未单独观察",
        "搜索：AI请求与来源校验已有离线回归，真实付费接口尚未验收",
        "播放：全部重播资源与交互设置尚未对齐；PotPlayer全屏/SC穿透、多显示器与真实下播重开全周期待验收",
        "稳定性：一小时合成通过；24小时真实直播、网络切换和休眠恢复尚未验收",
        "界面：本地数据/平台状态页与登录时效语义有离线/headless 回归；真实桌面交互与真实账号健康转态未单独验收",
    ]
}

#[derive(Clone)]
struct Snapshot {
    root: PathBuf,
    settings: Settings,
    favorites: Vec<Favorite>,
    room_profiles: Arc<room_options::Profiles>,
    history: Vec<HistoryEntry>,
    credentials: CredentialState,
    ai_config: Option<crate::ai::AiConfig>,
    ai_error: Option<String>,
}

impl Snapshot {
    fn from_store(store: &Store) -> Self {
        let ai = crate::ai::AiVault::new(store.root().join("ai")).configuration();
        let (ai_config, ai_error) = match ai {
            Ok(config) => (config, None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            root: store.root().to_owned(),
            settings: store.settings().clone(),
            favorites: store.favorites().to_vec(),
            room_profiles: Arc::new(room_options::Profiles::from_store(store)),
            history: store.history().to_vec(),
            credentials: credential_state(store.root()),
            ai_config,
            ai_error,
        }
    }
}

/// Launch-time configuration kept per session so "重新打开" reproduces the
/// original player and buffer preference even after the global settings change.
#[derive(Clone)]
struct SessionLaunch {
    player: Player,
    settings: Settings,
}

enum StoreAction {
    AddFavorite(String, Target),
    SaveRoom(Box<crate::core::room_profiles::RoomEdit>),
    RemoveFavorite(Favorite),
    RestoreFavorite(Favorite),
    PrepareFavoritesExport(PathBuf),
    SaveMulti(crate::multiview::Group),
    RecordPlay(String, Target),
    SavePlayerPath(file_dialog::ToolKind, PathBuf, Option<u64>),
    SaveFont(Option<String>, Option<u8>),
    SaveAutoStart(bool),
    SaveDarkMode(bool),
    SaveScMode(ScMode),
    SaveEnhancement(Enhancement),
    SaveOverlay(OverlaySettings),
    ReloadOverlay,
    SavePlayback(PlaybackChange),
    SaveAi(crate::ai::AiConfig, String),
    ClearAi,
    Import(PathBuf, ImportKind),
    CredentialImport(Platform, PathBuf),
    AccountLogout(Platform),
    Refresh,
}

#[derive(Default)]
struct SessionEffects {
    overlay: BTreeSet<String>,
    history: BTreeSet<String>,
}

impl SessionEffects {
    fn observe(
        &mut self,
        id: &str,
        phase: SessionPhase,
        player_pid: Option<u32>,
        active: bool,
    ) -> (Option<u32>, bool) {
        let attach_overlay = player_pid.filter(|_| {
            active
                && matches!(phase, SessionPhase::AwaitingMedia | SessionPhase::Playing)
                && self.overlay.insert(id.to_owned())
        });
        let record_play = phase == SessionPhase::Playing && self.history.insert(id.to_owned());
        (attach_overlay, record_play)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportKind {
    FavoritesOrExport,
    LegacyHistory,
}

enum Event {
    RoomProfileSaved(Result<(), String>),
    ToolSetup {
        id: u64,
        tool: file_dialog::ToolKind,
        original: String,
        result: std::result::Result<(PathBuf, String), String>,
    },
    Ai {
        id: u64,
        optimize: bool,
        result: std::result::Result<crate::ai::ResearchResult, String>,
    },
    DataSnapshot {
        revision: u64,
        snapshot: data_page::DataSnapshot,
    },
    DataFilePreview {
        revision: u64,
        index: usize,
        text: String,
    },
    DataLogPreview(String),
    AccountLogoutFinished(Platform),
    DataCleanup(std::result::Result<u64, String>),
    FavoritesExport(std::result::Result<(PathBuf, usize), String>),
    FavoritesExportReady(PathBuf),
    AiSettingsFeedback(std::result::Result<String, String>),
    FavoriteRemoved(Favorite),
    Storage {
        snapshot: Snapshot,
        message: std::result::Result<String, String>,
        quiet: bool,
        resume_room: Option<u64>,
    },
    FavoriteShare {
        id: u64,
        result: Result<Favorite, String>,
    },
    RoomPlayerChecked {
        id: u64,
        tool: file_dialog::ToolKind,
        result: Result<PathBuf, String>,
    },
    Search {
        id: u64,
        platform: Platform,
        query: crate::search::SearchQuery,
        key: String,
        result: std::result::Result<Vec<platforms::LookupCandidate>, String>,
    },
    SearchAll {
        id: u64,
        query: crate::search::SearchQuery,
        /// Per-platform responses for the platforms that were not served from cache.
        responses: Vec<(
            Platform,
            std::result::Result<Vec<platforms::LookupCandidate>, String>,
        )>,
    },
    SearchMore {
        id: u64,
        page: u32,
        requested_pages: BTreeMap<Platform, u32>,
        responses: Vec<(Platform, crate::search::PlatformSearchResult)>,
    },
    /// Result of resolving a pasted Douyin short share link. The candidate is
    /// still unverified; the normal platform verification gate applies.
    ShareResolved {
        id: u64,
        result: std::result::Result<platforms::LookupCandidate, String>,
    },
    Verification {
        id: u64,
        selected: platforms::LookupCandidate,
        result: std::result::Result<platforms::LookupCandidate, String>,
    },
    Login {
        id: u64,
        platform: Platform,
        update: LoginUpdate,
    },
    /// Result of one room-live badge query.
    Badge {
        key: String,
        result: std::result::Result<crate::room_state::RoomState, &'static str>,
    },
    /// A bounded 96px avatar decoded on the download worker, ready for upload.
    LookupAvatar {
        url: String,
        result: std::result::Result<image::RgbaImage, String>,
    },
    /// Result of the automatic server-backed login check for saved credentials.
    Health {
        generation: u64,
        platform: Platform,
        /// Encrypted-credential fingerprint captured before the request started.
        stamp: Option<String>,
        result: std::result::Result<login::LoginHealth, String>,
    },
}

struct SearchBatch {
    cached: BTreeMap<Platform, (Vec<platforms::LookupCandidate>, u64)>,
    fresh: BTreeMap<Platform, crate::search::PlatformSearchResult>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginAction {
    BiliQr,
    Browser,
    Check,
    DouyinLogin,
    WebAssist,
}

impl LoginAction {
    fn allows_capture(self) -> bool {
        matches!(self, Self::Browser | Self::DouyinLogin)
    }

    fn cancel_label(self) -> &'static str {
        match self {
            Self::Check => "取消检测",
            Self::WebAssist => "取消网页查询",
            _ => "取消本次登录",
        }
    }
}

enum LoginUpdate {
    Qr(String),
    Progress(String),
    Health {
        health: login::LoginHealth,
        stamp: Option<String>,
    },
    Saved(login::LoginHealth),
    DouyinSavedStamp(Option<String>),
    BrowserRows {
        search_id: u64,
        search_text: String,
        rows: Vec<platforms::LookupCandidate>,
    },
    Done {
        message: String,
        error: bool,
    },
}

struct Launcher {
    brand_texture: egui::TextureHandle,
    page: Page,
    /// Selected card in the favourites grid.
    favorite_selected: Option<usize>,
    favorite_view: room_options::FavoriteView,
    /// Selected row in the recent-play list.
    recent_selected: Option<Target>,
    /// Selected candidate in the lookup result list.
    lookup_selected: Option<usize>,
    /// Launch-card danmaku override: 0 follows the saved setting, 1 forces on,
    /// 2 forces off for this playback only.
    launch_danmaku: u8,
    launch_buffer: Option<BufferMode>,
    launch_economical: bool,
    launch_pot_resume: bool,
    /// Selected category tab on the "弹幕与 SC 设置" page.
    danmaku_tab: usize,
    /// Which player the "播放器与画质" page is configuring.
    player_edit: Player,
    /// Selected row on the "观看会话" page (session id).
    session_selected: Option<String>,
    multi: multi::Panel,
    health_prompts: bool,
    health_notice: Option<(String, String)>,
    monitoring_playback: bool,
    /// "查找主播" page: show the extra clue fields (game / identity / alias).
    lookup_clues: bool,
    /// "查找主播" page: show the DeepSeek configuration dialog. The form lives
    /// in its own window so the API Key field is visible even when the page is
    /// scrolled and cannot be mistaken for a static hint line.
    ai_settings_open: bool,
    /// Whether the AI settings dialog shows the pasted key in plain text.
    ai_key_visible: bool,
    /// Result of the last AI save/clear attempt, shown inside the settings dialog
    /// instead of only on the far-away footer status line.
    ai_dialog_message: Option<(String, bool)>,
    /// True while an AI save/clear store action is outstanding.
    ai_action_pending: bool,
    /// "我的收藏" page: show the room-input format help dialog.
    format_help_open: bool,
    favorite_share: Option<favorite_entry::FavoriteShare>,
    player_setup_for_room: Option<favorite_entry::PlayerSetupForRoom>,
    room_action_id: u64,
    lookup_more_open: bool,
    lookup_web_search_open: bool,
    /// Selected AI research source on the "查找主播" page.
    lookup_source: Option<usize>,
    /// Draft for the selected lookup row only. The launch card edits a separate Favorite.
    lookup_favorite_name: String,
    /// Result platform filter on the "查找主播" page (None = all platforms).
    lookup_filter: Option<Platform>,
    /// The details panel follows fresh results for the explicitly selected account.
    account_details: Option<Platform>,
    /// Frame-driven ui-shot capture driver; None on a normal launch.
    ui_shot: Option<ui_shot::Driver>,
    /// True only for a ui-shot run; render-time diagnostics read this instead of
    /// ui_shot (the driver is temporarily moved out of self during update).
    shot_mode: bool,
    update_health: Option<(PathBuf, String)>,
    rendered_first_frame: bool,
    snapshot: Snapshot,
    platform: Platform,
    room_input: String,
    // Other pages have their own platform choices. Retain the launch draft's
    // platform when navigating away, especially for an unqualified room number.
    room_draft_platform: Option<Platform>,
    // While another page owns the platform tabs, completed lookups may only
    // update the saved search scope, never the active launch destination.
    lookup_draft_platform: Option<Platform>,
    quality: Quality,
    player: Player,
    dark: bool,
    status: String,
    status_error: bool,
    playing: bool,
    overlay_draft: OverlaySettings,
    overlay_reload_pending: Option<(OverlaySettings, [String; 5])>,
    quick_sc_pending: Option<ScMode>,
    storage_pending: usize,
    close_after_save: bool,
    events: Receiver<Event>,
    event_sender: Sender<Event>,
    store_sender: Sender<StoreAction>,
    gui_context: egui::Context,
    file_jobs: work_queue::WorkQueue,
    dropped_diagnostics: Arc<std::sync::atomic::AtomicUsize>,
    search_input: String,
    search_generation: u64,
    // Candidate selection replaces only verification, not an in-flight search/AI request.
    verification_generation: u64,
    searching: bool,
    search_all: bool,
    search_caption: String,
    search_page: u32,
    search_next_pages: BTreeMap<Platform, u32>,
    search_has_more: bool,
    search_page_query: Option<(crate::search::SearchQuery, bool, Platform)>,
    /// Pending "delete this favourite?" confirmation (default is cancel).
    favorite_delete_confirm: Option<Favorite>,
    favorite_editor: Option<Favorite>,
    /// Last removed favourite plus the time it was removed, so the page can
    /// offer a short undo instead of relying on the user re-adding it by hand.
    favorite_undo: Option<(Favorite, std::time::Instant)>,
    search_results: Vec<platforms::LookupCandidate>,
    verification_pending: bool,
    tool_feedback_kind: Option<file_dialog::ToolKind>,
    players_tools_open: bool,
    players_path_dialog: Option<(file_dialog::ToolKind, String)>,
    players_recovery_open: bool,
    tool_choices: Vec<(file_dialog::ToolKind, PathBuf)>,
    tool_setup_generation: u64,
    tool_setup_busy: bool,
    tool_cancel: Arc<AtomicBool>,
    tool_progress: Arc<std::sync::atomic::AtomicU64>,
    tool_feedback: Option<(String, bool)>,
    tool_download_confirm: bool,
    mpv_path: String,
    potplayer_path: String,
    ytdlp_path: String,
    import_path: String,
    import_kind: ImportKind,
    credential_path: String,
    sessions: SessionManager,
    updater: updater::Updater,
    session_events: Receiver<SessionSnapshot>,
    session_effects: SessionEffects,
    session_overlay: BTreeMap<String, bool>,
    session_launch: BTreeMap<String, SessionLaunch>,
    recent_start: Option<(std::time::Instant, String)>,
    playback_draft: PlaybackPreferences,
    login_generation: u64,
    verification_return: Option<verification_return::RoomReturn>,
    verification_notice: Option<String>,
    login_cancel: Option<login::Cancellation>,
    login_capture: Arc<AtomicBool>,
    login_busy: bool,
    login_active: Option<(Platform, LoginAction)>,
    login_message: String,
    login_qr: Option<egui::TextureHandle>,
    login_image: Option<egui::ColorImage>,
    login_health: BTreeMap<Platform, login::LoginHealth>,
    health_attempts: BTreeMap<Platform, u64>,
    health_generation: u64,
    health_busy: bool,
    health_cancel: Option<login::Cancellation>,
    browser_path: String,
    image_loader: crate::images::ImageLoader,
    avatar_textures: BTreeMap<(String, u32), egui::TextureHandle>,
    /// Lookup candidate avatars keyed by their normalized avatar URL, plus the
    /// URLs already queued (one fetch per URL) and bounded decoded thumbnails
    /// waiting for the next frame to turn them into a texture.
    lookup_avatar_textures: BTreeMap<String, egui::TextureHandle>,
    lookup_avatar_pending: std::collections::BTreeSet<String>,
    lookup_avatar_images: BTreeMap<String, image::RgbaImage>,
    lookup_avatar_retry_at: BTreeMap<String, std::time::Instant>,
    /// Platform avatars for favourites/recent/session cards: disk cache first,
    /// bounded background fetches on a real launch (never during a ui-shot run).
    avatar_service: crate::avatars::AvatarService,
    blocked_keyword_text: String,
    blocked_user_text: String,
    highlight_keyword_text: String,
    pin_keyword_text: String,
    reserved_areas_text: String,
    ai_model: String,
    ai_max_tokens: u16,
    ai_key_input: String,
    ai_busy: bool,
    ai_cancel: Option<login::Cancellation>,
    ai_result: Option<crate::ai::ResearchResult>,
    observations: observations::ObservationLog,
    diagnostics: data_page::DiagnosticLog,
    data_tab: data_page::DataTab,
    data_category: data_page::DataCategory,
    data_detail: bool,
    reveal_data_detail: bool,
    data_platform_detail: bool,
    data_snapshot: Option<Arc<data_page::DataSnapshot>>,
    data_snapshot_revision: u64,
    data_snapshot_pending: bool,
    data_log_preview: Option<String>,
    data_log_preview_pending: bool,
    data_cleanup_pending: bool,
    favorites_export_pending: bool,
    data_log_index: Option<usize>,
    data_file_preview: Option<String>,
    data_file_preview_pending: bool,
    cleanup_confirm: bool,
    logout_confirm: Option<Platform>,
    account_exit_pending: BTreeSet<Platform>,
    search_cache: crate::search::SearchCache,
    search_outcomes: Vec<crate::search::PlatformOutcome>,
    search_cached_at: Option<u64>,
    search_batch: Option<SearchBatch>,
    search_cancel: Option<login::Cancellation>,
    search_workers: work_queue::WorkQueue,
    search_game: String,
    search_identity: String,
    search_alias: String,
    health_all_requested: bool,
    badges: BTreeMap<String, badges::Badge>,
    badge_notes: BTreeMap<String, badges::BadgeNote>,
    badge_times: BTreeMap<String, u64>,
    badge_pending: BTreeSet<String>,
    badge_scan: badges::BadgeScan,
    visible_badges: BTreeMap<String, Target>,
    /// Test seam: headless constructors keep this off so no platform request is
    /// ever made by a test; the native launcher turns it on.
    badge_networking: bool,
    /// A Douyin page-assist browser session started from the search page.
    web_assist_pending: bool,
    /// Set after a successful Douyin web assist; consumed by the search page to
    /// re-run the current keyword once credentials were saved.
    search_refresh_after_login: bool,
    /// Two-step confirmation for clearing the Douyin assist profile and login.
    douyin_profile_confirm: bool,
}

impl Launcher {
    fn new(context: &eframe::CreationContext<'_>, store: Store) -> Self {
        // Windows 11 rounds the borderless, self-drawn frame through DWM only
        // after it is opted in; do it before the first frame so the window never
        // flashes square corners. No-op on Windows 10 and other platforms.
        window_frame::install(WINDOW_TITLE);
        let mut launcher = Self::from_context(&context.egui_ctx, store);
        // Only the real window may query platforms for live badges; tests use the
        // headless constructor and stay fully offline.
        launcher.badge_networking = true;
        launcher.update_health = updater::health_request();
        launcher
    }

    fn from_context(context: &egui::Context, store: Store) -> Self {
        // The shared design system installs the runtime system fonts
        // (Microsoft YaHei UI / Segoe UI) and applies the theme; a missing font
        // falls back without panicking.
        let snapshot = Snapshot::from_store(&store);
        // The saved theme preference decides the startup palette (default dark).
        let dark = snapshot.settings.dark_mode;
        // The saved UI font preference decides which installed family the whole
        // workbench uses (and the UI font scale percentage).
        let font_options = crate::gui::theme::FontOptions::from_settings(
            &snapshot.settings.ui_font_key,
            snapshot.settings.ui_font_percent.into(),
        );
        let _font_report = crate::gui::theme::apply_fonts_themed(context, font_options, dark);
        let (event_sender, events) = mpsc::channel();
        let (store_sender, store_receiver) = mpsc::channel();
        let sessions = SessionManager::new();
        let session_events = sessions.subscribe();
        let observations = observations::ObservationLog::load(&snapshot.root);
        let avatar_service = crate::avatars::AvatarService::new(snapshot.root.clone());
        let diagnostics = data_page::DiagnosticLog::new(&snapshot.root);
        spawn_store_worker(store, store_receiver, event_sender.clone(), context.clone());
        let icon = app_icon();
        let brand_texture = context.load_texture(
            "live-hub-icon",
            egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            ),
            egui::TextureOptions::LINEAR,
        );
        let mut launcher = Self {
            brand_texture,
            page: Page::Favorites,
            favorite_selected: None,
            favorite_view: room_options::FavoriteView::default(),
            recent_selected: None,
            lookup_selected: None,
            launch_danmaku: 0,
            launch_buffer: None,
            launch_economical: false,
            launch_pot_resume: false,
            danmaku_tab: 0,
            player_edit: Player::Mpv,
            session_selected: None,
            multi: multi::Panel::default(),
            health_prompts: true,
            health_notice: None,
            monitoring_playback: false,
            lookup_clues: false,
            ai_settings_open: false,
            ai_key_visible: false,
            ai_dialog_message: None,
            ai_action_pending: false,
            format_help_open: false,
            favorite_share: None,
            player_setup_for_room: None,
            room_action_id: 0,
            lookup_more_open: false,
            lookup_web_search_open: false,
            lookup_source: None,
            lookup_favorite_name: String::new(),
            lookup_filter: None,
            account_details: None,
            ui_shot: None,
            updater: updater::Updater::default(),
            shot_mode: false,
            update_health: None,
            rendered_first_frame: false,
            platform: Platform::Bili,
            room_input: String::new(),
            room_draft_platform: None,
            lookup_draft_platform: None,
            quality: Quality::Best,
            player: Player::Mpv,
            dark,
            status: "准备就绪。选择平台并输入房间号，或粘贴官方直播间链接。".into(),
            status_error: false,
            playing: false,
            overlay_draft: snapshot.settings.overlay.clone(),
            overlay_reload_pending: None,
            quick_sc_pending: None,
            ai_model: snapshot.ai_config.clone().unwrap_or_default().model,
            ai_max_tokens: snapshot.ai_config.clone().unwrap_or_default().max_tokens,
            ai_key_input: String::new(),
            ai_busy: false,
            ai_cancel: None,
            ai_result: None,
            blocked_keyword_text: snapshot
                .settings
                .overlay
                .behavior
                .blocked_keywords
                .join("\n"),
            blocked_user_text: snapshot.settings.overlay.behavior.blocked_users.join("\n"),
            highlight_keyword_text: snapshot.settings.overlay.behavior.highlight_keywords.join("\n"),
            pin_keyword_text: snapshot.settings.overlay.behavior.pin_keywords.join("\n"),
            reserved_areas_text: reserved_areas_text(&snapshot.settings.overlay.reserved_areas),
            playback_draft: snapshot.settings.playback.clone(),
            sessions,
            session_events,
            session_effects: SessionEffects::default(),
            session_overlay: BTreeMap::new(),
            session_launch: BTreeMap::new(),
            recent_start: None,
            login_generation: 0,
            verification_return: None,
            verification_notice: None,
            login_cancel: None,
            login_capture: Arc::new(AtomicBool::new(false)),
            login_busy: false,
            login_active: None,
            login_message: "选择平台后扫码或在独立浏览器窗口中完成登录（Edge 隐私窗口/Chrome 临时资料，不会登录或同步你的 Microsoft/Google 账号）。".into(),
            login_qr: None,
            login_image: None,
            login_health: BTreeMap::new(),
            health_attempts: BTreeMap::new(),
            health_generation: 0,
            health_busy: false,
            health_cancel: None,
            browser_path: login::browser::find_browser()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            storage_pending: 0,
            close_after_save: false,
            tool_feedback_kind: None,
            players_tools_open: false,
            players_path_dialog: None,
            players_recovery_open: false,
            tool_choices: Vec::new(),
            tool_setup_generation: 0,
            tool_setup_busy: false,
            tool_cancel: Arc::new(AtomicBool::new(false)),
            tool_progress: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            tool_feedback: None,
            tool_download_confirm: false,
            mpv_path: path_text(&snapshot.settings.mpv),
            potplayer_path: path_text(&snapshot.settings.potplayer),
            ytdlp_path: path_text(&snapshot.settings.yt_dlp),
            observations,
            diagnostics,
            data_tab: data_page::DataTab::default(),
            data_category: data_page::DataCategory::default(),
            data_detail: false,
            reveal_data_detail: false,
            data_platform_detail: false,
            data_snapshot: None,
            data_snapshot_revision: 0,
            data_snapshot_pending: false,
            data_log_preview: None,
            data_log_preview_pending: false,
            data_cleanup_pending: false,
            favorites_export_pending: false,
            data_log_index: None,
            data_file_preview: None,
            data_file_preview_pending: false,
            cleanup_confirm: false,
            logout_confirm: None,
            account_exit_pending: BTreeSet::new(),
            search_cache: crate::search::SearchCache::default(),
            search_outcomes: Vec::new(),
            search_cached_at: None,
            search_batch: None,
            search_cancel: None,
            search_workers: work_queue::WorkQueue::new(4, 16),
            search_game: String::new(),
            search_identity: String::new(),
            search_alias: String::new(),
            health_all_requested: false,
            badges: BTreeMap::new(),
            badge_notes: BTreeMap::new(),
            badge_times: BTreeMap::new(),
            badge_pending: BTreeSet::new(),
            badge_scan: badges::BadgeScan::default(),
            visible_badges: BTreeMap::new(),
            badge_networking: false,
            web_assist_pending: false,
            search_refresh_after_login: false,
            douyin_profile_confirm: false,
            snapshot,
            events,
            event_sender,
            store_sender,
            gui_context: context.clone(),
            file_jobs: work_queue::WorkQueue::new(1, 32),
            dropped_diagnostics: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            search_input: String::new(),
            search_generation: 0,
            verification_generation: 0,
            searching: false,
            search_all: true,
            image_loader: crate::images::ImageLoader::new(),
            avatar_textures: BTreeMap::new(),
            lookup_avatar_textures: BTreeMap::new(),
            lookup_avatar_pending: std::collections::BTreeSet::new(),
            lookup_avatar_images: BTreeMap::new(),
            lookup_avatar_retry_at: BTreeMap::new(),
            avatar_service,
            search_caption: "输入昵称后搜索所选平台。".into(),
            search_page: 1,
            search_next_pages: BTreeMap::new(),
            search_has_more: false,
            search_page_query: None,
            favorite_delete_confirm: None,
            favorite_editor: None,
            favorite_undo: None,
            search_results: Vec::new(),
            verification_pending: false,
            import_path: String::new(),
            import_kind: ImportKind::FavoritesOrExport,
            credential_path: String::new(),
        };
        // Diagnostic-only: let a ui-shot run render one specific danmaku tab.
        if let Ok(tab) = std::env::var("LIVE_HUB_SHOT_DANMAKU_TAB")
            && let Ok(index) = tab.trim().parse::<usize>()
        {
            launcher.danmaku_tab = index.min(4);
        }
        launcher
    }

    /// Save any pending settings, then relaunch this executable with the same
    /// arguments. Returns a Chinese reason when the new process cannot start.
    ///
    /// The caller (the danmaku interface tab) shows a "正在重启" line before this
    /// exits the current process.
    pub(crate) fn restart_launcher(&mut self) -> std::result::Result<(), String> {
        if self.local_write_pending() {
            return Err("还有本地数据正在写入，请稍后重试。".to_owned());
        }
        let executable =
            std::env::current_exe().map_err(|error| format!("找不到当前程序：{error}"))?;
        let mut command = std::process::Command::new(&executable);
        command.args(std::env::args_os().skip(1));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
            .spawn()
            .map_err(|error| format!("无法重新启动程序：{error}"))?;
        std::process::exit(0);
    }

    /// Switch the visible page and close the page-owned overlay dialogs.
    ///
    /// Every user-facing page jump goes through here so a dialog cannot survive
    /// a navigation triggered outside the sidebar ("弹幕设置…", "全部会话 →",
    /// "查看诊断日志" or a verification result filling the launch card).
    pub(crate) fn show_page(&mut self, page: Page) {
        if page != self.page {
            self.cancel_favorite_share();
            self.logout_confirm = None;
            self.account_details = None;
            self.favorite_delete_confirm = None;
            self.favorite_view.close_editor();
            if self.page == Page::Favorites {
                self.room_draft_platform = Some(self.platform);
            } else if self.page == Page::Lookup {
                self.lookup_draft_platform = (!self.search_all).then_some(self.platform);
            }
            let restore_platform = match page {
                Page::Favorites => self.room_draft_platform.take(),
                Page::Lookup => self.lookup_draft_platform.take(),
                _ => None,
            };
            if let Some(platform) = restore_platform {
                self.platform = platform;
            }
            if let Some(pending) = self.player_setup_for_room.take() {
                pending.cancel.store(true, Ordering::Release);
            }
        }
        self.page = page;
        self.cleanup_confirm = false;
        self.reveal_data_detail = false;
        self.favorite_editor = None;
        self.format_help_open = false;
        self.close_ai_settings();
        self.players_path_dialog = None;
        self.tool_download_confirm = false;
        self.tool_choices.clear();
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = text.into();
        self.status_error = error;
        if error {
            // Bounded, filtered local diagnostics; never blocks a UI action.
            self.record_diagnostic(self.status.clone());
        }
    }

    fn poll_events(&mut self) {
        self.clear_stale_verification();
        let updates: Vec<_> = self.session_events.try_iter().collect();
        // A resync creates its replacement inside SessionManager, without a GUI
        // start callback. Capture the original settings before attaching an overlay.
        let current = self.sessions.snapshots();
        for session in &current {
            if !self.session_launch.contains_key(&session.id)
                && let Some(settings) = self.sessions.launch_settings(&session.id)
            {
                self.session_overlay.insert(
                    session.id.clone(),
                    settings.overlay.enabled && settings.auto_start,
                );
                self.session_launch.insert(
                    session.id.clone(),
                    SessionLaunch {
                        player: session.player,
                        settings,
                    },
                );
            }
        }
        for snapshot in updates {
            self.record_observations_from_snapshot(&snapshot);
            if snapshot.target.platform == Platform::Douyin
                && matches!(
                    snapshot.phase,
                    SessionPhase::Failed | SessionPhase::WaitingVerification
                )
                && self
                    .recent_start
                    .as_ref()
                    .is_some_and(|(_, id)| *id == snapshot.id)
                && self.sessions.douyin_verification_needed(&snapshot.id)
            {
                self.verification_notice = Some(snapshot.id.clone());
            }
            let active = current.iter().any(|session| {
                session.id == snapshot.id
                    && session.player_pid == snapshot.player_pid
                    && session.phase.can_stop()
            });
            let (attach_overlay, record_play) = self.session_effects.observe(
                &snapshot.id,
                snapshot.phase,
                snapshot.player_pid,
                active,
            );
            if record_play {
                self.send_store(StoreAction::RecordPlay(
                    snapshot.title.clone(),
                    snapshot.target.clone(),
                ));
            }
            if let Some(pid) = attach_overlay {
                let enabled = self.session_overlay.get(&snapshot.id).copied().unwrap_or(
                    self.snapshot.settings.overlay.enabled && self.snapshot.settings.auto_start,
                );
                let overlay = if enabled {
                    let state = self.sessions.overlay_state_path(&snapshot.id, pid);
                    let room_sc = self
                        .session_launch
                        .get(&snapshot.id)
                        .and_then(|launch| launch.settings.overlay.room_sc_mode);
                    launch_overlay(
                        &snapshot.target,
                        snapshot.player,
                        pid,
                        &self.snapshot.root,
                        state.as_deref(),
                        room_sc,
                    )
                } else {
                    OverlayLaunch::Disabled
                };
                self.set_status(
                    overlay_status_text(&snapshot.title, &overlay),
                    overlay.is_failure(),
                );
                let danmaku = match &overlay {
                    OverlayLaunch::Launched => observations::ObservationState::OverlayStarted,
                    OverlayLaunch::Disabled => observations::ObservationState::OverlayDisabled,
                    OverlayLaunch::UnsupportedPlatform(_) | OverlayLaunch::UnsupportedSystem => {
                        observations::ObservationState::OverlayUnsupported
                    }
                    OverlayLaunch::Failed(_) => observations::ObservationState::Failed,
                };
                self.record_observation(
                    snapshot.target.platform,
                    observations::ObservationStage::Danmaku,
                    danmaku,
                    health_now(),
                    &snapshot.target.room,
                );
            } else if snapshot.phase == SessionPhase::Failed
                || snapshot.phase == SessionPhase::Interrupted
            {
                let error = snapshot.error.as_deref().unwrap_or(snapshot.phase.label());
                self.set_status(
                    format!(
                        "{}：{}",
                        snapshot.title,
                        session_error_text(snapshot.target.platform, error)
                    ),
                    true,
                );
            }
        }
        self.playing = current.iter().any(|session| session.phase.can_cancel());
        let ids: BTreeSet<_> = current.iter().map(|s| s.id.clone()).collect();
        self.session_effects.overlay.retain(|id| ids.contains(id));
        self.session_effects.history.retain(|id| ids.contains(id));
        self.session_overlay.retain(|id, _| ids.contains(id));
        self.session_launch.retain(|id, _| ids.contains(id));
        self.monitoring_playback = self.health_prompts
            && current
                .iter()
                .any(|row| row.phase == SessionPhase::Playing && row.relay.is_some());
        // Transient UI only. Do not send titles to the diagnostic error logger.
        self.health_notice = if self.monitoring_playback {
            current.iter().find_map(|row| {
                if row.phase != SessionPhase::Playing {
                    return None;
                }
                let alert = self.sessions.health(&row.id)?.alert?;
                Some((
                    row.id.clone(),
                    format!("{} · {} · 点击查看会话", alert.issue.label(), row.title),
                ))
            })
        } else {
            None
        };
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Ai {
                    id,
                    optimize,
                    result,
                } => {
                    if id != self.search_generation {
                        continue;
                    }
                    self.ai_busy = false;
                    self.ai_cancel = None;
                    match result {
                        Ok(result) => {
                            // Re-search results now become the visible list so the
                            // new candidates are selectable and can run the same
                            // platform verification as native search rows. An
                            // empty AI answer keeps the previous platform list,
                            // matching the legacy "last candidates retained" rule.
                            self.clear_lookup_selection();
                            let has_candidates = !result.candidates.is_empty();
                            if has_candidates {
                                self.search_results = result.candidates.clone();
                                self.lookup_filter = None;
                            }
                            self.search_has_more = false;
                            self.search_caption = if has_candidates {
                                format!(
                                    "AI{} · {} 个候选，需平台核验",
                                    if optimize { "优化" } else { "研究" },
                                    result.candidates.len()
                                )
                            } else {
                                "AI 研究未返回可核验的新候选；原平台结果已保留".to_owned()
                            };
                            self.set_status(
                                if has_candidates {
                                    format!(
                                        "AI研究完成：{}条可追溯来源。新候选须先通过平台核验。",
                                        result.sources.len()
                                    )
                                } else {
                                    format!(
                                        "AI研究完成：{}条可追溯来源，但未返回可核验的新候选；原平台结果已保留。",
                                        result.sources.len()
                                    )
                                },
                                !has_candidates,
                            );
                            self.ai_result = Some(result);
                        }
                        Err(error) => self
                            .set_status(format!("AI请求未完成：{error}。原平台结果已保留。"), true),
                    }
                }
                Event::ToolSetup {
                    id,
                    tool,
                    original,
                    result,
                } => {
                    if id != self.tool_setup_generation {
                        continue;
                    }
                    self.tool_setup_busy = false;
                    let current = match tool {
                        file_dialog::ToolKind::Mpv => &self.mpv_path,
                        file_dialog::ToolKind::PotPlayer => &self.potplayer_path,
                        file_dialog::ToolKind::YtDlp => &self.ytdlp_path,
                    };
                    if current != &original || self.tool_cancel.load(Ordering::Acquire) {
                        self.tool_feedback =
                            Some(("操作已取消或路径已修改，旧配置保持不变。".into(), true));
                        continue;
                    }
                    match result {
                        Ok((path, report)) => {
                            let display = path.display().to_string();
                            match tool {
                                file_dialog::ToolKind::Mpv => self.mpv_path = display,
                                file_dialog::ToolKind::PotPlayer => self.potplayer_path = display,
                                file_dialog::ToolKind::YtDlp => self.ytdlp_path = display,
                            }
                            self.tool_feedback =
                                Some((format!("{report}。正在保存真实程序路径…"), false));
                            if !self.send_store(StoreAction::SavePlayerPath(tool, path, None)) {
                                self.tool_feedback = Some((self.status.clone(), true));
                            }
                        }
                        Err(error) => {
                            self.tool_feedback = Some((
                                format!("未保存：{error}。可重新选择、自动查找或获取兼容版本。"),
                                true,
                            ))
                        }
                    }
                }
                Event::DataSnapshot { revision, snapshot } => {
                    self.data_snapshot_pending = false;
                    // The store can commit while the file worker is scanning.
                    // Only one scan runs at a time. A discarded scan leaves the
                    // page empty so its next render requests the newest state.
                    if revision == self.data_snapshot_revision {
                        self.invalidate_data_snapshot();
                        self.data_snapshot = Some(Arc::new(snapshot));
                    }
                }
                Event::DataFilePreview {
                    revision,
                    index,
                    text,
                } => {
                    self.data_file_preview_pending = false;
                    if revision == self.data_snapshot_revision && self.data_log_index == Some(index)
                    {
                        self.data_file_preview = Some(text);
                    }
                }
                Event::AccountLogoutFinished(platform) => {
                    self.account_exit_pending.remove(&platform);
                }
                Event::DataLogPreview(text) => {
                    self.data_log_preview_pending = false;
                    self.data_log_preview = Some(text);
                }
                Event::DataCleanup(result) => {
                    self.data_cleanup_pending = false;
                    if result.is_err() {
                        self.close_after_save = false;
                    }
                    // Even a partial cleanup can change the files being previewed.
                    self.invalidate_data_snapshot();
                    self.data_log_preview = None;
                    match result {
                        Ok(freed) => {
                            self.set_status(
                                format!(
                                    "已清理本程序的运行缓存与日志（{}）。",
                                    data_page::size_text(freed)
                                ),
                                false,
                            );
                        }
                        Err(error) => self.set_status(format!("清理未完成：{error}"), true),
                    }
                }
                Event::FavoritesExportReady(path) => self.write_favorites_export(path),
                Event::FavoritesExport(result) => {
                    self.favorites_export_pending = false;
                    if result.is_err() {
                        self.close_after_save = false;
                    }
                    match result {
                        Ok((path, count)) => {
                            self.set_status(
                                format!("已导出 {count} 条收藏到 {}。", path.display()),
                                false,
                            );
                        }
                        Err(error) => self.set_status(format!("导出收藏失败：{error}"), true),
                    }
                }
                Event::FavoriteRemoved(entry) => {
                    self.favorite_undo = Some((entry, std::time::Instant::now()));
                }
                Event::RoomProfileSaved(result) => self.favorite_view.save_result(result),
                Event::AiSettingsFeedback(result) => {
                    if std::mem::take(&mut self.ai_action_pending) && self.ai_settings_open {
                        self.ai_dialog_message = Some(match result {
                            Ok(message) => (message, false),
                            Err(error) => (error, true),
                        });
                    }
                }
                Event::Storage {
                    snapshot,
                    message,
                    quiet,
                    resume_room,
                } => {
                    self.storage_pending = self.storage_pending.saturating_sub(1);
                    if message.is_err() {
                        self.close_after_save = false;
                    }
                    match &message {
                        Ok(text) if text.starts_with("播放器路径已保存") => {
                            if let Some((text, false)) = &mut self.tool_feedback {
                                *text = text.replace(
                                    "正在保存真实程序路径…",
                                    &format!(
                                        "已保存 {}",
                                        ZonedDateTime::now().strftime("%H:%M:%S")
                                    ),
                                );
                            }
                        }
                        Err(text) if text.starts_with("保存设置失败") => {
                            self.tool_feedback = Some((text.clone(), true))
                        }
                        _ => (),
                    }

                    self.sync_overlay_draft(&snapshot.settings.overlay, message.is_ok());
                    // All playback controls save immediately. Keep later edits
                    // visible until the last acknowledgement, then reconcile
                    // failures and changes picked up from another launcher.
                    if self.storage_pending == 0 {
                        self.playback_draft = snapshot.settings.playback.clone();
                        if !self.shot_mode {
                            self.dark = snapshot.settings.dark_mode;
                        }
                        // Only reconcile the quick control if the user hasn't
                        // subsequently edited it in the overlay settings page.
                        if self.quick_sc_pending.take() == Some(self.overlay_draft.sc_mode) {
                            self.overlay_draft.sc_mode = snapshot.settings.overlay.sc_mode;
                        }
                    }
                    self.sync_saved_tool_paths(&snapshot.settings);
                    for platform in Platform::ALL {
                        if self.snapshot.credentials.imported_for(platform)
                            != snapshot.credentials.imported_for(platform)
                        {
                            self.invalidate_login_health(platform);
                            self.search_cache.clear();
                            self.cancel_search();
                        }
                    }
                    self.favorite_selected = self
                        .favorite_selected
                        .and_then(|index| self.snapshot.favorites.get(index))
                        .and_then(|selected| {
                            snapshot.favorites.iter().position(|favorite| {
                                crate::core::same_room(&selected.target, &favorite.target)
                            })
                        });
                    if let Some((removed, _)) = &self.favorite_undo
                        && snapshot
                            .favorites
                            .iter()
                            .any(|entry| crate::core::same_room(&entry.target, &removed.target))
                    {
                        // Restored here, re-added in another window or imported.
                        self.favorite_undo = None;
                    }
                    if (self.data_snapshot.is_some() || self.data_snapshot_pending)
                        && (self.snapshot.favorites != snapshot.favorites
                            || self.snapshot.history != snapshot.history
                            || self.snapshot.settings != snapshot.settings)
                    {
                        self.invalidate_data_snapshot();
                    }
                    self.favorite_view.refreshed(&snapshot.room_profiles);
                    self.snapshot = snapshot;
                    if let Some(ticket) = &self.verification_return
                        && ticket.complete
                        && ticket.stamp != credential_stamp(&self.snapshot.root, Platform::Douyin)
                    {
                        self.verification_return = None;
                    }
                    if let Some(id) = resume_room {
                        self.resume_room_after_save(id, &message);
                        continue;
                    }
                    match message {
                        Ok(message) if !quiet => self.set_status(message, false),
                        Err(error) => self.set_status(error, true),
                        _ => (),
                    }
                }
                Event::FavoriteShare { id, result } => self.receive_favorite_share(id, result),
                Event::RoomPlayerChecked { id, tool, result } => {
                    self.receive_room_player(id, tool, result)
                }
                Event::Search {
                    id,
                    platform,
                    query,
                    key,
                    result,
                } => {
                    if id != self.search_generation {
                        continue;
                    }
                    self.searching = false;
                    self.verification_pending = false;
                    self.clear_lookup_selection();
                    match result {
                        Ok(mut candidates) => {
                            let now = health_now();
                            // Single-platform responses arrive in the platform's own
                            // order; apply the shared relevance ranking (exact name /
                            // alias / supported clues first) before caching.
                            crate::search::rank_candidates(&mut candidates, &query, false);
                            // Only successful, non-empty platform lists are cached:
                            // a transient empty response must not make a later query
                            // reuse "0 results" from memory (Douyin can answer an
                            // empty user_list while the page is still rate limiting).
                            if !candidates.is_empty() {
                                self.search_cache.insert(key, candidates.clone(), now);
                            }
                            self.search_cached_at = Some(now);
                            self.search_outcomes = vec![crate::search::PlatformOutcome {
                                platform,
                                success: true,
                                candidates: candidates.len(),
                                note: "平台原生结果".into(),
                                cached: false,
                                searched_at: now,
                            }];
                            self.search_caption = search_caption(
                                platform.label(),
                                &query,
                                candidates.len(),
                                Some(now),
                            );
                            self.search_has_more = !candidates.is_empty();
                            self.search_next_pages = if candidates.is_empty() {
                                BTreeMap::new()
                            } else {
                                BTreeMap::from([(platform, 2)])
                            };
                            self.search_results = candidates;
                            self.set_status(
                                if self.search_results.is_empty() {
                                    "本次搜索没有返回主播。可尝试完整昵称、补充线索或直接输入房间号。"
                                } else {
                                    "搜索完成。选中主播并通过核验后，可填入播放栏或加入收藏。"
                                },
                                false,
                            );
                        }
                        Err(error) => {
                            self.search_next_pages = BTreeMap::from([(platform, 1)]);
                            self.search_has_more = true;
                            self.search_results.clear();
                            self.search_outcomes.clear();
                            self.search_cached_at = None;
                            self.search_caption =
                                format!("{} · “{}” · 查询失败", platform.label(), query.name);
                            let hint = crate::search::recovery_hint(&error);
                            let assist = crate::search::douyin_web_assist_hint(platform, &error)
                                .unwrap_or("");
                            self.set_status(
                                format!("{error} {hint} {assist}").trim_end().to_owned(),
                                true,
                            );
                        }
                    }
                }
                Event::SearchAll {
                    id,
                    query,
                    responses,
                } => {
                    if id != self.search_generation {
                        continue;
                    }
                    let Some(batch) = self.search_batch.as_mut() else {
                        continue;
                    };
                    let now = health_now();
                    for (platform, result) in responses {
                        if let Ok(candidates) = &result {
                            if !candidates.is_empty() {
                                self.search_cache.insert(
                                    query.cache_key(&platform.to_string()),
                                    candidates.clone(),
                                    now,
                                );
                            }
                        }
                        batch.fresh.insert(platform, result);
                    }
                    let done = batch.cached.len() + batch.fresh.len() == Platform::ALL.len();
                    self.searching = !done;
                    let fresh = &batch.fresh;
                    let pending = &batch.cached;
                    let mut merged = Vec::new();
                    let mut cached_times: BTreeMap<Platform, u64> = BTreeMap::new();
                    for platform in Platform::ALL {
                        if let Some((candidates, at)) = pending.get(&platform) {
                            cached_times.insert(platform, *at);
                            merged.push((platform, Ok(candidates.clone())));
                            continue;
                        }
                        if let Some(result) = fresh.get(&platform) {
                            merged.push((platform, result.clone()));
                        }
                    }
                    if done {
                        self.search_batch = None;
                        self.search_cancel = None;
                    }
                    let mut bundle = crate::search::combine(&query, merged, true);
                    for outcome in &mut bundle.outcomes {
                        if let Some(at) = cached_times.get(&outcome.platform) {
                            if outcome.success {
                                outcome.cached = true;
                                outcome.searched_at = *at;
                                outcome.note = "显示近期缓存；点击刷新结果可重新检索。".to_owned();
                            }
                        } else {
                            outcome.searched_at = now;
                        }
                    }
                    let blocked = bundle
                        .outcomes
                        .iter()
                        .filter(|outcome| !outcome.success)
                        .count();
                    let any_cached = bundle.outcomes.iter().any(|outcome| outcome.cached);
                    let total = bundle.candidates.len();
                    let mut results = bundle.candidates;
                    let outcomes = bundle.outcomes;
                    self.search_cached_at = if any_cached {
                        outcomes
                            .iter()
                            .filter(|outcome| outcome.cached)
                            .map(|outcome| outcome.searched_at)
                            .min()
                    } else {
                        Some(now)
                    };
                    // A slower platform must not move the selection to a different row
                    // or discard a verification already completed on a visible result.
                    if let Some(previous) = self
                        .lookup_selected
                        .and_then(|index| self.search_results.get(index))
                    {
                        if let Some(index) = results
                            .iter()
                            .position(|candidate| same_search_candidate(candidate, previous))
                        {
                            self.lookup_selected = Some(index);
                        } else {
                            self.clear_lookup_selection();
                        }
                    }
                    for candidate in &mut results {
                        if let Some(previous) = self.search_results.iter().find(|previous| {
                            previous.verified_at > 0 && same_search_candidate(candidate, previous)
                        }) {
                            *candidate = previous.clone();
                        }
                    }
                    self.search_next_pages = outcomes
                        .iter()
                        .filter_map(|outcome| {
                            if !outcome.success {
                                Some((outcome.platform, 1))
                            } else if outcome.candidates > 0 {
                                Some((outcome.platform, 2))
                            } else {
                                None
                            }
                        })
                        .collect();
                    self.search_has_more = done && !self.search_next_pages.is_empty();
                    self.search_results = results;
                    self.search_outcomes = outcomes;
                    self.search_caption = search_all_caption(&query, &self.search_outcomes, total);
                    if !done {
                        let received = self.search_outcomes.len();
                        self.set_status(
                            format!("已显示 {received} 个平台的查询结果，正在等待其余平台…"),
                            false,
                        );
                        continue;
                    }
                    let empty = self.search_results.is_empty();
                    let douyin_blocked = self
                        .search_outcomes
                        .iter()
                        .any(|outcome| !outcome.success && outcome.platform == Platform::Douyin);
                    let douyin_empty = self.search_outcomes.iter().any(|outcome| {
                        outcome.platform == Platform::Douyin
                            && outcome.success
                            && outcome.candidates == 0
                    });
                    self.set_status(
                        if douyin_blocked {
                            "抖音查询受阻（可能需要登录或网页验证），其他平台结果已保留；可点击“抖音网页辅助”在本程序独立浏览器完成验证后重试。"
                        } else if douyin_empty {
                            "抖音本次返回空结果（可能限流或登录失效）；其他平台结果已保留，可点“刷新结果”重试或使用“抖音网页辅助”。"
                        } else if blocked > 0 {
                            "部分平台查询受阻，其他平台结果已保留；受阻平台可单独重试。"
                        } else if empty && any_cached {
                            "已读取近期缓存，但没有候选；可刷新结果重新检索。"
                        } else if empty {
                            "本次没有返回可用候选；可修改线索或刷新结果重试。"
                        } else {
                            "跨平台查询完成，请核对同名账号与房间。"
                        },
                        false,
                    );
                }
                Event::SearchMore {
                    id,
                    page,
                    requested_pages,
                    responses,
                } => {
                    if id != self.search_generation {
                        continue;
                    }
                    self.search_cancel = None;
                    self.searching = false;
                    self.clear_lookup_selection();
                    let mut rows = Vec::new();
                    let mut errors = 0;
                    for (platform, result) in responses {
                        let Some(&requested) = requested_pages.get(&platform) else {
                            continue;
                        };
                        match result {
                            Ok(mut page_rows) => {
                                self.search_page = self.search_page.max(requested);
                                if page_rows.is_empty() || requested >= 20 {
                                    self.search_next_pages.remove(&platform);
                                } else {
                                    self.search_next_pages.insert(platform, requested + 1);
                                }
                                rows.append(&mut page_rows);
                            }
                            Err(_) => {
                                // Retry this platform's exact failed page. A successful
                                // peer must not advance its cursor and skip candidates.
                                self.search_next_pages.insert(platform, requested);
                                errors += 1;
                            }
                        }
                    }
                    let returned = rows.len();
                    let added = crate::search::append_candidates(&mut self.search_results, rows);
                    self.search_has_more =
                        !self.search_next_pages.is_empty() && self.search_results.len() < 400;
                    self.search_caption = format!(
                        "已加载至第{}页 · {}个候选",
                        self.search_page,
                        self.search_results.len()
                    );
                    self.set_status(
                        format!(
                            "第{page}页新增{added}个候选；{errors}个平台未完成。{}",
                            if errors > 0 {
                                "受阻平台下次重试原页。"
                            } else if returned == 0 {
                                "平台未返回更多结果。"
                            } else {
                                "新候选仍须平台核验。"
                            }
                        ),
                        errors > 0,
                    );
                }
                Event::ShareResolved { id, result } => {
                    if id != self.search_generation {
                        continue;
                    }
                    self.searching = false;
                    match result {
                        Ok(candidate) => {
                            // The resolved link is one exact account/room; the
                            // visible scope follows it so later actions (verify,
                            // add, play) address the same platform.
                            if self.page == Page::Lookup {
                                self.platform = candidate.platform;
                            } else {
                                self.lookup_draft_platform = Some(candidate.platform);
                            }
                            self.search_all = false;
                            self.clear_lookup_selection();
                            self.lookup_filter = None;
                            self.search_results = vec![candidate.clone()];
                            self.search_outcomes.clear();
                            self.search_cached_at = None;
                            self.search_has_more = false;
                            self.search_caption = format!(
                                "抖音分享链接 · {} · 需平台核验",
                                if candidate.room.is_empty() {
                                    "账号，房间待解析".to_owned()
                                } else {
                                    format!("房间 {}", candidate.room)
                                }
                            );
                            if self.page == Page::Lookup {
                                self.set_status(
                                    "分享链接已解析为抖音候选；选中完成平台核验后才能收藏。",
                                    false,
                                );
                            }
                        }
                        Err(error) => {
                            self.search_caption = "抖音分享链接解析失败，请检查链接后重试。".into();
                            if self.page == Page::Lookup {
                                self.set_status(format!("分享链接解析未完成：{error}"), true);
                            }
                        }
                    }
                }
                Event::Verification {
                    id,
                    selected,
                    result,
                } => {
                    if id != self.verification_generation {
                        continue;
                    }
                    self.verification_pending = false;
                    match result.and_then(|verified| {
                        apply_verified_candidate(
                            &mut self.search_results,
                            &selected,
                            verified.clone(),
                        )
                        .map_err(|error| format!("{error:#}"))?;
                        self.sync_ai_candidate(&selected, &verified);
                        Ok((verified.room, verified.platform, verified.avatar_url))
                    }) {
                        Ok((room, platform, avatar_url)) => {
                            // A direct link starts with a generic room/account label.
                            // Update the default after verification, but keep an edited alias.
                            if self.lookup_favorite_name == selected.name
                                && let Some(candidate) = self.selected_lookup_candidate()
                                && !candidate.name.trim().is_empty()
                            {
                                self.lookup_favorite_name = candidate.name.clone();
                            }
                            // Verification enriched the candidate with its real room
                            // and avatar URL; keep the latter in the avatar index so
                            // the favourites card can use it after a restart.
                            if let Some(url) = avatar_url.as_deref() {
                                let _ = self.avatar_service.remember(platform, &room, url);
                            }
                            if self.page == Page::Lookup {
                                self.set_status(
                                    format!(
                                        "账号与直播间核验完成：房间 {room}。可填入播放栏或加入收藏。"
                                    ),
                                    false,
                                );
                            }
                        }
                        Err(error) if self.page == Page::Lookup => {
                            self.set_status(format!("核验未完成，已保留所选账号：{error}"), true)
                        }
                        Err(_) => {}
                    }
                }
                Event::Login {
                    id,
                    platform,
                    update,
                } => {
                    if id != self.login_generation {
                        continue;
                    }
                    match update {
                        LoginUpdate::Qr(payload) => match accounts::qr_image(&payload) {
                            Ok(image) => self.login_image = Some(image),
                            Err(error) => {
                                self.login_message = format!("二维码显示失败：{error}");
                                if let Some(cancel) = &self.login_cancel {
                                    cancel.cancel()
                                }
                            }
                        },
                        LoginUpdate::Progress(message) => self.login_message = message,
                        LoginUpdate::BrowserRows {
                            search_id,
                            search_text,
                            rows,
                        } => {
                            self.web_assist_pending = false;
                            if search_id != self.search_generation
                                || self.search_input.trim() != search_text
                            {
                                continue;
                            }
                            let count = rows.len();
                            if count > 0 {
                                self.clear_lookup_selection();
                                self.search_results
                                    .retain(|row| row.platform != Platform::Douyin);
                                self.search_results.extend(rows);
                                self.lookup_filter = None;
                            }
                            self.search_caption = format!("抖音网页搜索 · {count} 个候选");
                        }
                        LoginUpdate::DouyinSavedStamp(stamp) => {
                            if platform == Platform::Douyin
                                && let Some(pending) = self.verification_return.as_mut()
                                && pending.generation == id
                            {
                                pending.stamp = stamp;
                            }
                        }
                        LoginUpdate::Saved(health) => {
                            self.search_cache.clear();
                            if self.searching {
                                self.cancel_search();
                            }
                            self.login_health.insert(platform, health.clone());
                            self.health_attempts.insert(platform, health.checked_at);
                            self.send_store(StoreAction::Refresh);
                        }
                        LoginUpdate::Health { health, stamp } => {
                            if stamp != credential_stamp(&self.snapshot.root, platform) {
                                // Discard the following Done as well. Its text reports
                                // the previous account's result, even after logout.
                                self.cancel_login();
                                self.login_health.remove(&platform);
                                self.health_attempts.remove(&platform);
                                self.login_message = format!(
                                    "{} 的凭据已更换或移除，已丢弃旧检查结果。",
                                    platform.label()
                                );
                                self.set_status(self.login_message.clone(), false);
                                self.send_store(StoreAction::Refresh);
                                continue;
                            }
                            let health = health.carry_verified(self.login_health.get(&platform));
                            self.login_message =
                                format!("{}：{}", platform.label(), health.label());
                            self.health_attempts.insert(platform, health.checked_at);
                            self.login_health.insert(platform, health);
                            self.send_store(StoreAction::Refresh);
                        }
                        LoginUpdate::Done { message, error } => {
                            self.login_busy = false;
                            self.finish_verification_return(id, platform, error);
                            self.login_active = None;
                            self.login_qr = None;
                            self.login_image = None;
                            self.login_message = message.clone();
                            self.set_status(message, error);
                            self.send_store(StoreAction::Refresh);
                            let assist = self.web_assist_pending;
                            self.web_assist_pending = false;
                            if web_assist_refresh_allowed(assist, error, platform) {
                                // Captured Douyin cookies change which queries can
                                // succeed; old cached candidates must not outlive the
                                // new session. The search page consumes this flag and
                                // re-runs the current keyword.
                                self.search_cache.clear();
                                self.search_refresh_after_login = true;
                                self.login_message =
                                    "抖音网页辅助完成，正在用当前关键词重新查询…".into();
                            }
                        }
                    }
                }
                Event::Badge { key, result } => {
                    self.apply_badge_result(key, result);
                }
                Event::LookupAvatar { url, result } => {
                    self.apply_lookup_avatar(url, result);
                }
                Event::Health {
                    generation,
                    platform,
                    stamp,
                    result,
                } => {
                    // A newer user login or a newer automatic check owns the busy
                    // flag and cancellation handle; a stale result must not clear
                    // either of them before the generation comparison.
                    if generation != self.health_generation {
                        continue;
                    }
                    let cancelled = self
                        .health_cancel
                        .as_ref()
                        .is_some_and(|cancel| cancel.is_cancelled());
                    self.health_busy = false;
                    self.health_cancel = None;
                    self.health_attempts.insert(platform, health_now());
                    // The stored credential may have been replaced or removed while
                    // this request was in flight; its answer describes the old login
                    // and must never revive an outdated status.
                    let current_stamp = credential_stamp(&self.snapshot.root, platform);
                    let credentials_changed = stamp != current_stamp;
                    let credentials_removed =
                        stamp.is_some() && !self.snapshot.credentials.imported_for(platform);
                    if credentials_changed || credentials_removed {
                        self.login_health.remove(&platform);
                        self.health_attempts.remove(&platform);
                        self.send_store(StoreAction::Refresh);
                        if !self.login_busy && !cancelled {
                            self.login_message = format!(
                                "{} 的凭据已更换或移除，已丢弃旧检查结果。",
                                platform.label()
                            );
                        }
                        continue;
                    }
                    match result {
                        Ok(health) => {
                            let previous = self.login_health.get(&platform).cloned();
                            let health = health.carry_verified(previous.as_ref());
                            if health.state != login::HealthState::Valid
                                && health.verified_at > 0
                                && !self.login_busy
                                && !cancelled
                            {
                                self.login_message = format!(
                                    "{}：{}；上次明确有效：{}",
                                    platform.label(),
                                    health.current_label(health_now()),
                                    login::time_text(health.verified_at)
                                );
                            }
                            self.login_health.insert(platform, health);
                        }
                        Err(error) if !self.login_busy && !cancelled => {
                            self.login_message =
                                format!("{} 登录状态自动检查未完成：{error}", platform.label());
                        }
                        Err(_) => {}
                    }
                }
            }
        }
    }

    /// Drops a platform's confirmed login state after its stored credentials were
    /// imported or removed. Any in-flight automatic check is cancelled and its
    /// result invalidated; the next accounts-page visit may check the new state.
    fn invalidate_login_health(&mut self, platform: Platform) {
        self.login_health.remove(&platform);
        self.health_attempts.remove(&platform);
        self.health_generation = self.health_generation.wrapping_add(1);
        if let Some(cancel) = self.health_cancel.take() {
            cancel.cancel();
        }
        self.health_busy = false;
    }

    /// Queue one storage action. Returns false when the worker is gone, so a
    /// caller that owns visible feedback (for example the AI dialog) can show
    /// the failure instead of only relying on the footer status line.
    fn send_store(&mut self, action: StoreAction) -> bool {
        let exiting = if let StoreAction::AccountLogout(platform) = &action {
            if self.account_exit_pending.contains(platform) {
                self.set_status("该平台的退出操作正在进行。", false);
                return false;
            }
            if self
                .login_active
                .is_some_and(|(active, _)| active == *platform)
            {
                self.cancel_login();
            }
            Some(*platform)
        } else {
            None
        };
        if let StoreAction::CredentialImport(platform, _) | StoreAction::AccountLogout(platform) =
            &action
        {
            if *platform == Platform::Douyin {
                self.verification_return = None;
            }
            self.invalidate_login_health(*platform);
            self.search_cache.clear();
            self.cancel_search();
        }
        match self.store_sender.send(action) {
            Ok(()) => {
                self.storage_pending += 1;
                if let Some(platform) = exiting {
                    self.account_exit_pending.insert(platform);
                    if !self.login_busy {
                        // Don't keep a previous "login saved" banner after logout.
                        self.login_message.clear();
                    }
                }
                true
            }
            Err(_) => {
                self.set_status("数据工作线程已退出，请重新打开程序后重试。", true);
                false
            }
        }
    }

    fn current_target(&self) -> Result<Target> {
        target_from_input(&self.room_input, self.platform, self.quality)
    }

    fn play_current(&mut self, context: &egui::Context) {
        match self.current_target() {
            Ok(target) => self.start_playback(target, context),
            Err(error) => {
                let message =
                    room_input_hint(&self.room_input, self.platform, &format!("{error:#}"));
                self.set_status(message, true);
            }
        }
    }

    fn start_playback(&mut self, target: Target, context: &egui::Context) {
        self.start_room(target, self.player, None, context);
    }

    /// Shared launch path for the current preferences and for "重新打开", which
    /// reuses the original player and buffer preference instead of current UI state.
    fn start_playback_with(
        &mut self,
        target: Target,
        player: Player,
        settings: Settings,
        context: &egui::Context,
    ) {
        if self.player_setup_for_room.is_some() {
            return;
        }
        let path_error = playback::find_player(player, &settings).err();
        let launch = SessionLaunch { player, settings };
        if let Some(error) = path_error {
            self.offer_player_setup(target, launch, error.to_string());
        } else {
            self.start_ready_playback(target, launch);
        }
        context.request_repaint();
    }

    fn start_ready_playback(&mut self, target: Target, mut launch: SessionLaunch) {
        launch.settings.playback.favorite_title = self
            .snapshot
            .favorites
            .iter()
            .find(|favorite| crate::core::same_room(&favorite.target, &target))
            .map(|favorite| favorite.name.trim().to_owned())
            .filter(|name| !name.is_empty());
        // Swallow only a duplicate gesture while the original launch is
        // still pending. Other players, qualities and explicit reopens work.
        if let Some((at, id)) = &self.recent_start
            && at.elapsed() < Duration::from_millis(450)
            && let Some(first) = self.session_launch.get(id)
            && first.player == launch.player
            && first.settings == launch.settings
            && let Some(snapshot) = self.sessions.snapshot(id)
            && snapshot.target == target
            && (snapshot.phase.can_cancel() || snapshot.phase == SessionPhase::AwaitingMedia)
        {
            return;
        }
        self.request_room_badge(&target);
        let overlay_enabled = launch.settings.overlay.enabled && launch.settings.auto_start;
        let result = CookieVault::open(self.snapshot.root.join("credentials")).and_then(|vault| {
            self.sessions.start(
                target.clone(),
                launch.player,
                launch.settings.clone(),
                Some(vault),
            )
        });
        match result {
            Ok(id) => {
                self.verification_return = None;
                self.verification_notice = None;
                self.recent_start = Some((std::time::Instant::now(), id.clone()));
                self.session_overlay.insert(id.clone(), overlay_enabled);
                self.session_launch.insert(id.clone(), launch);
                self.set_status(
                    format!(
                        "正在启动 {} {}，可在播放页或观看会话页取消；会话编号已记录。",
                        target.platform.label(),
                        target.room
                    ),
                    false,
                );
            }
            Err(error) => self.set_status(format!("无法创建播放会话：{error:#}"), true),
        }
    }

    fn add_current_favorite(&mut self) {
        match self.current_target() {
            Ok(target) => {
                let name = self
                    .snapshot
                    .favorites
                    .iter()
                    .find(|entry| crate::core::same_room(&entry.target, &target))
                    .map(|entry| entry.name.clone())
                    .or_else(|| {
                        self.snapshot
                            .history
                            .iter()
                            .find(|entry| crate::core::same_room(&entry.target, &target))
                            .map(|entry| entry.name.clone())
                    })
                    .unwrap_or_else(|| target.to_string());
                self.favorite_editor = Some(Favorite { name, target });
            }
            Err(error) => self.set_status(format!("不能收藏这个输入：{error:#}"), true),
        }
    }

    fn fill_room_input(&mut self, target: &Target) {
        // A room recalled from another page may not belong to the selected
        // favorites tab. Keep its site explicit without changing the grid.
        let default = self.favorite_view.platform.unwrap_or(target.platform);
        self.favorite_view.filled_platform = Some(target.platform);
        self.room_draft_platform = (self.page != Page::Favorites).then_some(default);
        self.platform = if self.page == Page::Favorites {
            default
        } else {
            target.platform
        };
        self.room_input = if default == target.platform {
            target.room.clone()
        } else {
            target.to_string()
        };
    }

    fn set_launch_target(&mut self, target: &Target) {
        self.fill_room_input(target);
        self.quality = self
            .favorite_view
            .explicit_quality
            .unwrap_or(target.quality);
        self.favorite_selected = self
            .snapshot
            .favorites
            .iter()
            .position(|favorite| crate::core::same_room(&favorite.target, target));
    }

    fn fill_room(&mut self, name: &str, target: &Target) {
        self.show_page(Page::Favorites);
        self.set_launch_target(target);
        self.request_room_badge(target);
        self.set_status(
            format!(
                "已填入 {} · {}，回车按房间偏好打开，Shift+回车用 PotPlayer。",
                target.platform.label(),
                name
            ),
            false,
        );
    }

    fn clear_lookup_selection(&mut self) {
        self.verification_generation = self.verification_generation.wrapping_add(1);
        self.verification_pending = false;
        self.lookup_selected = None;
        self.lookup_source = None;
        self.lookup_favorite_name.clear();
    }

    fn select_lookup_candidate(&mut self, index: usize) {
        if self.lookup_selected != Some(index) {
            self.verification_generation = self.verification_generation.wrapping_add(1);
            self.verification_pending = false;
            self.lookup_source = None;
            self.lookup_favorite_name = self
                .search_results
                .get(index)
                .map(|row| row.name.clone())
                .unwrap_or_default();
        }
        self.lookup_selected = Some(index);
    }

    fn selected_lookup_candidate(&self) -> Option<&platforms::LookupCandidate> {
        self.lookup_selected
            .and_then(|index| self.search_results.get(index))
            .filter(|candidate| {
                self.lookup_filter
                    .is_none_or(|platform| platform == candidate.platform)
            })
    }

    fn verified_lookup_target(&self) -> Option<Target> {
        let candidate = self.selected_lookup_candidate()?;
        if self.verification_pending || candidate.verified_at == 0 {
            return None;
        }
        Target::new(candidate.platform, candidate.room.clone()).ok()
    }

    fn lookup_can_add(&self) -> bool {
        !self.searching && self.storage_pending == 0 && self.verified_lookup_target().is_some()
    }

    fn cancel_search(&mut self) {
        self.clear_lookup_selection();
        self.search_generation = self.search_generation.wrapping_add(1);
        if self.searching && self.search_results.is_empty() {
            self.search_caption = "查询已取消。".into();
        }
        self.searching = false;
        self.verification_pending = false;
        self.search_batch = None;
        if let Some(cancel) = self.search_cancel.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.ai_cancel.take() {
            cancel.cancel();
        }
        self.ai_busy = false;
    }

    /// Show one directly-classified lookup input (official link/account page) as
    /// the only candidate. It stays unverified, so the add-favourite gate and the
    /// platform verification flow behave exactly like a native search row.
    fn show_lookup_input_candidate(&mut self, candidate: platforms::LookupCandidate) {
        self.search_generation = self.search_generation.wrapping_add(1);
        if let Some(cancel) = self.ai_cancel.take() {
            cancel.cancel();
        }
        self.ai_busy = false;
        self.ai_result = None;
        self.searching = false;
        self.verification_pending = false;
        self.search_batch = None;
        self.search_results = vec![candidate.clone()];
        self.lookup_filter = None;
        self.search_outcomes.clear();
        self.search_cached_at = None;
        self.search_has_more = false;
        self.search_page = 1;
        self.search_next_pages.clear();
        self.search_page_query = None;
        self.platform = candidate.platform;
        self.search_all = false;
        self.search_caption = format!(
            "{} · {} · 需平台核验",
            candidate.platform.label(),
            if candidate.room.is_empty() {
                "账号线索，房间待解析".to_owned()
            } else {
                format!("房间 {}", candidate.room)
            }
        );
        self.set_status(
            if candidate.room.is_empty() {
                "已识别官方账号页：选中候选核验直播间归属；核验前不能收藏或播放。"
            } else {
                "已识别官方直播间：选中候选完成平台核验后才能收藏或播放。"
            },
            false,
        );
    }

    /// Resolve a pasted Douyin short share link with bounded, cookie-free
    /// redirects; the completion event feeds one exact account/room candidate.
    fn start_share_resolution(&mut self, url: String, context: &egui::Context) {
        self.search_generation = self.search_generation.wrapping_add(1);
        if let Some(cancel) = self.ai_cancel.take() {
            cancel.cancel();
        }
        self.ai_busy = false;
        self.ai_result = None;
        self.verification_pending = false;
        self.search_batch = None;
        self.searching = true;
        self.search_results.clear();
        self.search_outcomes.clear();
        self.search_cached_at = None;
        self.search_has_more = false;
        self.search_page = 1;
        self.search_next_pages.clear();
        self.search_page_query = None;
        self.search_caption = "正在解析抖音分享链接…".into();
        self.set_status(
            "正在解析抖音分享链接（只跟随抖音官方跳转，不发送 Cookie）…",
            false,
        );
        let id = self.search_generation;
        let sender = self.event_sender.clone();
        let context = context.clone();
        thread::spawn(move || {
            let result =
                crate::search::resolve_douyin_share(&url).map_err(|error| format!("{error:#}"));
            let _ = sender.send(Event::ShareResolved { id, result });
            context.request_repaint();
        });
    }

    fn start_search(&mut self, context: &egui::Context, refresh: bool) {
        self.cancel_search();
        self.search_page = 1;
        self.search_next_pages.clear();
        self.search_has_more = false;
        let previous_query = self.search_page_query.take();
        // Pasted official links, account pages/uids and Douyin share copy are
        // classified before the nickname search, mirroring the legacy SearchCore
        // direct/uid/share branches. Every candidate they produce still has to
        // pass the platform verification gate before it can be favourited.
        match crate::search::classify_lookup_input(
            &self.search_input,
            self.platform,
            self.search_all,
        ) {
            Ok(Some(crate::search::LookupInput::Room(candidate)))
            | Ok(Some(crate::search::LookupInput::Account(candidate))) => {
                self.show_lookup_input_candidate(candidate);
                return;
            }
            Ok(Some(crate::search::LookupInput::DouyinHandle(handle))) => {
                // A Douyin handle is a platform-search keyword, not an invented
                // room: search it on Douyin even when "全部平台" was selected.
                self.search_all = false;
                self.platform = Platform::Douyin;
                self.search_input = handle;
            }
            Ok(Some(crate::search::LookupInput::Share(url))) => {
                self.start_share_resolution(url, context);
                return;
            }
            Ok(None) => {}
            Err(error) => {
                self.set_status(format!("{error:#}"), true);
                return;
            }
        }
        let query = crate::search::SearchQuery::new(
            &self.search_input,
            &self.search_game,
            &self.search_identity,
            &self.search_alias,
        );
        if query.is_empty() || query.platform_terms().chars().count() > 200 {
            self.set_status("请输入 1–200 字的主播昵称，或补充外号/曾用名。", true);
            return;
        }
        // Result filters apply to one query. A refresh of the same all-platform
        // list can keep its filter, but a different scope must show its own rows.
        if !refresh
            || !self.search_all
            || !matches!(previous_query, Some((previous, true, _)) if previous == query)
        {
            self.lookup_filter = None;
        }
        self.search_page_query = Some((query.clone(), self.search_all, self.platform));
        self.search_generation = self.search_generation.wrapping_add(1);
        if let Some(cancel) = self.ai_cancel.take() {
            cancel.cancel();
        }
        self.ai_busy = false;
        self.ai_result = None;
        // A cache hit also supersedes any verification from the previous query.
        self.verification_pending = false;
        let id = self.search_generation;
        let platform = self.platform;
        let scope = if self.search_all {
            "all".to_owned()
        } else {
            platform.to_string()
        };
        let now = health_now();
        let key = query.cache_key(&scope);
        if refresh {
            self.search_cache.remove(&key);
        } else if let Some(hit) = self.search_cache.get(&key, now) {
            let mut candidates = hit.candidates.clone();
            crate::search::rank_candidates(&mut candidates, &query, self.search_all);
            let at = hit.searched_at;
            self.searching = false;
            self.search_has_more = !candidates.is_empty();
            self.search_next_pages = if self.search_all {
                Platform::ALL
                    .into_iter()
                    .map(|platform| (platform, 2))
                    .collect()
            } else if candidates.is_empty() {
                BTreeMap::new()
            } else {
                BTreeMap::from([(platform, 2)])
            };
            self.search_results = candidates;
            self.search_outcomes.clear();
            self.search_cached_at = Some(at);
            self.search_caption = search_caption(
                if self.search_all {
                    "全部平台"
                } else {
                    platform.label()
                },
                &query,
                self.search_results.len(),
                Some(at),
            );
            self.set_status(
                format!(
                    "已读取近期搜索缓存（原检索时间 {}）；点击“刷新结果”可重新检索，结果仍需平台核验。",
                    search_time_text(at)
                ),
                false,
            );
            return;
        }
        self.searching = true;
        self.verification_pending = false;
        self.search_results.clear();
        self.search_outcomes.clear();
        self.search_cached_at = None;
        self.search_caption = format!(
            "正在搜索 {} · “{}”…",
            if self.search_all {
                "全部平台"
            } else {
                platform.label()
            },
            query.text()
        );
        self.set_status("正在查询平台公开搜索接口…", false);
        let root = self.snapshot.root.clone();
        let cancel = login::Cancellation::new();
        self.search_cancel = Some(cancel.clone());
        if self.search_all {
            let cached: BTreeMap<_, _> = if refresh {
                BTreeMap::new()
            } else {
                Platform::ALL
                    .into_iter()
                    .filter_map(|platform| {
                        let key = query.cache_key(&platform.to_string());
                        self.search_cache
                            .get(&key, now)
                            .map(|hit| (platform, (hit.candidates.clone(), hit.searched_at)))
                    })
                    .collect()
            };
            let missing: Vec<_> = Platform::ALL
                .into_iter()
                .filter(|platform| !cached.contains_key(platform))
                .collect();
            let show_cache = !cached.is_empty();
            self.search_batch = Some(SearchBatch {
                cached,
                fresh: BTreeMap::new(),
            });
            if show_cache {
                let _ = self.event_sender.send(Event::SearchAll {
                    id,
                    query: query.clone(),
                    responses: Vec::new(),
                });
                context.request_repaint();
            }
            for platform in missing {
                let sender = self.event_sender.clone();
                let repaint = context.clone();
                let task_root = root.clone();
                let task_query = query.clone();
                let task_cancel = cancel.clone();
                if !self.search_workers.submit(move || {
                    if task_cancel.is_cancelled() {
                        return;
                    }
                    let result =
                        run_platform_query(&task_root, platform, &task_query, 1, &task_cancel);
                    if !task_cancel.is_cancelled() {
                        let _ = sender.send(Event::SearchAll {
                            id,
                            query: task_query,
                            responses: vec![(platform, result)],
                        });
                        repaint.request_repaint();
                    }
                }) {
                    let _ = self.event_sender.send(Event::SearchAll {
                        id,
                        query: query.clone(),
                        responses: vec![(platform, Err("平台查询队列繁忙，可稍后刷新。".into()))],
                    });
                    context.request_repaint();
                }
            }
        } else {
            let sender = self.event_sender.clone();
            let repaint = context.clone();
            let task_key = key.clone();
            let task_query = query.clone();
            if !self.search_workers.submit(move || {
                if cancel.is_cancelled() {
                    return;
                }
                let result = run_platform_query(&root, platform, &task_query, 1, &cancel);
                if !cancel.is_cancelled() {
                    let _ = sender.send(Event::Search {
                        id,
                        platform,
                        query: task_query,
                        key: task_key,
                        result,
                    });
                    repaint.request_repaint();
                }
            }) {
                self.searching = false;
                self.search_cancel = None;
                self.search_caption = "平台查询队列繁忙，请稍后刷新。".into();
                self.set_status("平台查询队列繁忙，可稍后刷新。", true);
            }
        }
    }

    fn search_can_load_more(&self) -> bool {
        !self.searching
            && self.search_has_more
            && !self.search_next_pages.is_empty()
            && self
                .search_page_query
                .as_ref()
                .is_some_and(|(query, all, platform)| {
                    *all == self.search_all
                        && (*all || *platform == self.platform)
                        && *query
                            == crate::search::SearchQuery::new(
                                &self.search_input,
                                &self.search_game,
                                &self.search_identity,
                                &self.search_alias,
                            )
                })
    }

    fn search_next_page(&mut self, context: &egui::Context) {
        if !self.search_can_load_more() {
            return;
        }
        let Some((query, _, _)) = self.search_page_query.clone() else {
            return;
        };
        self.cancel_search();
        let id = self.search_generation;
        let requested_pages = self.search_next_pages.clone();
        let page = requested_pages.values().copied().max().unwrap_or(1);
        self.searching = true;
        self.set_status(format!("正在加载第{page}页…"), false);
        let root = self.snapshot.root.clone();
        let cancel = login::Cancellation::new();
        self.search_cancel = Some(cancel.clone());
        let responses = Arc::new(std::sync::Mutex::new(Vec::new()));
        for (&platform, &requested_page) in &requested_pages {
            let sender = self.event_sender.clone();
            let repaint = context.clone();
            let task_root = root.clone();
            let task_query = query.clone();
            let task_cancel = cancel.clone();
            let pages = requested_pages.clone();
            let received = Arc::clone(&responses);
            let complete = move |result| {
                let mut received = received
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                received.push((platform, result));
                if received.len() == pages.len() {
                    let _ = sender.send(Event::SearchMore {
                        id,
                        page,
                        requested_pages: pages,
                        responses: std::mem::take(&mut *received),
                    });
                    repaint.request_repaint();
                }
            };
            let fallback = complete.clone();
            if !self.search_workers.submit(move || {
                if task_cancel.is_cancelled() {
                    return;
                }
                let result = run_platform_query(
                    &task_root,
                    platform,
                    &task_query,
                    requested_page,
                    &task_cancel,
                );
                if !task_cancel.is_cancelled() {
                    complete(result);
                }
            }) {
                fallback(Err("平台查询队列繁忙，可稍后刷新。".into()));
            }
        }
    }

    // The research panel and the main list expose the same verification
    // action. Mirror updates only for an exact match, never a namesake.
    fn sync_ai_candidate(
        &mut self,
        previous: &platforms::LookupCandidate,
        current: &platforms::LookupCandidate,
    ) {
        if let Some(research) = &mut self.ai_result
            && let Some(row) = research
                .candidates
                .iter_mut()
                .find(|row| **row == *previous)
        {
            *row = current.clone();
        }
    }

    fn start_verification(
        &mut self,
        selected: platforms::LookupCandidate,
        context: &egui::Context,
    ) {
        if self.verification_pending {
            return;
        }
        let Some(candidate) = self.search_results.iter_mut().find(|row| **row == selected) else {
            self.set_status("候选已变化，请从当前结果中选择账号核验。", true);
            return;
        };
        candidate.verified_at = 0;
        candidate.verification_note.clear();
        let current = candidate.clone();
        self.sync_ai_candidate(&selected, &current);
        let selected = current;
        self.verification_pending = true;
        self.set_status(format!("正在核验 {} 的账号与直播间…", selected.name), false);
        self.verification_generation = self.verification_generation.wrapping_add(1);
        let id = self.verification_generation;
        let root = self.snapshot.root.clone();
        let sender = self.event_sender.clone();
        let context = context.clone();
        thread::spawn(move || {
            let result = CookieVault::open(root.join("credentials"))
                .and_then(|vault| platforms::verify_authenticated(&selected, &vault))
                .map_err(|error| format!("{error:#}"));
            let _ = sender.send(Event::Verification {
                id,
                selected,
                result,
            });
            context.request_repaint();
        });
    }
}

impl Launcher {
    /// Select a page by its stable key for the ui-shot diagnostic. Unknown keys
    /// return false so the caller reports them instead of guessing a page.
    #[allow(dead_code)]
    pub(super) fn shot_select_page(&mut self, key: &str) -> bool {
        match Page::from_key(key) {
            Some(page) => {
                self.page = page;
                true
            }
            None => false,
        }
    }
}

impl eframe::App for Launcher {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let context = ui.ctx();
        // The screenshot driver is temporarily moved out of self so it can
        // receive a mutable launcher without aliasing the field it lives in.
        if self.updater.enabled {
            let (close, notice) = self.updater.poll(&self.snapshot.root, || {
                !self.login_busy
                    && !self.tool_setup_busy
                    && self.storage_pending == 0
                    && !self.data_cleanup_pending
                    && !self.favorites_export_pending
                    && self
                        .sessions
                        .snapshots()
                        .iter()
                        .all(|s| s.phase.is_terminal())
            });
            if let Some(text) = notice {
                self.set_status(text, false);
            }
            if close {
                context.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            context.request_repaint_after(std::time::Duration::from_secs(2));
        }
        let mut shot = self.ui_shot.take();
        if let Some(driver) = shot.as_mut() {
            driver.begin_frame(self, context);
        }
        self.render(context);
        if let Some(driver) = shot.as_mut() {
            driver.end_frame(self, context);
        }
        self.ui_shot = shot;
        if self.update_health.is_some() {
            if self.rendered_first_frame {
                if let Some((path, ticket)) = self.update_health.take() {
                    thread::spawn(move || {
                        if updater::acknowledge_health(&path, &ticket).is_ok() {
                            updater::schedule_retention();
                        }
                    });
                }
            } else {
                self.rendered_first_frame = true;
                context.request_repaint();
            }
        }
    }
}

fn same_search_candidate(a: &platforms::LookupCandidate, b: &platforms::LookupCandidate) -> bool {
    a.platform == b.platform
        && ((!a.room.is_empty() && a.room == b.room)
            || (a.profile_url.as_ref().is_some_and(|url| !url.is_empty())
                && a.profile_url == b.profile_url
                && a.name == b.name))
}

fn run_platform_query(
    root: &Path,
    platform: Platform,
    query: &crate::search::SearchQuery,
    page: u32,
    cancel: &login::Cancellation,
) -> crate::search::PlatformSearchResult {
    let query = query.platform_terms();
    let vault =
        CookieVault::open(root.join("credentials")).map_err(|error| format!("{error:#}"))?;
    let request = || {
        platforms::search_authenticated_page(platform, &query, &vault, page)
            .map_err(|error| format!("{error:#}"))
    };
    if cancel.is_cancelled() {
        return Err("已取消平台查询。".into());
    }
    let first = request();
    if platform != Platform::Douyin
        || page != 1
        || first.as_ref().is_ok_and(|rows| !rows.is_empty())
    {
        return first;
    }
    for _ in 0..7 {
        if cancel.is_cancelled() {
            return first;
        }
        thread::sleep(Duration::from_millis(50));
    }
    if cancel.is_cancelled() {
        first
    } else {
        request()
    }
}

fn target_from_input(input: &str, platform: Platform, quality: Quality) -> Result<Target> {
    let input = input.trim();
    let mut target = if input.contains(':') {
        Target::parse(input)?
    } else {
        Target::new(platform, input)?
    };
    target.quality = quality;
    Ok(target)
}

/// Shared icon for the native window and the in-app brand mark.
pub fn app_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/live-hub.png"))
        .expect("valid embedded live-hub.png")
}

pub(crate) fn install_fonts(context: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "HarmonyOS Sans SC".to_owned(),
        FontData::from_static(include_bytes!(
            "../assets/fonts/HarmonyOS_Sans_SC_Regular.ttf"
        ))
        .into(),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "HarmonyOS Sans SC".to_owned());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .push("HarmonyOS Sans SC".to_owned());
    context.set_fonts(fonts);
}

fn apply_theme(context: &egui::Context, dark: bool) {
    let mut style = egui::Style::default();
    style.visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    style.visuals.selection.bg_fill = ACCENT.gamma_multiply(0.55);
    style.visuals.hyperlink_color = ACCENT;
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 9.0);
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(15.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(12.0));
    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(22.0));
    context.set_style(style);
}

fn primary_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(
        RichText::new(text)
            .color(Color32::from_rgb(30, 24, 20))
            .strong(),
    )
    .fill(ACCENT)
    .corner_radius(8)
    .stroke(egui::Stroke::NONE)
}

fn card(ui: &mut egui::Ui, dark: bool, content: impl FnOnce(&mut egui::Ui)) {
    let width = ui.available_width();
    egui::Frame::new()
        .fill(if dark {
            Color32::from_rgb(27, 31, 40)
        } else {
            Color32::WHITE
        })
        .stroke(egui::Stroke::new(
            1.0_f32,
            if dark {
                Color32::from_rgb(41, 46, 58)
            } else {
                Color32::from_rgb(228, 231, 238)
            },
        ))
        .corner_radius(12)
        .inner_margin(18)
        .show(ui, |ui| {
            ui.set_min_width((width - 38.0).max(0.0));
            content(ui);
        });
}

fn empty_state(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.add_space(12.0);
    ui.label(RichText::new(title).size(17.0).strong());
    ui.label(RichText::new(subtitle).weak());
    ui.add_space(18.0);
}

fn quality_label(quality: Quality) -> &'static str {
    match quality {
        Quality::Best => "原画 / 最佳",
        Quality::High => "高清",
        Quality::Low => "流畅",
    }
}

fn history_time(entry: &HistoryEntry) -> String {
    entry
        .played_at
        .map(|time| {
            time.to_zoned_datetime(TimeZone::system())
                .strftime("%m-%d %H:%M")
                .to_string()
        })
        .or_else(|| entry.legacy_time.clone())
        .unwrap_or_else(|| "导入记录".into())
}

pub fn followers_text(count: u64) -> String {
    crate::search::followers_text(count)
}

/// Local display time for cached search results (seconds matter for freshness).
fn search_time_text(at: u64) -> String {
    if at == 0 {
        return "时间未知".to_owned();
    }
    Timestamp::from_second(at as i64)
        .ok()
        .map(|time| {
            time.to_zoned_datetime(TimeZone::system())
                .strftime("%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "时间未知".to_owned())
}

fn search_caption(
    scope: &str,
    query: &crate::search::SearchQuery,
    candidates: usize,
    cached_at: Option<u64>,
) -> String {
    let mut caption = format!("{scope} · “{}” · {candidates} 个候选", query.text());
    if let Some(at) = cached_at {
        caption.push_str(&format!(" · 缓存（原检索时间 {}）", search_time_text(at)));
    }
    caption
}

fn search_all_caption(
    query: &crate::search::SearchQuery,
    outcomes: &[crate::search::PlatformOutcome],
    candidates: usize,
) -> String {
    let details = outcomes
        .iter()
        .map(|outcome| {
            let state = if !outcome.success {
                "受阻".to_owned()
            } else if outcome.cached {
                format!(
                    "{}条·缓存 {}",
                    outcome.candidates,
                    search_time_text(outcome.searched_at)
                )
            } else {
                format!("{}条", outcome.candidates)
            };
            format!("{} {state}", outcome.platform.label())
        })
        .collect::<Vec<_>>()
        .join(" / ");
    format!(
        "全部平台 · “{}” · {candidates} 个候选 · {details}",
        query.text()
    )
}
fn path_text(path: &Option<PathBuf>) -> String {
    path.as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default()
}
/// Renders reserved rectangles back into the documented one-per-line text form.
pub fn reserved_areas_text(areas: &[PercentRect]) -> String {
    areas
        .iter()
        .map(|area| area.encode())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses the documented x,y,width,height lines; an invalid line rejects the
/// whole save instead of silently dropping a reserved area.
pub fn parse_reserved_areas(text: &str) -> Result<Vec<PercentRect>> {
    let mut areas = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        ensure!(
            areas.len() < PercentRect::MAX_AREAS,
            "画面安全区最多 {} 项",
            PercentRect::MAX_AREAS
        );
        let area = PercentRect::parse(line).with_context(|| {
            format!(
                "第 {} 行安全区格式无效，应为 x,y,宽,高（宽高大于 0）",
                index + 1
            )
        })?;
        areas.push(area);
    }
    Ok(areas)
}

/// Parses one-argument-per-line player flags and mirrors the store validation,
/// so an invalid draft never reaches disk.
pub fn parse_extra_args(text: &str, prefix: &str, limit: usize) -> Result<Vec<String>> {
    let mut arguments = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        ensure!(arguments.len() < limit, "播放器高级参数最多 {limit} 项");
        ensure!(
            line.starts_with(prefix) && line.len() <= 1024 && !line.chars().any(char::is_control),
            "播放器高级参数必须每项以 {prefix} 开头、不超过 1024 字节且不含控制字符"
        );
        arguments.push(line.to_owned());
    }
    Ok(arguments)
}

fn path_field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) {
    ui.label(label);
    ui.add_sized(
        [ui.available_width(), 36.0],
        egui::TextEdit::singleline(value).hint_text(hint),
    );
    ui.add_space(8.0);
}

/// Player/tool path editor with a native "浏览…" dialog, auto-detection and
/// inline validity feedback. Empty means "find automatically"; a non-empty value
/// is checked for absolute path, existence and executable-like size before save.
fn tool_path_field(
    ui: &mut egui::Ui,
    tool: file_dialog::ToolKind,
    label: &str,
    value: &mut String,
) {
    ui.label(label);
    let mut action_message: Option<(bool, String)> = None;
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 190.0).max(120.0);
        ui.add_sized(
            [width, 36.0],
            egui::TextEdit::singleline(value).hint_text(tool.hint()),
        );
        if ui
            .button("浏览…")
            .on_hover_text("用 Windows 原生文件对话框选择已安装的程序")
            .clicked()
        {
            match file_dialog::pick_executable(tool, value) {
                Some(path) => {
                    let display = path.display().to_string();
                    *value = display.clone();
                    action_message = Some((false, format!("已选择 {display}")));
                }
                None => {
                    action_message =
                        Some((false, "未选择文件（原生对话框取消或当前系统不支持）".into()));
                }
            }
        }
        if ui
            .button("自动检测")
            .on_hover_text("按程序目录、bin、PATH 与常见安装目录查找")
            .clicked()
        {
            match file_dialog::detect_tool(tool) {
                Some(path) => {
                    let display = path.display().to_string();
                    *value = display.clone();
                    action_message = Some((false, format!("已找到 {display}")));
                }
                None => {
                    action_message = Some((
                        true,
                        format!(
                            "未自动找到 {}；请用“浏览…”选择，或留空稍后自动查找",
                            tool.label()
                        ),
                    ));
                }
            }
        }
    });
    match file_dialog::path_status(tool, value) {
        Some((true, text)) => {
            ui.label(
                RichText::new(text)
                    .small()
                    .color(Color32::from_rgb(126, 201, 145)),
            );
        }
        Some((false, text)) => {
            ui.label(RichText::new(text).small().color(Color32::LIGHT_RED));
        }
        None => {
            ui.label(
                RichText::new("留空：按程序目录与 PATH 自动查找；非空必须是绝对路径且文件存在")
                    .small()
                    .weak(),
            );
        }
    }
    if let Some((error, text)) = action_message {
        ui.label(RichText::new(text).small().color(if error {
            Color32::LIGHT_RED
        } else {
            ACCENT
        }));
    }
    ui.add_space(8.0);
}

fn read_import(path: &Path) -> Result<String> {
    let file = File::open(path).context("无法打开所选 JSON 文件")?;
    let metadata = file.metadata().context("无法读取所选文件信息")?;
    ensure!(metadata.is_file(), "请选择普通 JSON 文件");
    ensure!(
        metadata.len() <= MAX_IMPORT_BYTES,
        "导入文件超过 16 MiB 限额"
    );
    let mut bytes = Vec::new();
    file.take(MAX_IMPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("读取导入文件失败")?;
    ensure!(
        bytes.len() as u64 <= MAX_IMPORT_BYTES,
        "导入文件超过 16 MiB 限额"
    );
    let text = String::from_utf8(bytes).context("导入文件必须使用 UTF-8 编码")?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

/// Reads only the isolated credential directory; never scans anywhere else.
fn credential_state(data_root: &Path) -> CredentialState {
    let vault_root = data_root.join("credentials");
    if !vault_root.is_dir() {
        // Do not create the vault just to render its status.
        return CredentialState {
            supported: cfg!(windows),
            imported: BTreeMap::new(),
            error: None,
        };
    }
    match CookieVault::open(vault_root) {
        Ok(vault) => {
            let mut imported = BTreeMap::new();
            let mut error: Option<String> = None;
            for platform in Platform::ALL {
                match vault.has_credentials(platform) {
                    Ok(flag) => {
                        imported.insert(platform, flag);
                    }
                    Err(failure) => {
                        imported.insert(platform, false);
                        error.get_or_insert_with(|| format!("{failure:#}"));
                    }
                }
            }
            CredentialState {
                supported: true,
                imported,
                error,
            }
        }
        Err(failure) => CredentialState {
            supported: cfg!(windows),
            imported: BTreeMap::new(),
            error: Some(format!("{failure:#}")),
        },
    }
}

/// Spawns the detached transparent overlay for a just-launched player.
///
/// The overlay process decides on its own whether it should become visible; the
/// launcher only creates it and reports the outcome without blocking playback.
fn launch_overlay(
    target: &Target,
    player: Player,
    player_pid: u32,
    data_root: &Path,
    mpv_state: Option<&Path>,
    room_sc: Option<ScMode>,
) -> OverlayLaunch {
    if !cfg!(windows) {
        return OverlayLaunch::UnsupportedSystem;
    }
    if !overlay_platform_supported(target.platform) {
        return OverlayLaunch::UnsupportedPlatform(target.platform);
    }
    let arguments = match overlay_arguments_with_data_root(target, player_pid, data_root) {
        Ok(arguments) => arguments,
        Err(error) => return OverlayLaunch::Failed(format!("{error:#}")),
    };
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => return OverlayLaunch::Failed(format!("无法定位当前程序：{error}")),
    };
    spawn_overlay_child(
        &executable,
        &arguments,
        player,
        mpv_state,
        player_pid,
        room_sc,
    )
}

/// Attach this mpv session's state to the overlay child without publishing
/// its path in CLI arguments, logs or serialized playback outcomes.
pub fn configure_overlay_mpv_state(
    command: &mut std::process::Command,
    player: Player,
    state: Option<&Path>,
) {
    // Never inherit a different player's session from the parent environment.
    command.env_remove(crate::overlay::ENV_MPV_STATE);
    command.env_remove(crate::overlay::ENV_ROOM_SC);
    if player == Player::Mpv
        && let Some(path) = state.filter(|path| path.is_absolute())
    {
        command.env(crate::overlay::ENV_MPV_STATE, path);
    }
}

#[cfg(windows)]
fn spawn_overlay_child(
    executable: &Path,
    arguments: &[OsString],
    player: Player,
    mpv_state: Option<&Path>,
    player_pid: u32,
    room_sc: Option<ScMode>,
) -> OverlayLaunch {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut command = Command::new(executable);
    configure_overlay_mpv_state(&mut command, player, mpv_state);
    if let Some(mode) = room_sc {
        command.env(
            crate::overlay::ENV_ROOM_SC,
            crate::overlay::room_sc_token(player_pid, mode),
        );
    }
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    match command.spawn() {
        // The overlay is independent: dropping the handle leaves it running, so
        // it survives launcher exit exactly like the external player process.
        Ok(_child) => OverlayLaunch::Launched,
        Err(error) => OverlayLaunch::Failed(format!("无法启动弹幕覆盖层进程：{error}")),
    }
}

#[cfg(not(windows))]
fn spawn_overlay_child(
    _executable: &Path,
    _arguments: &[OsString],
    _player: Player,
    _mpv_state: Option<&Path>,
    _player_pid: u32,
    _room_sc: Option<ScMode>,
) -> OverlayLaunch {
    OverlayLaunch::UnsupportedSystem
}

#[cfg(windows)]
fn open_data_folder(path: &Path) -> Result<()> {
    use std::process::{Command, Stdio};
    ensure!(path.is_dir(), "数据目录还不存在");
    Command::new("explorer.exe")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("无法启动资源管理器")?;
    Ok(())
}

#[cfg(not(windows))]
fn open_data_folder(path: &Path) -> Result<()> {
    ensure!(path.is_dir(), "数据目录还不存在");
    Err(anyhow!("当前系统没有可用的资源管理器"))
}

fn spawn_store_worker(
    mut store: Store,
    receiver: Receiver<StoreAction>,
    sender: Sender<Event>,
    context: egui::Context,
) {
    thread::spawn(move || {
        while let Ok(action) = receiver.recv() {
            let ai_settings = matches!(&action, StoreAction::SaveAi(_, _) | StoreAction::ClearAi);
            let quiet = matches!(
                &action,
                StoreAction::RecordPlay(_, _)
                    | StoreAction::SaveDarkMode(_)
                    | StoreAction::PrepareFavoritesExport(_)
            );
            let resume_room = match &action {
                StoreAction::SavePlayerPath(_, _, id) => *id,
                _ => None,
            };
            let exiting = match &action {
                StoreAction::AccountLogout(platform) => Some(*platform),
                _ => None,
            };
            let mut removed = None;
            let mut export = None;
            let result: std::result::Result<String, String> = match action {
                StoreAction::PrepareFavoritesExport(path) => {
                    // Queue the read behind pending edits. The ordered snapshot
                    // below reaches the UI before the export callback, so no
                    // stale copy is taken while the save dialog is open.
                    export = Some(match store.reload() {
                        Ok(()) if !store.favorites().is_empty() => Event::FavoritesExportReady(path),
                        Ok(()) => Event::FavoritesExport(Err("当前收藏为空，未覆盖目标文件。".into())),
                        Err(error) => Event::FavoritesExport(Err(format!("读取最新收藏失败：{error:#}"))),
                    });
                    Ok(String::new())
                }
                StoreAction::AddFavorite(name, target) => store
                    .add_favorite(name, target)
                    .map(|_| "收藏已保存。".to_owned())
                    .map_err(|error| format!("保存收藏失败：{error:#}")),
                StoreAction::SaveRoom(edit) => {
                    let saved = store.save_room_profile(*edit)
                        .map_err(|error| format!("房间设置保存失败：{error:#}"));
                    let _ = sender.send(Event::RoomProfileSaved(saved.clone()));
                    saved.map(|_| "房间设置已保存，下次打开该房间时生效。".to_owned())
                }
                StoreAction::RemoveFavorite(entry) => match store.remove_favorite_if_unchanged(&entry) {
                    Ok(true) => {
                        removed = Some(entry);
                        Ok("已移除收藏。".into())
                    }
                    Ok(false) => Err("该收藏已变更或移除，已刷新列表，请核对后重试。".into()),
                    Err(error) => Err(format!("移除收藏失败：{error:#}")),
                },
                StoreAction::RestoreFavorite(entry) => match store.restore_favorite_if_absent(entry) {
                    Ok(true) => Ok("已撤销删除并恢复收藏。".into()),
                    Ok(false) => Ok("该房间已有收藏，已保留现有名称和画质。".into()),
                    Err(error) => Err(format!("恢复收藏失败：{error:#}")),
                },
                StoreAction::SaveMulti(group) => group.save(store.root())
                    .map(|()| format!("已保存 {} 场直播。下次在多看管理中打开。", group.rooms.len()))
                    .map_err(|_| "无法保存组合，原文件已保留。请检查数据目录或已有组合。".to_owned()),
                StoreAction::RecordPlay(name, target) => store
                    .record_play(name, target)
                    .map(|_| "播放历史已更新。".to_owned())
                    .map_err(|error| format!("更新播放历史失败：{error:#}")),
                StoreAction::SavePlayerPath(tool, path, _) => store
                    .save_tool_paths([(tool, path)])
                    .map(|_| "播放器路径已保存。下次播放使用新设置。".to_owned())
                    .map_err(|error| format!("保存设置失败：{error:#}")),
                StoreAction::SaveFont(key, percent) => store.save_launcher_font(key, percent)
                    .map(|_| "界面字体设置已保存，重启启动器后生效。".to_owned())
                    .map_err(|error| format!("保存字体失败：{error:#}")),
                StoreAction::SaveAutoStart(enabled) => store.save_auto_start(enabled)
                    .map(|_| "自动带起弹幕设置已保存。".to_owned())
                    .map_err(|error| format!("保存自动弹幕设置失败：{error:#}")),
                StoreAction::SaveDarkMode(dark) => store.save_dark_mode(dark)
                    .map(|_| "界面主题已保存。".to_owned())
                    .map_err(|error| format!("保存界面主题失败：{error:#}")),
                StoreAction::SaveScMode(mode) => store.save_sc_mode(mode)
                    .map(|_| "SC 显示模式已保存。".to_owned())
                    .map_err(|error| format!("保存 SC 显示模式失败：{error:#}")),
                StoreAction::SaveEnhancement(value) => store.save_enhancement(value)
                    .map(|_| "mpv 画质增强已保存。".to_owned())
                    .map_err(|error| format!("保存画质增强失败：{error:#}")),
                StoreAction::SavePlayback(change) => store
                    .save_playback_change(change)
                    .map(|()| "播放设置已保存，将用于新会话。".to_owned())
                    .map_err(|error| format!("播放设置保存失败：{error:#}")),
                StoreAction::SaveOverlay(settings) => store
                    .save_overlay_draft(settings)
                    .map(|_| "弹幕设置已保存。".to_owned())
                    .map_err(|error| format!("弹幕设置保存失败；仍使用已保存配置：{error:#}")),
                StoreAction::ReloadOverlay => store
                    .reload()
                    .map(|_| "已重新读取弹幕与 SC 设置。".to_owned())
                    .map_err(|error| format!("弹幕设置读取失败，已保留当前编辑。{error:#}")),
                StoreAction::Import(path, kind) => read_import(&path)
                    .and_then(|json| match kind {
                        ImportKind::FavoritesOrExport => store.import_json(&json),
                        ImportKind::LegacyHistory => store.import_legacy_history_json(&json),
                    })
                    .map(|summary| {
                        format!(
                            "导入完成：新增收藏 {}，更新收藏 {}，跳过收藏 {}，新增历史 {}，跳过历史 {}。",
                            summary.favorites_added,
                            summary.favorites_updated,
                            summary.favorites_skipped,
                            summary.history_added,
                            summary.history_skipped
                        )
                    })
                    .map_err(|error| format!("导入失败：{error:#}")),
                StoreAction::CredentialImport(platform, path) => read_credential_text(&path)
                    .and_then(|text| {
                        let vault = CookieVault::open(store.root().join("credentials"))?;
                        vault.import(platform, &text)
                    })
                    .map(|()| {
                        format!(
                            "已导入 {} 凭据（Windows DPAPI 加密保存）。",
                            platform.label()
                        )
                    })
                    .map_err(|error| format!("导入凭据失败：{error:#}")),
                StoreAction::AccountLogout(platform) => (|| -> Result<String> {
                    let vault = CookieVault::open(store.root().join("credentials"))?;
                    vault.remove(platform)?;
                    let verification_retired = if platform == Platform::Douyin {
                        crate::douyin_guard::retire_logged_out_profile(&vault)?
                    } else {
                        true
                    };
                    let removed = crate::login::browser::remove_platform_profiles(
                        &store.root().join("browser-login"),
                        platform,
                    )?;
                    let name = platform.label();
                    if verification_retired {
                        Ok(format!("已退出 {name}，清理独立浏览器辅助资料目录 {removed} 个。"))
                    } else {
                        Ok(format!("已退出 {name}。验证资料正在使用，自动恢复旧登录已停用。稍后可重新退出以完成资料隔离。"))
                    }
                })().map_err(|error| format!("退出流程未全部完成：{error:#}")),
                StoreAction::SaveAi(config, mut key) => {
                    let result = crate::ai::AiVault::new(store.root().join("ai"))
                        .save(config, &key)
                        .map(|()| "AI设置已加密保存；尚未发送付费请求。".into())
                        .map_err(|e| e.to_string());
                    unsafe { key.as_bytes_mut().fill(0) };
                    result
                }
                StoreAction::ClearAi => crate::ai::AiVault::new(store.root().join("ai"))
                    .clear()
                    .map(|()| "本程序AI密钥已清除。".into())
                    .map_err(|e| e.to_string()),
                StoreAction::Refresh => store
                    .reload()
                    .map(|()| "已刷新数据与凭据状态。".to_owned())
                    .map_err(|e| format!("数据刷新失败：{e}")),
            };
            // Deliver form-specific feedback before the storage acknowledgement
            // unlocks the next save. Other actions can only update the footer.
            if ai_settings {
                let _ = sender.send(Event::AiSettingsFeedback(result.clone()));
            }
            if sender
                .send(Event::Storage {
                    snapshot: Snapshot::from_store(&store),
                    message: result,
                    quiet,
                    resume_room,
                })
                .is_err()
            {
                break;
            }
            if let Some(platform) = exiting {
                let _ = sender.send(Event::AccountLogoutFinished(platform));
            }
            if let Some(entry) = removed {
                let _ = sender.send(Event::FavoriteRemoved(entry));
            }
            if let Some(event) = export {
                let _ = sender.send(event);
            }
            context.request_repaint();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::DanmakuBehavior;

    #[test]
    fn late_ai_results_cannot_fill_a_new_query_or_clear_its_busy_state() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let context = egui::Context::default();
        let mut app = Launcher::from_context(&context, store);
        app.search_generation = 2;
        app.verification_generation = 2;
        app.ai_busy = true;
        app.verification_pending = true;
        app.room_input = "456".into();
        app.event_sender
            .send(Event::Ai {
                id: 1,
                optimize: false,
                result: Err("stale result".into()),
            })
            .unwrap();
        app.event_sender
            .send(Event::Verification {
                id: 1,
                selected: Default::default(),
                result: Ok(platforms::LookupCandidate {
                    platform: Platform::Bili,
                    room: "123".into(),
                    name: "synthetic".into(),
                    ..Default::default()
                }),
            })
            .unwrap();
        app.poll_events();
        assert!(app.ai_busy && app.verification_pending);
        assert_eq!(app.room_input, "456");
        assert!(app.ai_result.is_none());
    }

    fn synthetic_lookups(app: &mut Launcher, candidates: Vec<platforms::LookupCandidate>) {
        app.search_results = candidates;
        app.search_caption = "synthetic".into();
    }

    #[test]
    fn ai_research_candidates_become_the_visible_selectable_list() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let mut app = Launcher::from_context(&egui::Context::default(), store);
        app.search_generation = 1;
        app.ai_busy = true;
        synthetic_lookups(
            &mut app,
            vec![platforms::LookupCandidate {
                platform: Platform::Bili,
                name: "旧候选".into(),
                room: "1".into(),
                ..Default::default()
            }],
        );
        app.lookup_selected = Some(0);
        app.lookup_favorite_name = "旧名字".into();
        app.lookup_filter = Some(Platform::Bili);
        app.event_sender
            .send(Event::Ai {
                id: 1,
                optimize: false,
                result: Ok(crate::ai::ResearchResult {
                    summary: "合成摘要".into(),
                    candidates: vec![platforms::LookupCandidate {
                        platform: Platform::Douyin,
                        name: "新候选".into(),
                        room: "123456".into(),
                        profile_url: Some("https://live.douyin.com/123456".into()),
                        provider: "input".into(),
                        ..Default::default()
                    }],
                    sources: vec![crate::ai::ResearchSource {
                        title: "合成来源".into(),
                        url: "https://www.douyin.com/123456".into(),
                    }],
                    terms: vec!["合成线索".into()],
                    input_tokens: 10,
                    output_tokens: 20,
                }),
            })
            .unwrap();
        app.poll_events();
        assert!(!app.ai_busy);
        assert!(app.ai_result.is_some());
        // R04: the new AI candidates must be in the list that the page renders and
        // that clicking/verifying/adding all read from.
        assert_eq!(app.search_results.len(), 1);
        assert_eq!(app.search_results[0].room, "123456");
        assert_eq!(app.search_results[0].verified_at, 0);
        assert!(
            app.search_caption.contains("AI研究"),
            "{}",
            app.search_caption
        );
        // R05: a replaced list must not keep the previous index/name selection.
        assert!(app.lookup_selected.is_none());
        assert!(app.lookup_favorite_name.is_empty());
        assert!(app.lookup_filter.is_none());
        assert!(!app.search_has_more);
        // R05: the favourite gate stays closed until platform verification.
        assert!(!app.lookup_can_add());
        app.select_lookup_candidate(0);
        let selected = app.search_results[0].clone();
        app.event_sender
            .send(Event::Verification {
                id: app.verification_generation,
                result: Ok(platforms::LookupCandidate {
                    name: "平台确认的名称".into(),
                    verified_at: 1,
                    ..selected.clone()
                }),
                selected,
            })
            .unwrap();
        app.poll_events();
        assert!(app.lookup_can_add());
        assert_eq!(
            app.ai_result.as_ref().unwrap().candidates,
            app.search_results
        );
    }

    #[test]
    fn an_empty_ai_re_search_keeps_the_previous_platform_results() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let mut app = Launcher::from_context(&egui::Context::default(), store);
        app.search_generation = 1;
        app.ai_busy = true;
        synthetic_lookups(
            &mut app,
            vec![platforms::LookupCandidate {
                platform: Platform::Bili,
                name: "保留".into(),
                room: "7".into(),
                ..Default::default()
            }],
        );
        app.event_sender
            .send(Event::Ai {
                id: 1,
                optimize: false,
                result: Ok(crate::ai::ResearchResult {
                    summary: "没有候选".into(),
                    candidates: Vec::new(),
                    sources: vec![crate::ai::ResearchSource {
                        title: "合成来源".into(),
                        url: "https://www.douyin.com/7".into(),
                    }],
                    terms: Vec::new(),
                    input_tokens: 1,
                    output_tokens: 1,
                }),
            })
            .unwrap();
        app.poll_events();
        assert_eq!(app.search_results.len(), 1);
        assert_eq!(app.search_results[0].room, "7");
        assert!(app.status.contains("保留"), "{}", app.status);
        assert!(
            app.status_error,
            "an empty AI answer is reported as a warning"
        );
    }

    #[test]
    fn a_second_page_appends_without_clearing_successful_results() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let mut app = Launcher::from_context(&egui::Context::default(), store);
        app.search_generation = 1;
        app.searching = true;
        app.search_page = 1;
        app.search_has_more = true;
        app.lookup_selected = Some(0);
        app.lookup_favorite_name = "旧名字".into();
        synthetic_lookups(
            &mut app,
            vec![platforms::LookupCandidate {
                platform: Platform::Huya,
                name: "第一页".into(),
                room: "196645".into(),
                ..Default::default()
            }],
        );
        app.event_sender
            .send(Event::SearchMore {
                id: 1,
                page: 2,
                requested_pages: BTreeMap::from([(Platform::Huya, 2), (Platform::Bili, 2)]),
                responses: vec![
                    (
                        Platform::Huya,
                        Ok(vec![
                            platforms::LookupCandidate {
                                platform: Platform::Huya,
                                name: "第一页重复".into(),
                                room: "196645".into(),
                                ..Default::default()
                            },
                            platforms::LookupCandidate {
                                platform: Platform::Huya,
                                name: "第二页".into(),
                                room: "290001".into(),
                                ..Default::default()
                            },
                        ]),
                    ),
                    (Platform::Bili, Err("合成平台受阻".into())),
                ],
            })
            .unwrap();
        app.poll_events();
        assert!(!app.searching);
        assert_eq!(app.search_page, 2);
        assert_eq!(app.search_next_pages.get(&Platform::Bili), Some(&2));
        assert_eq!(app.search_next_pages.get(&Platform::Huya), Some(&3));
        // Successful peers stay; the duplicate row is dropped; a failed platform
        // is reported instead of clearing the page.
        assert_eq!(app.search_results.len(), 2);
        assert_eq!(app.search_results[1].room, "290001");
        assert!(app.status.contains("平台未完成"), "{}", app.status);
        assert!(!app.lookup_selected.is_some());
        assert!(app.lookup_favorite_name.is_empty());
        // A fully failed page keeps the same page retryable.
        app.event_sender
            .send(Event::SearchMore {
                id: 1,
                page: 3,
                requested_pages: BTreeMap::from([(Platform::Bili, 2)]),
                responses: vec![(Platform::Bili, Err("合成平台受阻".into()))],
            })
            .unwrap();
        app.poll_events();
        assert!(
            app.search_has_more,
            "an all-failed page must stay retryable"
        );
        assert_eq!(app.search_results.len(), 2);
    }

    #[test]
    fn selecting_a_candidate_does_not_strand_pending_ai_or_pagination() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.search_generation = 7;
        app.ai_busy = true;
        app.searching = true;
        app.verification_pending = true;
        let stale_verification = app.verification_generation;
        app.select_lookup_candidate(0);
        assert_eq!(app.search_generation, 7);
        assert!(app.ai_busy && app.searching);
        app.event_sender
            .send(Event::Verification {
                id: stale_verification,
                selected: Default::default(),
                result: Err("stale verification".into()),
            })
            .unwrap();
        app.event_sender
            .send(Event::Ai {
                id: 7,
                optimize: false,
                result: Err("synthetic cancelled service".into()),
            })
            .unwrap();
        app.event_sender
            .send(Event::SearchMore {
                id: 7,
                page: 2,
                requested_pages: BTreeMap::from([(Platform::Bili, 2)]),
                responses: vec![(
                    Platform::Bili,
                    Ok(vec![platforms::LookupCandidate {
                        platform: Platform::Bili,
                        room: "123".into(),
                        ..Default::default()
                    }]),
                )],
            })
            .unwrap();
        app.poll_events();
        assert!(!app.ai_busy && !app.searching);
        assert_eq!(app.search_results.len(), 1);
        assert_eq!(app.search_next_pages.get(&Platform::Bili), Some(&3));
    }

    #[test]
    fn mixed_pagination_keeps_failed_cursor_even_when_peers_are_exhausted() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.search_generation = 9;
        app.search_next_pages = BTreeMap::from([(Platform::Bili, 2), (Platform::Huya, 2)]);
        app.event_sender
            .send(Event::SearchMore {
                id: 9,
                page: 2,
                requested_pages: app.search_next_pages.clone(),
                responses: vec![
                    (Platform::Bili, Ok(Vec::new())),
                    (Platform::Huya, Err("retry".into())),
                ],
            })
            .unwrap();
        app.poll_events();
        assert!(app.search_has_more);
        assert_eq!(app.search_next_pages, BTreeMap::from([(Platform::Huya, 2)]));
        app.event_sender
            .send(Event::SearchMore {
                id: 9,
                page: 2,
                requested_pages: app.search_next_pages.clone(),
                responses: vec![(
                    Platform::Huya,
                    Ok(vec![platforms::LookupCandidate {
                        platform: Platform::Huya,
                        room: "456".into(),
                        ..Default::default()
                    }]),
                )],
            })
            .unwrap();
        app.poll_events();
        assert_eq!(app.search_next_pages, BTreeMap::from([(Platform::Huya, 3)]));
        assert_eq!(app.search_results[0].room, "456");
    }

    #[test]
    fn a_resolved_share_link_shows_one_unverified_candidate() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let mut app = Launcher::from_context(&egui::Context::default(), store);
        app.show_page(Page::Lookup);
        app.search_generation = 2;
        app.searching = true;
        app.lookup_filter = Some(Platform::Bili);
        app.event_sender
            .send(Event::ShareResolved {
                id: 2,
                result: Ok(platforms::LookupCandidate {
                    platform: Platform::Douyin,
                    name: "分享候选".into(),
                    room: "123456".into(),
                    profile_url: Some("https://live.douyin.com/123456".into()),
                    provider: "input".into(),
                    ..Default::default()
                }),
            })
            .unwrap();
        app.poll_events();
        assert!(!app.searching);
        assert_eq!(app.platform, Platform::Douyin);
        assert!(!app.search_all);
        assert!(app.lookup_filter.is_none());
        assert_eq!(app.search_results.len(), 1);
        assert_eq!(app.search_results[0].verified_at, 0);
        assert!(app.status.contains("分享链接"), "{}", app.status);
        assert!(!app.lookup_can_add());
    }

    #[test]
    fn background_share_preserves_the_launch_draft_and_restores_its_own_scope() {
        let (mut app, _directory) = synthetic_context_launcher();
        let launch = Target::new(Platform::Bili, "456").unwrap();
        app.set_launch_target(&launch);
        app.show_page(Page::Lookup);
        app.searching = true;
        app.show_page(Page::Favorites);
        app.set_status("正在编辑播放栏", false);
        app.event_sender
            .send(Event::ShareResolved {
                id: app.search_generation,
                result: Ok(platforms::LookupCandidate {
                    platform: Platform::Douyin,
                    room: "123".into(),
                    ..Default::default()
                }),
            })
            .unwrap();
        app.poll_events();
        assert_eq!(app.current_target().unwrap(), launch);
        assert_eq!(app.status, "正在编辑播放栏");
        app.show_page(Page::Lookup);
        assert!(!app.search_all);
        assert_eq!(app.platform, Platform::Douyin);
        assert_eq!(app.search_results[0].room, "123");
        app.show_page(Page::Recent);
        app.platform = Platform::Douyu;
        app.show_page(Page::Lookup);
        assert_eq!(app.platform, Platform::Douyin);
        app.show_page(Page::Favorites);
        assert_eq!(app.current_target().unwrap(), launch);
    }

    #[test]
    fn cancelled_or_failed_share_no_longer_displays_a_pending_query() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.show_page(Page::Lookup);
        app.searching = true;
        app.search_caption = "正在解析抖音分享链接…".into();
        app.cancel_search();
        assert!(!app.searching && app.search_caption.contains("已取消"));

        app.searching = true;
        app.search_caption = "正在解析抖音分享链接…".into();
        app.event_sender
            .send(Event::ShareResolved {
                id: app.search_generation,
                result: Err("合成错误".into()),
            })
            .unwrap();
        app.poll_events();
        assert!(!app.searching && app.search_caption.contains("解析失败"));
        assert!(app.status_error);
    }

    #[test]
    fn verification_completed_after_navigation_does_not_replace_the_active_draft() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.show_page(Page::Lookup);
        app.search_input = "https://live.bilibili.com/123".into();
        app.start_search(&egui::Context::default(), false);
        app.select_lookup_candidate(0);
        let selected = app.selected_lookup_candidate().unwrap().clone();
        app.verification_pending = true;
        app.show_page(Page::Favorites);
        app.room_input = "456".into();
        app.set_status("正在编辑房号", false);
        app.event_sender
            .send(Event::Verification {
                id: app.verification_generation,
                result: Ok(platforms::LookupCandidate {
                    verified_at: 1,
                    ..selected.clone()
                }),
                selected,
            })
            .unwrap();
        app.poll_events();
        assert_eq!(app.page, Page::Favorites);
        assert_eq!(app.current_target().unwrap().room, "456");
        assert_eq!(app.status, "正在编辑房号");
        app.show_page(Page::Lookup);
        assert_eq!(app.verified_lookup_target().unwrap().room, "123");
    }

    #[test]
    fn lookup_draft_follows_verified_name_without_overwriting_an_alias() {
        let (mut app, _directory) = synthetic_context_launcher();
        for alias in [None, Some("手动收藏名")] {
            app.lookup_filter = Some(Platform::Douyin);
            app.search_input = "https://live.bilibili.com/123".into();
            app.start_search(&egui::Context::default(), false);
            app.select_lookup_candidate(0);
            let selected = app.selected_lookup_candidate().unwrap().clone();
            assert_eq!(app.lookup_favorite_name, selected.name);
            if let Some(alias) = alias {
                app.lookup_favorite_name = alias.into();
            }
            let verified = platforms::LookupCandidate {
                name: "已核验主播".into(),
                verified_at: 1,
                ..selected.clone()
            };
            app.verification_pending = true;
            app.event_sender
                .send(Event::Verification {
                    id: app.verification_generation,
                    selected,
                    result: Ok(verified),
                })
                .unwrap();
            app.poll_events();
            assert!(app.lookup_can_add());
            assert_eq!(app.lookup_favorite_name, alias.unwrap_or("已核验主播"));

            app.fill_room("另一个收藏", &Target::new(Platform::Bili, "456").unwrap());
            app.show_page(Page::Lookup);
            app.select_lookup_candidate(0);
            assert!(app.lookup_can_add());
            assert_eq!(app.lookup_favorite_name, alias.unwrap_or("已核验主播"));
        }
    }

    #[test]
    fn favourite_add_requires_a_completed_platform_verification() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let mut app = Launcher::from_context(&egui::Context::default(), store);
        synthetic_lookups(
            &mut app,
            vec![platforms::LookupCandidate {
                platform: Platform::Bili,
                name: "合成".into(),
                room: "123".into(),
                profile_url: Some("https://live.bilibili.com/123".into()),
                provider: "input".into(),
                ..Default::default()
            }],
        );
        app.lookup_selected = Some(0);
        assert!(
            !app.lookup_can_add(),
            "an unverified candidate cannot be saved"
        );
        app.verification_pending = true;
        app.search_results[0].verified_at = 1;
        assert!(!app.lookup_can_add(), "verification must have completed");
        app.verification_pending = false;
        assert!(app.lookup_can_add());
        // A stale index hidden by a platform filter is not a valid selection.
        app.lookup_filter = Some(Platform::Douyin);
        assert!(!app.lookup_can_add());
    }

    #[test]
    fn an_automatic_health_result_never_overwrites_a_newer_login_flow() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let context = egui::Context::default();
        let mut app = Launcher::from_context(&context, store);
        let health = |state| login::LoginHealth {
            platform: Platform::Bili,
            state,
            reason: "合成检查".into(),
            checked_at: 1_000,
            verified_at: 0,
        };
        app.health_generation = 2;
        app.event_sender
            .send(Event::Health {
                generation: 1,
                platform: Platform::Bili,
                stamp: None,
                result: Ok(health(login::HealthState::Invalid)),
            })
            .unwrap();
        app.poll_events();
        assert!(
            app.login_health.is_empty(),
            "a superseded automatic check must not be recorded"
        );
        app.event_sender
            .send(Event::Health {
                generation: 2,
                platform: Platform::Bili,
                stamp: None,
                result: Ok(health(login::HealthState::Valid)),
            })
            .unwrap();
        app.poll_events();
        assert_eq!(
            app.login_health
                .get(&Platform::Bili)
                .map(|health| health.state),
            Some(login::HealthState::Valid)
        );
        assert!(app.health_attempts.contains_key(&Platform::Bili));
        assert!(!app.health_busy);
    }

    #[test]
    fn a_stale_health_result_cannot_clear_a_newer_check() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let context = egui::Context::default();
        let mut app = Launcher::from_context(&context, store);
        let cancel = login::Cancellation::new();
        app.health_generation = 2;
        app.health_busy = true;
        app.health_cancel = Some(cancel.clone());
        app.event_sender
            .send(Event::Health {
                generation: 1,
                platform: Platform::Bili,
                stamp: None,
                result: Ok(login::LoginHealth {
                    platform: Platform::Bili,
                    state: login::HealthState::Invalid,
                    reason: "合成检查".into(),
                    checked_at: 1_000,
                    verified_at: 0,
                }),
            })
            .unwrap();
        app.poll_events();
        assert!(
            app.health_busy,
            "a stale result must not hide the newer check"
        );
        assert!(!cancel.is_cancelled());
        assert!(app.login_health.is_empty());
        app.event_sender
            .send(Event::Health {
                generation: 2,
                platform: Platform::Bili,
                stamp: None,
                result: Ok(login::LoginHealth {
                    platform: Platform::Bili,
                    state: login::HealthState::Valid,
                    reason: "合成检查".into(),
                    checked_at: 1_000,
                    verified_at: 1_000,
                }),
            })
            .unwrap();
        app.poll_events();
        assert!(!app.health_busy);
        assert!(app.health_cancel.is_none());
        assert_eq!(
            app.login_health
                .get(&Platform::Bili)
                .map(|health| health.state),
            Some(login::HealthState::Valid)
        );
    }

    #[test]
    fn changed_credentials_drop_the_old_platform_health() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let context = egui::Context::default();
        let mut app = Launcher::from_context(&context, store);
        app.health_generation = 3;
        app.health_busy = true;
        app.health_cancel = Some(login::Cancellation::new());
        app.health_attempts.insert(Platform::Bili, 5_000);
        app.login_health.insert(
            Platform::Bili,
            login::LoginHealth {
                platform: Platform::Bili,
                state: login::HealthState::Valid,
                reason: "合成检查".into(),
                checked_at: 4_000,
                verified_at: 4_000,
            },
        );
        app.invalidate_login_health(Platform::Bili);
        assert!(app.login_health.is_empty());
        assert!(app.health_attempts.is_empty());
        assert_eq!(app.health_generation, 4);
        assert!(!app.health_busy);
        assert!(app.health_cancel.is_none());
    }

    #[test]
    fn health_prompt_renders_and_dismisses_without_reopening_a_player() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let context = egui::Context::default();
        let mut app = Launcher::from_context(&context, store);
        let (m, id, alert) = crate::sessions::recovery_tests::alert_fixture();
        app.sessions = m.clone();
        app.session_events = m.subscribe();
        let frame = |app: &mut Launcher| {
            let output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(MIN_SIZE[0], MIN_SIZE[1]),
                    )),
                    ..Default::default()
                },
                |ui| app.render(ui.ctx()),
            );
            assert!(!output.shapes.is_empty());
        };
        frame(&mut app);
        assert_eq!(app.health_notice.as_ref().unwrap().0, id);
        app.health_prompts = false;
        frame(&mut app);
        assert!(app.health_notice.is_none());
        app.health_prompts = true;
        app.show_page(Page::Sessions);
        frame(&mut app);
        m.dismiss_health(&id, alert);
        frame(&mut app);
        assert!(app.health_notice.is_none());
        assert_eq!(m.snapshots().len(), 1);
        assert_eq!(m.snapshot(&id).unwrap().phase, SessionPhase::Playing);
        m.stop(&id).unwrap();
    }

    #[test]
    fn all_pages_render_headless_egui_frames_at_supported_window_sizes() {
        // This renders actual widgets and tessellates their paint commands, but
        // never creates a native window or contacts a platform/player.
        for size in [
            egui::vec2(DESIGN_SIZE[0], DESIGN_SIZE[1]),
            egui::vec2(MIN_SIZE[0], MIN_SIZE[1]),
            egui::vec2(1100.0, 740.0),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let mut store = Store::open(directory.path().join("synthetic-ui")).unwrap();
            let target = Target::new(Platform::Bili, "12345").unwrap();
            store
                .add_favorite("合成主播".into(), target.clone())
                .unwrap();
            store.record_play("合成主播".into(), target).unwrap();
            let context = egui::Context::default();
            let mut app = Launcher::from_context(&context, store);
            let mut texture_updates = 0;
            for (index, page) in Page::ALL.into_iter().enumerate() {
                app.page = page;
                app.dark = index % 2 == 0;
                apply_theme(&context, app.dark);
                let output = context.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        time: Some(index as f64 / 60.0),
                        ..Default::default()
                    },
                    |ctx| app.render(ctx),
                );
                assert!(!output.shapes.is_empty(), "page produced no paint commands");
                texture_updates += output.textures_delta.set.len();
                let primitives = context.tessellate(output.shapes, output.pixels_per_point);
                assert!(!primitives.is_empty(), "page produced no visible mesh");
                for primitive in primitives {
                    assert!(
                        primitive.clip_rect.min.x.is_finite()
                            && primitive.clip_rect.min.y.is_finite()
                    );
                    assert!(
                        primitive.clip_rect.max.x.is_finite()
                            && primitive.clip_rect.max.y.is_finite()
                    );
                    if let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive {
                        assert!(
                            mesh.vertices
                                .iter()
                                .all(|vertex| vertex.pos.x.is_finite() && vertex.pos.y.is_finite())
                        );
                        assert!(
                            mesh.indices
                                .iter()
                                .all(|index| (*index as usize) < mesh.vertices.len())
                        );
                    }
                }
            }
            assert!(
                texture_updates > 0,
                "embedded font atlas was never prepared"
            );
        }
    }

    #[test]
    fn failed_settings_write_keeps_draft_and_reports_the_committed_configuration() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let context = egui::Context::default();
        let mut app = Launcher::from_context(&context, store);
        app.overlay_draft.enabled = false;
        app.send_store(StoreAction::SaveOverlay(OverlaySettings {
            max_visible: 0,
            ..app.overlay_draft.clone()
        }));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while app.storage_pending > 0 && std::time::Instant::now() < deadline {
            app.poll_events();
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.storage_pending, 0);
        assert!(app.status_error);
        assert!(app.status.contains("保存失败") && app.status.contains("已保存配置"));
        assert!(
            !app.overlay_draft.enabled,
            "the unsaved user draft must remain recoverable"
        );
        assert!(
            app.snapshot.settings.overlay.enabled,
            "a failed save cannot change the committed toggle"
        );
    }

    #[test]
    fn launcher_initializes_the_toggle_from_saved_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        store
            .save_overlay_settings(OverlaySettings {
                enabled: false,
                font_size: 39,
                ..Default::default()
            })
            .unwrap();
        let context = egui::Context::default();
        let app = Launcher::from_context(&context, store);
        assert!(!app.overlay_draft.enabled);
        assert_eq!(app.overlay_draft.font_size, 39);
        assert_eq!(app.overlay_draft, app.snapshot.settings.overlay);
    }

    #[test]
    fn selected_platform_applies_to_bare_rooms_but_explicit_links_keep_their_platform() {
        let bare = target_from_input("example", Platform::Huya, Quality::Low).unwrap();
        assert_eq!(bare.platform, Platform::Huya);
        assert_eq!(bare.quality, Quality::Low);
        let explicit = target_from_input(
            "https://live.bilibili.com/123",
            Platform::Huya,
            Quality::High,
        )
        .unwrap();
        assert_eq!(explicit.platform, Platform::Bili);
        assert_eq!(explicit.quality, Quality::High);
        assert!(target_from_input("", Platform::Bili, Quality::Best).is_err());
    }

    #[test]
    fn explicit_import_reads_only_the_selected_synthetic_file() {
        let directory = tempfile::tempdir().unwrap();
        let selected = directory.path().join("selected.json");
        std::fs::write(&selected, r#"{"Synthetic selected":"bili:123"}"#).unwrap();
        std::fs::write(directory.path().join("favorites.json"), "unselected marker").unwrap();
        let root = directory.path().join("new-store");
        let mut store = Store::open(root.clone()).unwrap();
        assert!(store.favorites().is_empty());
        let json = read_import(&selected).unwrap();
        store.import_json(&json).unwrap();
        assert_eq!(store.favorites().len(), 1);
        assert_eq!(store.favorites()[0].name, "Synthetic selected");
        assert_eq!(
            std::fs::read_to_string(directory.path().join("favorites.json")).unwrap(),
            "unselected marker"
        );
    }

    #[test]
    fn import_rejects_oversized_and_non_utf8_files_before_parsing() {
        let directory = tempfile::tempdir().unwrap();
        let oversized = directory.path().join("oversized.json");
        let file = File::create(&oversized).unwrap();
        file.set_len(MAX_IMPORT_BYTES + 1).unwrap();
        drop(file);
        assert!(read_import(&oversized).is_err());
        let invalid = directory.path().join("invalid.json");
        std::fs::write(&invalid, [0xff, 0xfe]).unwrap();
        assert!(read_import(&invalid).is_err());
    }

    #[test]
    fn overlay_state_environment_is_scoped_to_its_mpv_session() {
        let dir = tempfile::tempdir().unwrap();
        let key = crate::overlay::ENV_MPV_STATE;
        let id = "1234567890abcdef1234567890abcdef";
        let state = dir.path().join(id).join(format!("session-{id}.state.txt"));
        for (player, candidate, expected) in [
            (Player::Mpv, Some(state.as_path()), Some(state.as_os_str())),
            (Player::Mpv, None, None),
            (Player::Mpv, Some(Path::new("relative.state.txt")), None),
            (Player::PotPlayer, Some(state.as_path()), None),
        ] {
            let mut command = std::process::Command::new("synthetic-overlay");
            command.env(key, "stale");
            command.env(crate::overlay::ENV_ROOM_SC, "100:badge");
            configure_overlay_mpv_state(&mut command, player, candidate);
            assert!(
                command
                    .get_envs()
                    .any(|(name, value)| name == crate::overlay::ENV_ROOM_SC && value.is_none())
            );
            assert_eq!(
                command
                    .get_envs()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| value),
                Some(expected)
            );
        }
    }

    #[test]
    fn overlay_command_plan_is_platform_scoped_and_requires_a_player_pid() {
        let bili = Target::new(Platform::Bili, "123").unwrap();
        assert_eq!(
            overlay_arguments(&bili, 4321).unwrap(),
            vec![
                "overlay".to_owned(),
                "bili:123".to_owned(),
                "--player-pid".to_owned(),
                "4321".to_owned()
            ]
        );
        assert_eq!(
            overlay_arguments(&Target::new(Platform::Douyu, "room_1").unwrap(), 7).unwrap()[1],
            "douyu:room_1"
        );
        assert!(overlay_arguments(&bili, 0).is_err());
        assert_eq!(
            overlay_arguments(&Target::new(Platform::Huya, "abc").unwrap(), 1).unwrap()[1],
            "huya:abc"
        );
        assert_eq!(
            overlay_arguments(&Target::new(Platform::Douyin, "987654").unwrap(), 1).unwrap()[1],
            "douyin:987654"
        );
        assert!(
            Platform::ALL
                .iter()
                .all(|platform| overlay_platform_supported(*platform))
        );
    }

    #[test]
    fn overlay_status_text_stays_honest_about_partial_and_failed_launches() {
        assert_eq!(
            overlay_status_text("合成主播", &OverlayLaunch::Disabled),
            "已启动播放器：合成主播。"
        );
        let launched = overlay_status_text("合成主播", &OverlayLaunch::Launched);
        assert!(launched.contains("弹幕覆盖层已启动") && launched.contains("合成主播"));
        let unsupported = overlay_status_text(
            "合成主播",
            &OverlayLaunch::UnsupportedPlatform(Platform::Huya),
        );
        assert!(
            unsupported.contains("虎牙")
                && unsupported.contains("未启动")
                && unsupported.contains("播放不受影响")
        );
        let system = overlay_status_text("合成主播", &OverlayLaunch::UnsupportedSystem);
        assert!(system.contains("Windows") && system.contains("播放不受影响"));
        let failed = overlay_status_text("合成主播", &OverlayLaunch::Failed("合成失败".to_owned()));
        assert!(
            failed.contains("启动失败")
                && failed.contains("合成失败")
                && failed.contains("播放不受影响")
        );
        assert!(OverlayLaunch::Failed("合成失败".to_owned()).is_failure());
        assert!(!OverlayLaunch::Launched.is_failure());
        assert!(!OverlayLaunch::Disabled.is_failure());
    }

    #[test]
    fn session_overlay_attaches_on_owned_player_start_and_history_waits_for_media() {
        let mut effects = SessionEffects::default();
        assert_eq!(
            effects.observe("current", SessionPhase::AwaitingMedia, None, true),
            (None, false)
        );
        assert_eq!(
            effects.observe("current", SessionPhase::AwaitingMedia, Some(9), true),
            (Some(9), false)
        );
        assert_eq!(
            effects.observe("current", SessionPhase::Playing, Some(9), true),
            (None, true)
        );
        assert_eq!(
            effects.observe("current", SessionPhase::Playing, Some(9), true),
            (None, false)
        );
        assert_eq!(
            effects.observe("stopped", SessionPhase::AwaitingMedia, Some(10), false),
            (None, false)
        );
    }

    #[test]
    fn credential_text_reader_accepts_synthetic_text_and_rejects_bad_files() {
        let directory = tempfile::tempdir().unwrap();
        let valid = directory.path().join("cookies.txt");
        std::fs::write(
            &valid,
            "\u{feff}SESSION=SYNTHETIC_ONE; token=SYNTHETIC_TWO\n",
        )
        .unwrap();
        assert_eq!(
            read_credential_text(&valid).unwrap(),
            "SESSION=SYNTHETIC_ONE; token=SYNTHETIC_TWO\n"
        );
        assert!(read_credential_text(directory.path()).is_err());
        assert!(read_credential_text(&directory.path().join("missing.txt")).is_err());
        let invalid = directory.path().join("invalid.txt");
        std::fs::write(&invalid, [0xff, 0xfe, 0xfd]).unwrap();
        assert!(read_credential_text(&invalid).is_err());
        let oversized = directory.path().join("oversized.txt");
        let file = File::create(&oversized).unwrap();
        file.set_len(MAX_CREDENTIAL_BYTES + 1).unwrap();
        drop(file);
        assert!(read_credential_text(&oversized).is_err());
    }

    #[test]
    fn credential_state_reads_only_the_isolated_directory() {
        let directory = tempfile::tempdir().unwrap();
        let data_root = directory.path().join("synthetic-data");
        std::fs::create_dir_all(&data_root).unwrap();
        let state = credential_state(&data_root);
        assert!(!data_root.join("credentials").exists());
        assert!(!state.imported_for(Platform::Bili));
        assert!(state.error.is_none());
        assert_eq!(state.supported, cfg!(windows));
    }

    #[cfg(windows)]
    #[test]
    fn credential_state_after_explicit_import_and_removal() {
        let directory = tempfile::tempdir().unwrap();
        let data_root = directory.path().join("synthetic-data");
        std::fs::create_dir_all(&data_root).unwrap();
        let vault = CookieVault::open(data_root.join("credentials")).unwrap();
        vault
            .import(Platform::Bili, "SESSION=SYNTHETIC_STATUS_MARKER")
            .unwrap();
        let state = credential_state(&data_root);
        assert!(state.supported);
        assert!(state.imported_for(Platform::Bili));
        assert!(!state.imported_for(Platform::Douyu));
        vault.remove(Platform::Bili).unwrap();
        assert!(!credential_state(&data_root).imported_for(Platform::Bili));
    }

    #[test]
    fn credential_labels_distinguish_imported_missing_and_unsupported() {
        let mut state = CredentialState {
            supported: true,
            imported: BTreeMap::new(),
            error: None,
        };
        assert_eq!(
            credential_platform_label(Platform::Bili, &state),
            "B站：未导入"
        );
        state.imported.insert(Platform::Bili, true);
        assert!(credential_platform_label(Platform::Bili, &state).contains("已导入"));
        assert!(credential_platform_label(Platform::Huya, &state).contains("未导入"));
        let unsupported = CredentialState {
            supported: false,
            imported: BTreeMap::new(),
            error: None,
        };
        assert!(credential_platform_label(Platform::Douyin, &unsupported).contains("不支持"));
    }

    #[test]
    fn pasted_links_select_platform_but_bare_room_input_keeps_the_picker() {
        assert_eq!(
            detected_platform("https://live.bilibili.com/123"),
            Some(Platform::Bili)
        );
        assert_eq!(
            detected_platform("https://www.huya.com/example_room-1"),
            Some(Platform::Huya)
        );
        assert_eq!(
            detected_platform("https://live.douyin.com/987654"),
            Some(Platform::Douyin)
        );
        assert_eq!(detected_platform("douyu:abc123"), Some(Platform::Douyu));
        assert_eq!(detected_platform("12345"), None);
        assert_eq!(detected_platform(""), None);
        assert_eq!(detected_platform("https://example.invalid/123"), None);
    }

    #[test]
    fn room_errors_gain_platform_specific_hints() {
        let numeric = Target::new(Platform::Bili, "abc").unwrap_err();
        let hint = room_input_hint("abc", Platform::Bili, &format!("{numeric:#}"));
        assert!(hint.contains("B站") && hint.contains("纯数字"));
        let huya = Target::new(Platform::Huya, "bad/room").unwrap_err();
        let hint = room_input_hint("bad/room", Platform::Huya, &format!("{huya:#}"));
        assert!(hint.contains("虎牙") && hint.contains("只能包含"));
        let empty = room_input_hint(
            "",
            Platform::Bili,
            "Enter a room ID or an official room URL",
        );
        assert!(empty.contains("房间号"));
        let link = room_input_hint(
            "https://example.invalid/1",
            Platform::Bili,
            "Use an official live-room URL or platform:room",
        );
        assert!(link.contains("官方直播间链接"));
    }

    #[test]
    fn feature_summaries_state_overlay_and_credential_limits() {
        let implemented = implemented_summary().join("\n");
        assert!(implemented.contains("弹幕覆盖层"));
        assert!(implemented.contains("DPAPI"));
        assert!(implemented.contains("平台取流"));
        assert!(implemented.contains("虎牙") && implemented.contains("抖音"));
        let pending = pending_summary().join("\n");
        assert!(
            pending.contains("SC")
                && pending.contains("未迁移")
                && pending.contains("真实平台验收")
        );
        assert!(!implemented_summary().is_empty() && !pending_summary().is_empty());
    }

    fn synthetic_context_launcher() -> (Launcher, tempfile::TempDir) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let context = egui::Context::default();
        let app = Launcher::from_context(&context, store);
        (app, directory)
    }

    #[test]
    fn tool_setup_discards_stale_cancelled_and_edited_results() {
        use file_dialog::ToolKind;
        let (mut app, _directory) = synthetic_context_launcher();
        app.mpv_path = "synthetic-old-selection".into();
        app.tool_setup_generation = 2;
        for (id, original, cancelled) in [
            (1, "synthetic-old-selection", false),
            (2, "edited-draft", false),
            (2, "synthetic-old-selection", true),
        ] {
            app.tool_cancel.store(cancelled, Ordering::Release);
            app.event_sender
                .send(Event::ToolSetup {
                    id,
                    tool: ToolKind::Mpv,
                    original: original.into(),
                    result: Ok((
                        PathBuf::from("synthetic-new-executable"),
                        "synthetic capability report".into(),
                    )),
                })
                .unwrap();
            app.poll_events();
            assert_eq!(app.mpv_path, "synthetic-old-selection");
            assert_eq!(
                app.storage_pending, 0,
                "stale work must not queue a settings write"
            );
        }
    }

    #[test]
    fn a_later_health_failure_keeps_the_last_explicit_valid_time() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.login_health.insert(
            Platform::Bili,
            login::LoginHealth {
                platform: Platform::Bili,
                state: login::HealthState::Valid,
                reason: "合成有效".into(),
                checked_at: 1_000,
                verified_at: 1_000,
            },
        );
        app.event_sender
            .send(Event::Health {
                generation: app.health_generation,
                platform: Platform::Bili,
                stamp: None,
                result: Ok(login::LoginHealth {
                    platform: Platform::Bili,
                    state: login::HealthState::NetworkUnknown,
                    reason: "合成网络".into(),
                    checked_at: 2_000,
                    verified_at: 0,
                }),
            })
            .unwrap();
        app.poll_events();
        let stored = app.login_health.get(&Platform::Bili).unwrap();
        assert_eq!(stored.state, login::HealthState::NetworkUnknown);
        assert_eq!(
            stored.verified_at, 1_000,
            "a network blip must not erase the last confirmed-valid time"
        );
        assert!(
            app.login_message.contains("上次明确有效"),
            "unexpected message: {}",
            app.login_message
        );
    }

    #[test]
    fn a_manual_check_preserves_last_verified_time_on_network_failure() {
        let (mut app, _directory) = synthetic_context_launcher();
        let platform = Platform::Bili;
        app.login_health.insert(
            platform,
            login::LoginHealth {
                platform,
                state: login::HealthState::Valid,
                reason: "合成有效".into(),
                checked_at: 1000,
                verified_at: 1000,
            },
        );
        app.event_sender
            .send(Event::Login {
                id: app.login_generation,
                platform,
                update: LoginUpdate::Health {
                    health: login::LoginHealth {
                        platform,
                        state: login::HealthState::NetworkUnknown,
                        reason: "合成网络失败".into(),
                        checked_at: 2000,
                        verified_at: 0,
                    },
                    stamp: None,
                },
            })
            .unwrap();
        app.poll_events();
        let health = &app.login_health[&platform];
        assert_eq!(health.state, login::HealthState::NetworkUnknown);
        assert_eq!(health.verified_at, 1000);
    }

    #[test]
    fn replacing_credentials_suppresses_manual_status_and_completion() {
        let (mut app, _directory) = synthetic_context_launcher();
        let platform = Platform::Bili;
        app.login_busy = true;
        app.login_active = Some((platform, LoginAction::Check));
        app.health_attempts.insert(platform, health_now());
        for update in [
            LoginUpdate::Health {
                stamp: Some("synthetic-old".into()),
                health: login::LoginHealth {
                    platform,
                    state: login::HealthState::Valid,
                    reason: "合成旧结果".into(),
                    checked_at: 2000,
                    verified_at: 2000,
                },
            },
            LoginUpdate::Done {
                message: "旧账号有效".into(),
                error: false,
            },
        ] {
            app.event_sender
                .send(Event::Login {
                    id: app.login_generation,
                    platform,
                    update,
                })
                .unwrap();
        }
        app.poll_events();
        assert!(!app.login_busy);
        assert!(!app.login_health.contains_key(&platform));
        assert!(!app.health_attempts.contains_key(&platform));
        assert!(app.login_message.contains("已丢弃旧检查结果"));
    }

    #[test]
    fn a_health_result_for_replaced_credentials_is_discarded() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.login_health.insert(
            Platform::Bili,
            login::LoginHealth {
                platform: Platform::Bili,
                state: login::HealthState::Valid,
                reason: "合成有效".into(),
                checked_at: 1_000,
                verified_at: 1_000,
            },
        );
        app.event_sender
            .send(Event::Health {
                generation: app.health_generation,
                platform: Platform::Bili,
                stamp: Some("synthetic-older-credential".into()),
                result: Ok(login::LoginHealth {
                    platform: Platform::Bili,
                    state: login::HealthState::Valid,
                    reason: "合成旧结果".into(),
                    checked_at: 2_000,
                    verified_at: 2_000,
                }),
            })
            .unwrap();
        app.poll_events();
        assert!(!app.health_attempts.contains_key(&Platform::Bili));
        assert!(
            app.login_health.is_empty(),
            "a result describing an older credential must not revive a status"
        );
        assert!(
            app.login_message.contains("已丢弃旧检查结果"),
            "unexpected message: {}",
            app.login_message
        );
    }

    #[test]
    fn a_cached_search_result_avoids_a_new_request_and_shows_the_original_time() {
        let (mut app, _directory) = synthetic_context_launcher();
        let query = crate::search::SearchQuery::new("合成主播", "", "", "");
        let now = health_now();
        app.search_cache.insert(
            query.cache_key(&Platform::Bili.to_string()),
            vec![platforms::LookupCandidate {
                name: "合成主播".into(),
                room: "123".into(),
                platform: Platform::Bili,
                ..Default::default()
            }],
            now,
        );
        app.search_input = "合成主播".into();
        app.search_all = false;
        app.searching = true;
        app.lookup_filter = Some(Platform::Douyin);
        let context = egui::Context::default();
        app.start_search(&context, false);
        assert!(
            !app.searching,
            "a cache hit must not leave the spinner running"
        );
        assert_eq!(app.search_results.len(), 1);
        assert!(app.lookup_filter.is_none());
        assert!(app.search_caption.contains("缓存（原检索时间"));
        assert!(app.status.contains("近期搜索缓存"));
    }

    #[test]
    fn regression_cached_search_clears_previous_verification() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.search_input = "synthetic cached".into();
        app.search_all = false;
        app.platform = Platform::Bili;
        let query = crate::search::SearchQuery::new(&app.search_input, "", "", "");
        app.search_cache.insert(
            query.cache_key("bili"),
            vec![platforms::LookupCandidate {
                platform: Platform::Bili,
                room: "123".into(),
                name: "synthetic".into(),
                ..Default::default()
            }],
            health_now(),
        );
        app.verification_pending = true;
        let old_id = app.search_generation;
        app.start_search(&egui::Context::default(), false);
        assert!(!app.searching && !app.verification_pending);
        app.event_sender
            .send(Event::Verification {
                id: old_id,
                selected: Default::default(),
                result: Err("stale".into()),
            })
            .unwrap();
        app.poll_events();
        assert!(!app.verification_pending);
        assert_eq!(app.search_results[0].room, "123");
    }

    #[test]
    fn a_failed_search_is_not_cached_and_suggests_a_recovery_step() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.search_generation = 3;
        app.searching = true;
        let query = crate::search::SearchQuery::new("合成主播", "", "", "");
        let key = query.cache_key(&Platform::Bili.to_string());
        app.event_sender
            .send(Event::Search {
                id: 3,
                platform: Platform::Bili,
                query,
                key,
                result: Err("平台限流，合成失败".into()),
            })
            .unwrap();
        app.poll_events();
        assert!(!app.searching);
        assert!(app.search_results.is_empty());
        assert!(app.search_cache.is_empty(), "failures are never cached");
        assert!(
            app.status.contains("限流"),
            "unexpected status: {}",
            app.status
        );
    }

    #[test]
    fn launcher_initializes_second_round_layout_fields_from_saved_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        store
            .save_overlay_settings(OverlaySettings {
                behavior: DanmakuBehavior {
                    show_reverse: false,
                    top_fixed_zone_percent: 33,
                    max_fixed_per_mode: 4,
                    smooth_admission: false,
                    queue_wait_ms: 350,
                    queue_capacity: 17,
                    shrink_when_crowded: false,
                    crowded_scale_percent: 72,
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap();
        let context = egui::Context::default();
        let app = Launcher::from_context(&context, store);
        let behavior = &app.overlay_draft.behavior;
        assert!(!behavior.show_reverse);
        assert_eq!(behavior.top_fixed_zone_percent, 33);
        assert_eq!(behavior.max_fixed_per_mode, 4);
        assert!(!behavior.smooth_admission);
        assert_eq!(behavior.queue_wait_ms, 350);
        assert_eq!(behavior.queue_capacity, 17);
        assert!(!behavior.shrink_when_crowded);
        assert_eq!(behavior.crowded_scale_percent, 72);
        assert_eq!(app.overlay_draft, app.snapshot.settings.overlay);
    }

    #[test]
    fn badge_results_keep_pending_bookkeeping_and_never_guess_unknown_rooms() {
        let (mut app, _directory) = synthetic_context_launcher();
        let target = Target::new(Platform::Huya, "196645").unwrap();
        let key = badges::room_key(&target);
        app.badge_pending.insert(key.clone());
        assert_eq!(app.badge_label(&target), Some("查询中"));
        app.apply_badge_result(key.clone(), Ok(crate::room_state::RoomState::Replay));
        assert!(!app.badge_pending.contains(&key));
        assert_eq!(app.badges.get(&key), Some(&badges::Badge::Replay));
        assert_eq!(app.badge_label(&target), Some("重播中"));
        let other = Target::new(Platform::Bili, "1").unwrap();
        let other_key = badges::room_key(&other);
        app.apply_badge_result(other_key.clone(), Err("网络请求失败"));
        assert_eq!(app.badges.get(&other_key), Some(&badges::Badge::Unknown));
        assert_eq!(app.badge_label(&other), Some("状态待确认"));
        assert!(app.badge_notes.contains_key(&other_key));
        assert_eq!(app.badge_label(&target), Some("重播中"));
        assert!(
            app.badge_times.contains_key(&other_key),
            "an unknown result must get the short retry timestamp"
        );
        app.apply_badge_result(other_key.clone(), Ok(crate::room_state::RoomState::Live));
        assert_eq!(app.badge_label(&other), Some("直播中"));
        assert!(!app.badge_notes.contains_key(&other_key));
        let confirmed_at = app.badge_times[&other_key];
        for failure in [
            Ok(crate::room_state::RoomState::Unknown),
            Err("网络请求失败"),
        ] {
            app.apply_badge_result(other_key.clone(), failure);
            assert_eq!(app.badge_label(&other), Some("状态待确认"));
            assert_eq!(
                app.badge_notes[&other_key].last_confirmed,
                Some((badges::Badge::Live, confirmed_at))
            );
        }
    }

    #[test]
    fn a_session_snapshot_records_room_and_playback_observations() {
        let (mut app, _directory) = synthetic_context_launcher();
        let now = Timestamp::now();
        let snapshot = SessionSnapshot {
            id: "synthetic-session".into(),
            target: Target::new(Platform::Huya, "196645").unwrap(),
            player: Player::Mpv,
            title: "合成主播".into(),
            player_pid: None,
            phase: SessionPhase::Playing,
            error: None,
            potplayer_style_fell_back: false,
            started_at: now,
            updated_at: now,
            ended_at: None,
            room_state: crate::sessions::SessionRoomState::Live,
            room_note: String::new(),
            room_observed_at: Some(now),
            relay: None,
        };
        app.record_observations_from_snapshot(&snapshot);
        let rows = app.observations.rows(Platform::Huya, health_now());
        assert!(rows[0].result.contains("正在直播"));
        assert!(rows[1].result.contains("播放中"));
        assert_eq!(rows[0].room, "196645");
        assert_eq!(rows[2].result, "尚无记录");
    }

    fn synthetic_search_candidate() -> platforms::LookupCandidate {
        platforms::LookupCandidate {
            name: "合成主播".into(),
            room: "123".into(),
            platform: Platform::Douyin,
            ..Default::default()
        }
    }

    #[test]
    fn pagination_does_not_continue_a_renamed_or_rescoped_query() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.search_input = "synthetic".into();
        app.search_has_more = true;
        app.search_all = false;
        app.platform = Platform::Bili;
        app.search_next_pages = BTreeMap::from([(Platform::Bili, 2)]);
        app.search_page_query = Some((
            crate::search::SearchQuery::from_input("synthetic"),
            false,
            Platform::Bili,
        ));
        assert!(app.search_can_load_more());
        app.platform = Platform::Huya;
        assert!(!app.search_can_load_more());
        app.platform = Platform::Bili;
        app.search_input = "other".into();
        assert!(!app.search_can_load_more());
    }

    #[test]
    fn all_platform_search_displays_partial_results_and_discards_cancelled_replies() {
        let (mut app, _directory) = synthetic_context_launcher();
        let query = crate::search::SearchQuery::from_input("synthetic");
        let id = app.search_generation;
        app.searching = true;
        app.search_batch = Some(SearchBatch {
            cached: BTreeMap::new(),
            fresh: BTreeMap::new(),
        });
        let fast = platforms::LookupCandidate {
            platform: Platform::Bili,
            room: "123".into(),
            name: "synthetic fast".into(),
            ..Default::default()
        };
        app.event_sender
            .send(Event::SearchAll {
                id,
                query: query.clone(),
                responses: vec![(Platform::Bili, Ok(vec![fast.clone()]))],
            })
            .unwrap();
        app.poll_events();
        assert!(app.searching);
        assert_eq!(app.search_results, [fast]);

        let cancel = login::Cancellation::new();
        app.search_cancel = Some(cancel.clone());
        app.cancel_search();
        assert!(cancel.is_cancelled());
        let before = app.search_results.clone();
        app.event_sender
            .send(Event::SearchAll {
                id,
                query,
                responses: vec![(Platform::Huya, Err("stale".into()))],
            })
            .unwrap();
        app.poll_events();
        assert!(!app.searching);
        assert_eq!(app.search_results, before);
    }

    #[test]
    fn web_assist_during_logout_does_not_cancel_a_running_lookup() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.account_exit_pending.insert(Platform::Douyin);
        app.search_all = true;
        app.search_input = "合成查询".into();
        app.searching = true;
        app.search_caption = "正在搜索".into();
        let generation = app.search_generation;
        app.start_douyin_web_assist(&egui::Context::default());
        assert_eq!(generation, app.search_generation);
        assert_eq!(app.search_caption, "正在搜索");
        assert!(app.searching && !app.web_assist_pending && !app.login_busy);
    }

    #[test]
    fn a_successful_douyin_web_assist_requests_one_search_refresh() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.page = Page::Lookup;
        app.platform = Platform::Douyin;
        app.search_input = "合成主播".into();
        app.web_assist_pending = true;
        app.login_generation = 7;
        app.search_cache.insert(
            "douyin\n合成主播".into(),
            vec![synthetic_search_candidate()],
            health_now(),
        );
        app.event_sender
            .send(Event::Login {
                id: 7,
                platform: Platform::Douyin,
                update: LoginUpdate::Done {
                    message: "网页登录已验证，凭据已加密保存。".into(),
                    error: false,
                },
            })
            .unwrap();
        app.poll_events();
        assert!(
            app.search_refresh_after_login,
            "the search page must re-run the current keyword exactly once"
        );
        assert!(!app.web_assist_pending);
        assert!(
            app.search_cache.is_empty(),
            "candidates captured before the new session must not survive it"
        );
        assert!(app.login_message.contains("重新查询"));
    }

    #[test]
    fn a_failed_or_unrelated_login_never_triggers_the_assist_refresh() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.page = Page::Lookup;
        app.platform = Platform::Douyin;
        app.login_generation = 2;
        app.web_assist_pending = true;
        app.event_sender
            .send(Event::Login {
                id: 2,
                platform: Platform::Douyin,
                update: LoginUpdate::Done {
                    message: "登录未完成：合成失败".into(),
                    error: true,
                },
            })
            .unwrap();
        app.poll_events();
        assert!(!app.search_refresh_after_login);
        assert!(!app.web_assist_pending);
        // A successful ordinary page login (not started from the assist card) does
        // not silently re-run a search.
        app.login_generation = 3;
        app.event_sender
            .send(Event::Login {
                id: 3,
                platform: Platform::Douyin,
                update: LoginUpdate::Done {
                    message: "网页登录已验证，凭据已加密保存。".into(),
                    error: false,
                },
            })
            .unwrap();
        app.poll_events();
        assert!(!app.search_refresh_after_login);
    }

    #[test]
    fn browser_search_merges_only_the_matching_query_without_replacing_peer_platforms() {
        let (mut app, _dir) = synthetic_context_launcher();
        app.search_input = "合成主播".into();
        app.search_generation = 7;
        app.login_generation = 3;
        app.web_assist_pending = true;
        let mut peer = synthetic_search_candidate();
        peer.platform = Platform::Bili;
        app.search_results.push(peer.clone());
        let result = synthetic_search_candidate();
        for (id, text) in [(6, "合成主播"), (7, "旧搜索词"), (7, "合成主播")] {
            app.event_sender
                .send(Event::Login {
                    id: 3,
                    platform: Platform::Douyin,
                    update: LoginUpdate::BrowserRows {
                        search_id: id,
                        search_text: text.into(),
                        rows: vec![result.clone()],
                    },
                })
                .unwrap();
            app.poll_events();
            if id != 7 || text != "合成主播" {
                assert_eq!(app.search_results, [peer.clone()]);
            }
        }
        assert_eq!(app.search_results, [peer, result]);
        assert!(!app.search_refresh_after_login);
    }

    #[test]
    fn clearing_douyin_assist_profiles_only_touches_its_own_directories() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("synthetic-ui")).unwrap();
        let data_root = store.root().to_owned();
        let browser_root = data_root.join("browser-login");
        let douyin = browser_root.join("douyin-0123456789abcdef0123456789abcdef");
        let huya = browser_root.join("huya-0123456789abcdef0123456789abcdef");
        std::fs::create_dir_all(&douyin).unwrap();
        std::fs::create_dir_all(&huya).unwrap();
        std::fs::write(douyin.join("Preferences"), "synthetic").unwrap();
        let context = egui::Context::default();
        let mut app = Launcher::from_context(&context, store);
        app.snapshot
            .credentials
            .imported
            .insert(Platform::Douyin, true);
        app.login_message = "登录已保存".into();
        assert!(app.send_store(StoreAction::AccountLogout(Platform::Douyin)));
        assert!(app.login_message.is_empty());
        app.health_all_requested = true;
        app.maybe_start_health_checks(&context);
        assert!(app.health_all_requested && !app.health_busy);
        assert!(!app.health_attempts.contains_key(&Platform::Douyin));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while (app.storage_pending > 0 || !app.account_exit_pending.is_empty())
            && std::time::Instant::now() < deadline
        {
            app.poll_events();
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.storage_pending, 0);
        assert!(app.account_exit_pending.is_empty());
        assert!(!douyin.exists(), "the Douyin assist profile is removed");
        assert!(huya.exists(), "another platform's profile is untouched");
        assert!(
            app.status.contains("清理") && app.status.contains("1 个"),
            "unexpected status: {}",
            app.status
        );
    }

    #[test]
    fn page_keys_include_the_footer_update_entry() {
        let keys: Vec<&str> = Page::ALL.iter().map(|page| page.key()).collect();
        assert_eq!(
            keys,
            [
                "favorites",
                "recent",
                "lookup",
                "sessions",
                "players",
                "danmaku",
                "accounts",
                "data",
                "updates"
            ]
        );
        for page in Page::ALL {
            assert_eq!(Page::from_key(page.key()), Some(page));
            assert!(!page.title().is_empty());
            assert!(!page.subtitle().is_empty());
            assert!(!page.idle_hint().is_empty());
        }
        for removed in ["play", "history", "settings", "about", "search"] {
            assert_eq!(Page::from_key(removed), None, "{removed} must not page");
        }
        assert_eq!(
            Page::from_key(" FAVORITES "),
            None,
            "keys are exact literals"
        );
    }

    #[test]
    fn ui_shot_page_selection_is_keyed_and_rejects_unknown_pages() {
        let (mut app, _directory) = synthetic_context_launcher();
        assert!(app.shot_select_page("data"));
        assert_eq!(app.page, Page::Data);
        assert!(app.shot_select_page("favorites"));
        assert_eq!(app.page, Page::Favorites);
        assert!(!app.shot_select_page("nope"));
        assert_eq!(app.page, Page::Favorites, "an unknown key must not page");
    }

    #[test]
    fn launcher_settings_worker_persists_each_control_without_other_drafts() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("store");
        let store = Store::open(root.clone()).unwrap();
        let expected_buffer = store.settings().playback.buffer_mode;
        let (actions, receiver) = mpsc::channel();
        let (events, replies) = mpsc::channel();
        spawn_store_worker(store, receiver, events, egui::Context::default());
        for action in [
            StoreAction::SaveFont(Some("harmony".into()), None),
            StoreAction::SaveFont(None, Some(115)),
            StoreAction::SaveAutoStart(false),
            StoreAction::SaveDarkMode(false),
            StoreAction::SaveScMode(ScMode::Badge),
            StoreAction::SaveEnhancement(Enhancement::High),
        ] {
            actions.send(action).unwrap();
            let Event::Storage { message, .. } = replies
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
            else {
                panic!("missing settings reply")
            };
            assert!(message.is_ok(), "{message:?}");
        }
        let saved = Store::open(root).unwrap();
        assert_eq!(saved.settings().ui_font_key, "harmony");
        assert_eq!(saved.settings().ui_font_percent, 115);
        assert!(!saved.settings().auto_start);
        assert!(!saved.settings().dark_mode);
        assert_eq!(saved.settings().overlay.sc_mode, ScMode::Badge);
        assert_eq!(saved.settings().playback.enhancement, Enhancement::High);
        assert_eq!(saved.settings().playback.buffer_mode, expected_buffer);
    }

    #[test]
    fn follow_live_does_not_overwrite_saved_preferences_or_leak_the_favorite_name() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.launch_buffer = Some(BufferMode::FollowLive);
        let mut launch = app.launch_settings();
        assert_eq!(launch.playback.buffer_mode, BufferMode::FollowLive);
        assert_eq!(
            app.snapshot.settings.playback.buffer_mode,
            BufferMode::LowLatency
        );
        assert_eq!(app.playback_draft.buffer_mode, BufferMode::LowLatency);
        launch.playback.favorite_title = Some("local-only-title".into());
        let sent = serde_json::to_string(&launch).unwrap();
        assert!(!sent.contains("local-only-title"));
        assert_eq!(
            serde_json::from_str::<Settings>(&sent)
                .unwrap()
                .playback
                .buffer_mode,
            BufferMode::FollowLive
        );
        assert_eq!(
            serde_json::from_str::<PlaybackPreferences>("{}")
                .unwrap()
                .buffer_mode,
            BufferMode::LowLatency
        );
        for (i, mode) in BufferMode::ALL.iter().enumerate() {
            assert_eq!(mode.index(), i);
        }
    }

    #[test]
    fn launch_overrides_only_touch_this_playback() {
        let (mut app, _directory) = synthetic_context_launcher();
        app.snapshot.settings.playback.buffer_mode = BufferMode::LowLatency;
        app.snapshot.settings.overlay.enabled = true;
        app.playback_draft.buffer_mode = BufferMode::Stable;
        app.overlay_draft.sc_mode = ScMode::Off;
        app.launch_danmaku = 2;
        let settings = app.launch_settings();
        assert_eq!(settings.playback.buffer_mode, BufferMode::Stable);
        assert!(!settings.overlay.enabled, "本次播放 can disable danmaku");
        assert_eq!(settings.overlay.sc_mode, ScMode::Off);
        // The saved snapshot is never mutated by the per-play overrides.
        assert_eq!(
            app.snapshot.settings.playback.buffer_mode,
            BufferMode::LowLatency
        );
        assert!(app.snapshot.settings.overlay.enabled);
        // "跟随设置" keeps the saved value, and the force-on override wins.
        app.launch_danmaku = 0;
        assert!(app.launch_settings().overlay.enabled);
        app.snapshot.settings.auto_start = false;
        assert!(!app.launch_settings().auto_start);
        app.snapshot.settings.overlay.enabled = false;
        app.launch_danmaku = 1;
        assert!(app.launch_settings().overlay.enabled);
        assert!(app.launch_settings().auto_start);
    }

    /// Drive the production workbench dropdown inside headless egui frames: a
    /// click opens the popup, the popup must survive following frames (the old
    /// Memory::toggle_popup implementation was cleared by egui every frame), a
    /// row click selects and closes it, and an outside click also closes it.
    #[test]
    fn workbench_dropdown_persists_opens_selects_and_closes() {
        use crate::gui::theme;
        use crate::gui::workbench::{Btn, Pal, dropdown};
        let context = egui::Context::default();
        theme::install_preview_fonts(&context);
        theme::apply(&context, true);
        let pal = Pal::of(theme::ThemeMode::Dark);
        let rect = egui::Rect::from_min_size(egui::pos2(40.0, 40.0), egui::vec2(140.0, 28.0));
        let items = ["甲", "乙", "丙"];
        let mut selected = 0usize;
        let mut popup_id: Option<egui::Id> = None;
        let mut popup_pos: Option<egui::Pos2> = None;
        let mut response_changed = false;
        let last_clicked = std::cell::Cell::new(false);
        let last_open_inside = std::cell::Cell::new(false);
        let trace = std::cell::RefCell::new(Vec::<String>::new());
        let mut frame = |time: f64,
                         events: Vec<egui::Event>,
                         selected: &mut usize,
                         popup_id: &mut Option<egui::Id>,
                         popup_pos: &mut Option<egui::Pos2>,
                         changed: &mut bool| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = context.run(input, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        let response = dropdown(ui, rect, "test-dropdown", selected, &items, &pal);
                        if response.changed() {
                            *changed = true;
                        }
                        let id = egui::Popup::default_response_id(&response);
                        *popup_id = Some(id);
                        *popup_pos = egui::Popup::position_of_id(ctx, id);
                        last_clicked.set(response.clicked());
                        last_open_inside.set(egui::Popup::is_id_open(ctx, id));
                        trace.borrow_mut().push(format!(
                            "clicked={} open={} any_click={} hovered={}",
                            response.clicked(),
                            egui::Popup::is_id_open(ctx, id),
                            ctx.input(|i| i.pointer.any_click()),
                            response.hovered()
                        ));
                    });
            });
        };
        let press = |pos: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                },
            ]
        };
        let release = |pos: egui::Pos2| {
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::default(),
            }]
        };
        // Frame 0: build the widget so it exists before any pointer input.
        frame(
            0.0,
            Vec::new(),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        let id = popup_id.expect("dropdown must register a popup id");
        assert!(!egui::Popup::is_id_open(&context, id));
        // Frames 1-2: press then release on the closed dropdown opens it.
        frame(
            0.1,
            press(rect.center()),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        frame(
            0.2,
            release(rect.center()),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        assert!(
            last_clicked.get(),
            "the press/release sequence must register as a click"
        );
        assert!(
            egui::Popup::is_id_open(&context, id),
            "a click must open the dropdown popup; trace={:?}",
            trace.borrow()
        );
        // Frame 3: no input at all. The popup must still be open (regression:
        // the previous implementation closed itself after one frame).
        frame(
            0.3,
            Vec::new(),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        assert!(
            egui::Popup::is_id_open(&context, id),
            "the popup must survive frames without input"
        );
        // Frames 4-5: press then release on the second row selects it and closes.
        // The popup is anchored to the trigger's bottom-left with a 2px gap and
        // a 6px menu margin, then 24px rows with 2px spacing.
        let margin = f32::from(context.style().spacing.menu_margin.top);
        let row_center = egui::pos2(
            rect.center().x,
            rect.bottom() + 2.0 + margin + 24.0 + 2.0 + 12.0,
        );
        frame(
            0.4,
            press(row_center),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        frame(
            0.5,
            release(row_center),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        assert_eq!(selected, 1, "clicking a row must select that item");
        assert!(response_changed, "the selection change must be reported");
        assert!(
            !egui::Popup::is_id_open(&context, id),
            "selecting a row must close the popup"
        );
        // Frames 6-7: reopen with the button itself.
        frame(
            0.6,
            press(rect.center()),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        frame(
            0.7,
            release(rect.center()),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        assert!(
            egui::Popup::is_id_open(&context, id),
            "second click reopens"
        );
        // Frames 8-9: click far outside closes it without changing the value.
        let outside = egui::pos2(700.0, 550.0);
        frame(
            0.8,
            press(outside),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        frame(
            0.9,
            release(outside),
            &mut selected,
            &mut popup_id,
            &mut popup_pos,
            &mut response_changed,
        );
        assert!(
            !egui::Popup::is_id_open(&context, id),
            "an outside click must close the dropdown"
        );
        assert_eq!(selected, 1, "outside clicks must not change the value");
        let _ = Btn::Secondary;
    }
}
