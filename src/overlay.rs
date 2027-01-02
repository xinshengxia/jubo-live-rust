//! A separate, mouse-transparent native overlay for the danmaku receiver.
//! Window following uses only this process's own overlay window and read-only
//! player queries; it never changes the foreground window or sends input.
//!
//! The rendering policy below is split into pure functions so visibility,
//! DPI conversion, card lifetime and font clamping can be tested offline
//! without creating a window or contacting a live platform.

use crate::auth::CookieVault;
use crate::chat_pipeline::{AdmissionSkip, ChatPipeline, PendingMessage};
use crate::core::{EmoteSizeMode, OverlaySettings, PercentRect, ScMode, Target, TextBorderStyle};
use crate::danmaku::{
    self, Cancellation, DanmakuEvent, LaneScheduler, LiveEvent, LiveEventKind, SuperChat,
};
use anyhow::{Context, Result, anyhow, ensure};
use eframe::egui::{self, Color32, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2};
use std::sync::{
    Arc, Mutex,
    mpsc::{Receiver, SyncSender},
};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

// ---- display policy constants (pure, offline-testable) --------------------

pub const MIN_FONT_SIZE: f32 = 12.0;
pub const MAX_FONT_SIZE: f32 = 72.0;
pub const DEFAULT_FONT_SIZE: f32 = 25.0;
pub const FONT_STEP: f32 = 2.0;
const MIN_DPI: f32 = 0.5;
const MAX_DPI: f32 = 4.0;
const LINE_HEIGHT_FACTOR: f32 = 1.35;
/// Hard cap for simultaneously animating danmaku; bursts are dropped, never queued forever.
/// The effective cap comes from the user setting (MaxOnScreen, 10-600 in the
/// legacy renderer); this is only the absolute ceiling.
pub const MAX_ACTIVE_DANMAKU: usize = 600;
// The configured display delay and reserved slot are already in release_at.
const CHAT_FRESHNESS_GRACE: Duration = Duration::from_secs(5);
const MAX_DANMAKU_PER_FRAME: usize = 32;
/// Hard cap of retained paid-message cards. The legacy renderer kept up to 200
/// cards and scrolled the overflow instead of dropping cards.
pub const MAX_SC_CARDS: usize = 200;
/// Legacy renderer geometry (B站 full-screen SC widget): card width 270 px,
/// margin 10 px, card gap 4 px, at 100% scale.
pub const SC_CARD_BASE_WIDTH: f32 = 270.0;
pub const SC_CARD_MARGIN: f32 = 10.0;
pub const SC_CARD_GAP: f32 = 4.0;
pub const SC_TEXT_MAX_CHARS: usize = 240;
pub const SC_USER_MAX_CHARS: usize = 24;
const SC_ID_MAX_CHARS: usize = 64;
/// Upper bound for the user scale; also the hard bound used by the settings UI.
pub const SC_SCALE_MIN_PERCENT: u16 = 60;
pub const SC_SCALE_MAX_PERCENT: u16 = 200;
/// Legacy renderer kept the newest message's first 12 characters in the badge.
pub const SC_BADGE_PREVIEW_CHARS: usize = 12;
const STATUS_VISIBLE_SECS: f32 = 5.0;
const FEEDBACK_VISIBLE_SECS: f32 = 2.5;
/// A terminal connection error is shown this long, then the overlay closes.
pub const FATAL_DISPLAY_SECS: f32 = 5.0;
/// Safety net: the follow thread always exits this long after a fatal error,
/// even if the hidden overlay never received a repaint to process it.
const FOLLOW_FATAL_EXIT_SECS: f32 = 10.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientArea {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

/// Pure policy, tested without creating or manipulating a real window.
/// The overlay only follows a live player that owns the foreground; a minimized
/// player or a degenerate client area keeps it hidden. Coordinates are virtual
/// screen coordinates, so negative origins (a monitor left of the primary) work.
pub fn should_show(
    process_alive: bool,
    window_exists: bool,
    minimized: bool,
    foreground_player: bool,
    area: Option<ClientArea>,
) -> bool {
    process_alive
        && window_exists
        && !minimized
        && foreground_player
        && area.is_some_and(|a| a.width >= 16 && a.height >= 16)
}

/// Live overlay settings shared between the egui app (hot reload / hotkeys)
/// and the native follow thread (window policy + global hotkey registration).
#[derive(Debug, Clone)]
pub struct LiveOptions {
    pub version: u64,
    pub options: OverlaySettings,
}
pub type SharedOptions = Arc<Mutex<LiveOptions>>;

pub fn shared_options(options: OverlaySettings) -> SharedOptions {
    Arc::new(Mutex::new(LiveOptions {
        version: 0,
        options,
    }))
}

/// Isolated data directory from the global --data-dir argument.
pub fn data_dir_from_args() -> Option<std::path::PathBuf> {
    std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .windows(2)
        .find(|pair| pair[0] == "--data-dir")
        .map(|pair| std::path::PathBuf::from(&pair[1]))
}

/// Initialises the bounded, redacted diagnostic log for this overlay process
/// (<data>/logs/overlay.log). No-op when the caller did not pass --data-dir.
fn init_overlay_diag(dir: Option<&std::path::Path>) {
    if let Some(dir) = dir {
        crate::diag::init(dir.join("logs"));
    }
}

fn overlay_log(level: crate::diag::Level, message: &str) {
    crate::diag::log("overlay", level, message);
}

// ---- font, DPI and hint policy -------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplaySettings {
    /// Danmaku glyph height in physical pixels, independent of Windows scaling.
    pub font_size: f32,
    /// F9: show the scrolling danmaku layer.
    pub danmaku_visible: bool,
    /// F10: show the paid-message (SC) card stack.
    pub super_chat_visible: bool,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        Self {
            font_size: DEFAULT_FONT_SIZE,
            danmaku_visible: true,
            super_chat_visible: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayHotkey {
    FontSmaller,
    FontLarger,
    ToggleDanmaku,
    ToggleSuperChat,
    /// Configurable global actions (legacy 11 Hotkey* fields).
    CycleSuperChat,
    ToggleOverlay,
    AreaLarger,
    AreaSmaller,
    SpeedFaster,
    SpeedSlower,
    DelayLess,
    DelayMore,
}

/// Maps one configurable legacy hotkey action onto the overlay event channel.
pub fn overlay_hotkey_for(action: crate::hotkeys::HotkeyAction) -> OverlayHotkey {
    use crate::hotkeys::HotkeyAction as A;
    match action {
        A::ToggleDanmaku => OverlayHotkey::ToggleDanmaku,
        A::CycleSc => OverlayHotkey::CycleSuperChat,
        A::ToggleOverlay => OverlayHotkey::ToggleOverlay,
        A::FontUp => OverlayHotkey::FontLarger,
        A::FontDown => OverlayHotkey::FontSmaller,
        A::AreaUp => OverlayHotkey::AreaLarger,
        A::AreaDown => OverlayHotkey::AreaSmaller,
        A::SpeedUp => OverlayHotkey::SpeedFaster,
        A::SpeedDown => OverlayHotkey::SpeedSlower,
        A::DelayLess => OverlayHotkey::DelayLess,
        A::DelayMore => OverlayHotkey::DelayMore,
    }
}

/// Maps one fixed F7-F10 action (registered by the overlay while the player is
/// foreground) onto the same overlay event channel as the configurable ones.
pub fn fixed_overlay_hotkey_for(action: crate::hotkeys::FixedOverlayAction) -> OverlayHotkey {
    use crate::hotkeys::FixedOverlayAction as F;
    match action {
        F::FontSmaller => OverlayHotkey::FontSmaller,
        F::FontLarger => OverlayHotkey::FontLarger,
        F::ToggleDanmaku => OverlayHotkey::ToggleDanmaku,
        F::ToggleSuperChat => OverlayHotkey::ToggleSuperChat,
    }
}

/// Win32 can leave a WM_HOTKEY queued after its registration is released. Gate
/// both ranges at delivery time so a focus change or disabling hotkeys cannot
/// apply a stale F7-F10 event to the previous session.
pub fn active_overlay_hotkey(
    event: crate::hotkeys::HotkeyEvent,
    active: bool,
) -> Option<OverlayHotkey> {
    if !active {
        return None;
    }
    Some(match event {
        crate::hotkeys::HotkeyEvent::Action(action) => overlay_hotkey_for(action),
        crate::hotkeys::HotkeyEvent::Fixed(action) => fixed_overlay_hotkey_for(action),
    })
}

/// Display-area hotkey steps (legacy AreaSteps: full / 3/4 / half / quarter).
pub const DISPLAY_AREA_STEPS: [u8; 4] = [100, 75, 50, 25];
/// Speed hotkey steps (legacy SpeedSteps + labels).
pub const SPEED_STEPS: [u16; 5] = [60, 80, 100, 130, 170];
/// Delay hotkey step in milliseconds (legacy StepDelay).
pub const DELAY_STEP_MS: u16 = 500;

/// Private path supplied only by the launcher for this mpv session.
pub const ENV_MPV_STATE: &str = "JUBO_MPV_STATE";

/// The launcher scopes the initial SC style to one overlay process and PID.
pub(crate) const ENV_ROOM_SC: &str = "JUBO_ROOM_SC";

#[cfg(any(windows, test))]
pub(crate) fn room_sc_token(pid: u32, mode: ScMode) -> String {
    let value = match mode {
        ScMode::Full => "full",
        ScMode::Compact => "compact",
        ScMode::Badge => "badge",
        ScMode::Off => "off",
    };
    format!("{pid}:{value}")
}

#[cfg(any(windows, test))]
fn read_room_sc(pid: u32, value: &str) -> Option<ScMode> {
    let (owner, mode) = value.split_once(':')?;
    if pid == 0 || owner.parse::<u32>().ok()? != pid {
        return None;
    }
    match mode {
        "full" => Some(ScMode::Full),
        "compact" => Some(ScMode::Compact),
        "badge" => Some(ScMode::Badge),
        "off" => Some(ScMode::Off),
        _ => None,
    }
}

#[cfg(any(windows, test))]
fn mpv_overlay_detached(state: &Path, pid: u32) -> bool {
    let Some(session) = state
        .parent()
        .and_then(Path::file_name)
        .and_then(|v| v.to_str())
    else {
        return false;
    };
    state.is_absolute()
        && pid != 0
        && session.len() == 32
        && session.bytes().all(|b| b.is_ascii_hexdigit())
        && state.file_name().and_then(|v| v.to_str())
            == Some(format!("session-{session}.state.txt").as_str())
        && crate::player_metrics::mpv_detached(state, pid)
}

fn adjacent_step<T: Ord + Copy>(steps: &[T], value: T, increase: bool) -> Option<T> {
    let presets = steps.iter().copied();
    if increase {
        presets.filter(|step| *step > value).min()
    } else {
        presets.filter(|step| *step < value).max()
    }
}

/// Native hotkeys are registered only while this overlay's player is foreground.
pub fn hotkey_for(key: egui::Key) -> Option<OverlayHotkey> {
    match key {
        egui::Key::F7 => Some(OverlayHotkey::FontSmaller),
        egui::Key::F8 => Some(OverlayHotkey::FontLarger),
        egui::Key::F9 => Some(OverlayHotkey::ToggleDanmaku),
        egui::Key::F10 => Some(OverlayHotkey::ToggleSuperChat),
        _ => None,
    }
}

impl DisplaySettings {
    /// Apply one shortcut at runtime (settings are intentionally not persisted).
    pub fn apply(&mut self, hotkey: OverlayHotkey) -> String {
        match hotkey {
            OverlayHotkey::FontSmaller => {
                self.adjust_font(-1.0);
                format!("字号 {} px", self.font_size.round() as i32)
            }
            OverlayHotkey::FontLarger => {
                self.adjust_font(1.0);
                format!("字号 {} px", self.font_size.round() as i32)
            }
            OverlayHotkey::ToggleDanmaku => {
                self.danmaku_visible = !self.danmaku_visible;
                if self.danmaku_visible {
                    "弹幕已显示".into()
                } else {
                    "弹幕已隐藏（F9 恢复）".into()
                }
            }
            OverlayHotkey::ToggleSuperChat => {
                self.super_chat_visible = !self.super_chat_visible;
                if self.super_chat_visible {
                    "SC 卡片已显示".into()
                } else {
                    "SC 卡片已隐藏（F10 恢复）".into()
                }
            }
            // The remaining actions need the overlay settings/pipeline and are
            // handled by Overlay::apply_extended_hotkey.
            _ => String::new(),
        }
    }
    pub fn adjust_font(&mut self, steps: f32) -> f32 {
        self.font_size = step_font_size(self.font_size, steps);
        self.font_size
    }
}

pub const ENV_FONT_PX: &str = "LIVE_HUB_OVERLAY_FONT_PX";
pub const ENV_DANMAKU: &str = "LIVE_HUB_OVERLAY_DANMAKU";
pub const ENV_SUPER_CHAT: &str = "LIVE_HUB_OVERLAY_SC";

/// Diagnostic acceptance switches. Both are opt-in, default-off environment
/// variables used only by the local real-window acceptance harness; a product
/// launch never sets them. The fixture path replaces the platform receiver with
/// a bounded, synthetic event list (no network), and the force-show switch
/// relaxes only the foreground-player requirement so a window can be inspected
/// without stealing the user's foreground focus. Cloaking, minimize, hidden-
/// window, process-exit and client-area gates keep their production behaviour.
pub const ENV_FIXTURE: &str = "LIVE_HUB_OVERLAY_FIXTURE";
pub const ENV_DIAG_FORCE_SHOW: &str = "LIVE_HUB_OVERLAY_DIAG_FORCE_SHOW";
/// Diagnostic stderr trace for acceptance runs; off by default.
pub const ENV_DIAG_LOG: &str = "LIVE_HUB_OVERLAY_DIAG_LOG";
/// Diagnostic freeze: after N milliseconds the overlay paints one static frame
/// (time stops advancing). Only for offline screenshot evidence: PrintWindow on
/// an off-screen layered/GL window can otherwise blend consecutive frames and
/// show fake motion trails. Never set by a product launch.
pub const ENV_DIAG_FREEZE_MS: &str = "LIVE_HUB_OVERLAY_DIAG_FREEZE_MS";

fn diag_log(message: &str) {
    if std::env::var_os(ENV_DIAG_LOG).is_some() {
        eprintln!("[overlay-diag] {message}");
    }
}

/// Optional launch-time overrides. The window is NOACTIVATE, so the F7-F10
/// shortcuts are only reachable when it holds keyboard focus; these variables
/// make the same display settings reachable without touching the player.
pub fn settings_from_env(get: impl Fn(&str) -> Option<String>) -> DisplaySettings {
    let mut settings = DisplaySettings::default();
    if let Some(value) = get(ENV_FONT_PX) {
        if let Ok(parsed) = value.trim().parse::<f32>() {
            settings.font_size = clamp_font_size(parsed);
        }
    }
    if let Some(value) = get(ENV_DANMAKU) {
        settings.danmaku_visible = parse_visible(&value, settings.danmaku_visible);
    }
    if let Some(value) = get(ENV_SUPER_CHAT) {
        settings.super_chat_visible = parse_visible(&value, settings.super_chat_visible);
    }
    settings
}

fn parse_visible(value: &str, fallback: bool) -> bool {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "show" => true,
        "0" | "off" | "false" | "hide" => false,
        _ => fallback,
    }
}

/// Diagnostic-only force-show switch; with it unset the foreground gate is
/// unchanged. Parsed through a caller-supplied getter so the policy is testable
/// without mutating the process environment.
pub fn diag_force_show_from(get: impl Fn(&str) -> Option<String>) -> bool {
    get(ENV_DIAG_FORCE_SHOW).is_some_and(|value| value.trim() == "1")
}

/// Parses the opt-in freeze switch; invalid or zero values disable it.
pub fn diag_freeze_ms_from(get: impl Fn(&str) -> Option<String>) -> Option<f64> {
    get(ENV_DIAG_FREEZE_MS)
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|millis| (100..=600_000).contains(millis))
        .map(|millis| millis as f64)
}

// ---- diagnostic acceptance fixture (no network) ---------------------------

const MAX_FIXTURE_BYTES: u64 = 256 * 1024;
const MAX_FIXTURE_EVENTS: usize = 256;
const FIXTURE_INTERVAL_MS: u64 = 320;
const FIXTURE_MAX_DELAY_MS: u64 = 120_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixturePlan {
    pub initial_delay_ms: u64,
    pub interval_ms: u64,
    pub events: Vec<DanmakuEvent>,
}

#[derive(serde::Deserialize)]
struct FixtureFile {
    #[serde(default)]
    initial_delay_ms: u64,
    #[serde(default)]
    interval_ms: Option<u64>,
    events: Vec<DanmakuEvent>,
}

/// Parses the diagnostic fixture. It stays local and bounded: a strict size and
/// event cap, clamped timing and no partial playback on malformed input.
pub fn parse_fixture(text: &str) -> Result<FixturePlan> {
    ensure!(
        text.len() as u64 <= MAX_FIXTURE_BYTES,
        "诊断夹具超过 256 KiB"
    );
    let file: FixtureFile = serde_json::from_str(text).context("诊断夹具不是合法 JSON")?;
    ensure!(!file.events.is_empty(), "诊断夹具没有事件");
    ensure!(
        file.events.len() <= MAX_FIXTURE_EVENTS,
        "诊断夹具事件超过 256 条"
    );
    Ok(FixturePlan {
        initial_delay_ms: file.initial_delay_ms.min(FIXTURE_MAX_DELAY_MS),
        interval_ms: file
            .interval_ms
            .unwrap_or(FIXTURE_INTERVAL_MS)
            .clamp(1, 10_000),
        events: file.events,
    })
}

/// Sleeps in small slices so cancellation shuts the fixture thread down promptly.
fn fixture_sleep(cancellation: &Cancellation, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if cancellation.is_cancelled() {
            return false;
        }
        thread::sleep(remaining.min(Duration::from_millis(25)));
    }
    !cancellation.is_cancelled()
}

/// Replaces the platform receiver for acceptance runs only. Events flow through
/// the same bounded channel the real decoders use.
fn run_fixture(
    path: &Path,
    sender: crate::danmaku::EventSender,
    cancellation: Cancellation,
) -> Result<()> {
    let metadata = std::fs::metadata(path).context("无法读取覆盖层诊断夹具")?;
    ensure!(metadata.is_file(), "覆盖层诊断夹具不是普通文件");
    ensure!(metadata.len() <= MAX_FIXTURE_BYTES, "诊断夹具超过 256 KiB");
    let text = std::fs::read_to_string(path).context("覆盖层诊断夹具不是 UTF-8 文本")?;
    let plan = parse_fixture(&text)?;
    if !fixture_sleep(&cancellation, Duration::from_millis(plan.initial_delay_ms)) {
        return Ok(());
    }
    for event in plan.events {
        if !matches!(danmaku::emit(&sender, event), danmaku::Delivery::Sent) {
            return Ok(());
        }
        if !fixture_sleep(&cancellation, Duration::from_millis(plan.interval_ms)) {
            return Ok(());
        }
    }
    Ok(())
}

/// One-line disposable hint rendered in the overlay corner.
pub fn hint_text(settings: &DisplaySettings) -> String {
    let danmaku = if settings.danmaku_visible {
        "弹幕开"
    } else {
        "弹幕关"
    };
    let super_chat = if settings.super_chat_visible {
        "SC开"
    } else {
        "SC关"
    };
    format!(
        "F7/F8 字号 {}px · F9 {danmaku} · F10 {super_chat}",
        settings.font_size.round() as i32
    )
}

// If a left-side stack fills the player height, keep the whole hint group
// beside it when possible. Otherwise hide only the permanent shortcut legend.
fn status_placement(
    canvas: Rect,
    lines: &[Rect; 3],
    active: &[danmaku::FlyingDanmaku],
    sc: Option<Rect>,
) -> (Vec2, bool) {
    let lift = status_lift(canvas, lines, active, sc);
    let up = Vec2::new(0.0, -lift);
    let Some(obstacle) = sc else {
        return (up, false);
    };
    if !lines
        .iter()
        .any(|line| line.translate(up).intersect(obstacle).is_positive())
    {
        return (up, false);
    }
    let bounds = lines.iter().copied().fold(Rect::NOTHING, Rect::union);
    let right = Vec2::new(obstacle.right() + 2.0 - bounds.left(), 0.0);
    if right.x > 0.0 && bounds.right() + right.x <= canvas.right() {
        let shifted = lines.map(|line| line.translate(right));
        return (
            right - Vec2::new(0.0, status_lift(canvas, &shifted, active, sc)),
            false,
        );
    }
    (up, lines[0].translate(up).intersect(obstacle).is_positive())
}

/// Move all visible hints together. Each horizontally overlapping pair forbids
/// a range of upward shifts. Merge just the ranges touching the original stack.
fn status_lift(
    canvas: Rect,
    lines: &[Rect],
    active: &[danmaku::FlyingDanmaku],
    sc: Option<Rect>,
) -> f32 {
    let blocked = active
        .iter()
        .filter(|item| {
            matches!(
                item.message.mode,
                danmaku::DanmakuMode::Bottom | danmaku::DanmakuMode::Top
            )
        })
        .map(|item| {
            Rect::from_min_size(
                canvas.min + Vec2::new(item.x(item.start), item.y),
                Vec2::new(item.width, item.height),
            )
        })
        .chain(sc)
        .flat_map(|row| {
            lines.iter().filter_map(move |line| {
                (line.left() < row.right() && line.right() > row.left())
                    .then_some((line.top() - row.bottom(), line.bottom() - row.top()))
            })
        });
    // No allocation or sorting for ordinary frames, including subtitle-safe areas.
    if !blocked.clone().any(|(start, end)| start < 0.0 && end > 0.0) {
        return 0.0;
    }
    let mut blocked: Vec<_> = blocked.collect();
    blocked.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut lift = 0.0_f32;
    for (start, end) in blocked {
        if start >= lift {
            break;
        }
        lift = lift.max(end);
    }
    // In a tiny window, preserve the original notices instead of pushing an
    // error off the top edge or taking another lane away from the chat.
    if lines.iter().any(|line| line.top() - lift < canvas.top()) {
        return 0.0;
    }
    lift
}

pub fn clamp_font_size(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
    } else {
        DEFAULT_FONT_SIZE
    }
}

pub fn step_font_size(current: f32, steps: f32) -> f32 {
    let base = clamp_font_size(current);
    if !steps.is_finite() {
        return base;
    }
    clamp_font_size(base + steps * FONT_STEP)
}

/// Windows display scaling, clamped so a bogus value can never explode layout math.
pub fn dpi_scale(pixels_per_point: f32) -> f32 {
    if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
        pixels_per_point.clamp(MIN_DPI, MAX_DPI)
    } else {
        1.0
    }
}

/// The configured font size is a physical-pixel height, so the danmaku keeps the
/// same on-screen size next to the video regardless of Windows scaling. egui
/// renders in points, therefore divide by the display scale.
pub fn font_points(font_size: f32, pixels_per_point: f32) -> f32 {
    (clamp_font_size(font_size) / dpi_scale(pixels_per_point)).clamp(8.0, 96.0)
}

pub fn line_height_points(font_size: f32, pixels_per_point: f32) -> f32 {
    font_points(font_size, pixels_per_point) * LINE_HEIGHT_FACTOR
}

/// Cross-screen duration for the current speed setting, in seconds. The legacy
/// renderer crosses the picture in a fixed duration, not at a fixed pixel
/// speed, so long messages move faster and every message stays on screen for
/// the same amount of time.
pub fn danmaku_duration_secs(speed_percent: u16) -> f64 {
    crate::danmaku::crossing_duration_secs(speed_percent)
}

/// Vertical band used by scrolling danmaku: the configured picture-height
/// percentage, minus the anti-block-subtitle strip. Mirrors the legacy
/// areaHeight rule (only applied when the display area is larger than 40%).
pub fn danmaku_area_points(
    height_points: f32,
    display_area_percent: u8,
    bottom_safe_percent: u8,
) -> f32 {
    if !height_points.is_finite() || height_points <= 0.0 {
        return 0.0;
    }
    let display = f32::from(display_area_percent.clamp(10, 100)) / 100.0;
    let mut area = height_points * display;
    if display_area_percent > 40 && bottom_safe_percent > 0 {
        area *= 1.0 - f32::from(bottom_safe_percent.min(50)) / 100.0;
    }
    area.max(1.0)
}

/// Points scale of the paid-message widget. The legacy widget sizes itself in
/// physical pixels: 270*ScScale%/100*uiScale, where uiScale is the picture
/// height over the reference height (ScaleWithWindow) or the display scale.
/// Converting to egui points divides the display scale back out, so the scale
/// below is already in points.
pub fn sc_points_scale(
    scale_percent: u16,
    picture_height_points: f32,
    reference_height: u16,
    scale_with_window: bool,
) -> f32 {
    let percent =
        f32::from(scale_percent.clamp(SC_SCALE_MIN_PERCENT, SC_SCALE_MAX_PERCENT)) / 100.0;
    let window_scale = if scale_with_window && picture_height_points.is_finite() {
        (picture_height_points / f32::from(reference_height.max(180))).clamp(0.45, 4.5)
    } else {
        1.0
    };
    (percent * window_scale).clamp(0.2, 8.0)
}

/// Whether the animated danmaku layer may accept one more entry.
pub fn admit_danmaku(active: usize) -> bool {
    active < MAX_ACTIVE_DANMAKU
}

pub fn message_color(rgb: u32) -> Color32 {
    Color32::from_rgb(
        ((rgb >> 16) & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        (rgb & 0xff) as u8,
    )
}

/// Prefix label for one danmaku, mirroring the legacy BuildLabel order:
/// guard tag, fan medal, user level, user name, then the message text. Every
/// part is governed by its own display setting and all text is clipped.
pub fn message_label(message: &danmaku::DanmakuMessage, options: &OverlaySettings) -> String {
    let mut label = String::new();
    if options.show_guard && message.guard_level > 0 {
        label.push_str(match message.guard_level {
            1 => "[总督] ",
            2 => "[提督] ",
            _ => "[舰长] ",
        });
    }
    if options.show_medal {
        if let Some(medal) = &message.medal {
            if !medal.name.is_empty() && medal.level > 0 {
                label.push('[');
                label.push_str(&truncate_chars(&medal.name, 24));
                label.push_str(&medal.level.to_string());
                label.push_str("] ");
            }
        }
    }
    if options.show_user_level && message.user_level > 0 {
        label.push('U');
        label.push_str(&message.user_level.to_string());
        label.push(' ');
    }
    if options.show_user_name && !message.user.is_empty() {
        label.push_str(&truncate_chars(&message.user, 32));
        label.push_str(": ");
    }
    label.push_str(&truncate_chars(&message.text, 512));
    label
}

/// Prefix parts only (guard tag, medal, user level, user name), matching the
/// legacy BuildLabel(includeText: false). Image emoticon messages draw the image
/// first and this prefix after it, exactly like the legacy renderer.
pub fn message_prefix(message: &danmaku::DanmakuMessage, options: &OverlaySettings) -> String {
    let mut label = String::new();
    if options.show_guard && message.guard_level > 0 {
        label.push_str(match message.guard_level {
            1 => "[总督] ",
            2 => "[提督] ",
            _ => "[舰长] ",
        });
    }
    if options.show_medal {
        if let Some(medal) = &message.medal {
            if !medal.name.is_empty() && medal.level > 0 {
                label.push('[');
                label.push_str(&truncate_chars(&medal.name, 24));
                label.push_str(&medal.level.to_string());
                label.push_str("] ");
            }
        }
    }
    if options.show_user_level && message.user_level > 0 {
        label.push('U');
        label.push_str(&message.user_level.to_string());
        label.push(' ');
    }
    if options.show_user_name && !message.user.is_empty() {
        label.push_str(&truncate_chars(&message.user, 32));
        label.push_str(": ");
    }
    label
}

/// Physical danmaku font size. With window-relative scaling enabled the size
/// follows the player picture height so danmaku keep the same ratio to the
/// video, exactly like the legacy ScaleWithWindow option.
pub fn effective_font_px(
    base: f32,
    client_height_px: f32,
    reference_height: u16,
    scale_with_window: bool,
) -> f32 {
    let base = clamp_font_size(base);
    if !scale_with_window || !client_height_px.is_finite() || client_height_px <= 0.0 {
        return base;
    }
    let reference = f32::from(reference_height.max(360));
    clamp_font_size(base * (client_height_px / reference).clamp(0.5, 3.0))
}

/// Packs a platform 0xRRGGBB value into a Color32 with the given alpha.
pub fn color_with_alpha(rgb: u32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(
        ((rgb >> 16) & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        (rgb & 0xff) as u8,
        alpha,
    )
}

/// Multiplies a colour's alpha by the text-opacity percentage.
pub fn apply_text_opacity(color: Color32, percent: u8) -> Color32 {
    let alpha = u16::from(color.a()) * u16::from(percent.clamp(10, 100)) / 100;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha as u8)
}

/// Offsets painted under the glyphs for the selected edge style. The legacy
/// renderer scales the pen with the glyph size (penWidth = strokeWidth *
/// max(1, fontSize*0.05)), so a fixed 2 px outline would swallow small glyphs and
/// look thin on large ones; the offsets below follow the same rule. Shadow is a
/// single offset copy with no outline, heavy doubles the pen, outline is the
/// normal pen.
pub fn stroke_offsets(style: TextBorderStyle, width: f32, font_points: f32) -> Vec<(f32, f32)> {
    let stroke = if width.is_finite() {
        width.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let font = if font_points.is_finite() {
        font_points.clamp(6.0, 128.0)
    } else {
        25.0
    };
    let unit = (font * 0.05).max(1.0);
    match style {
        TextBorderStyle::Shadow => {
            let shift = unit.max(1.0);
            vec![(shift, shift)]
        }
        TextBorderStyle::Heavy => {
            let radius = (stroke * 2.0 * unit * 0.5).max(1.0);
            eight_directions(radius)
        }
        TextBorderStyle::Outline => {
            let radius = (stroke * unit * 0.5).max(1.0);
            eight_directions(radius)
        }
    }
}

fn eight_directions(radius: f32) -> Vec<(f32, f32)> {
    vec![
        (-radius, 0.0),
        (radius, 0.0),
        (0.0, -radius),
        (0.0, radius),
        (radius, radius),
        (-radius, -radius),
        (radius, -radius),
        (-radius, radius),
    ]
}

/// Painted size of one image emoticon in points. Small never exceeds the glyph
/// height, Platform follows the platform dimensions with a modest boost, and
/// Large may use more than one row.
pub fn emoticon_size(
    font_points: f32,
    mode: EmoteSizeMode,
    intrinsic_width: u16,
    intrinsic_height: u16,
) -> (f32, f32) {
    let font = if font_points.is_finite() {
        font_points.max(1.0)
    } else {
        DEFAULT_FONT_SIZE
    };
    let (height_factor, max_width_factor) = match mode {
        EmoteSizeMode::Small => (1.25, 4.0),
        EmoteSizeMode::Platform => (1.25, 4.0),
        EmoteSizeMode::Large => (1.8, 6.0),
    };
    let height = font * height_factor;
    let aspect = if intrinsic_width > 0 && intrinsic_height > 0 {
        f32::from(intrinsic_width) / f32::from(intrinsic_height)
    } else {
        1.0
    };
    let width = (height * aspect.max(0.05)).clamp(1.0, font * max_width_factor);
    (width, height)
}

/// Effective emote size for one message. Legacy semantics
/// (danmaku-3-render.cs `RefreshFlyingVisual`:
/// `large = EmoteSizeMode == "large" || (EmoteSizeMode == "platform" && LargeEmoticon)`)
/// mean the platform's large marker only applies in `platform` mode; an explicit
/// Small or Large choice always wins, so a user Small preference is never
/// overridden by a platform large marker.
pub fn effective_emote_size(configured: EmoteSizeMode, platform_large: bool) -> EmoteSizeMode {
    if platform_large && configured == EmoteSizeMode::Platform {
        EmoteSizeMode::Large
    } else {
        configured
    }
}

/// Text rows reserved for one image message. Only the effective Large size paints
/// taller than one row (height factor 1.8 vs a 1.25 row), so the reserved rows
/// must follow the same effective mode as the painter; otherwise a Small choice
/// still reserves two rows and a Platform message without the large marker
/// over-reserves.
fn emote_rows(
    show_images: bool,
    has_image: bool,
    configured: EmoteSizeMode,
    platform_large: bool,
) -> usize {
    let large = show_images
        && has_image
        && effective_emote_size(configured, platform_large) == EmoteSizeMode::Large;
    if large { 2 } else { 1 }
}

/// Records a highlight against a message id that has already passed admission.
///
/// The admission pipeline rewrites ids to `local-merge-N` when duplicate merging
/// is on, while the painter looks highlights up on the queued/scheduled item.
/// Storing the wire id therefore silently dropped the highlight colour; every
/// writer must pass the id of the message it actually queued.
fn remember_highlight(
    ids: &mut std::collections::BTreeSet<String>,
    highlight: bool,
    admitted_id: &str,
) {
    if highlight && ids.len() < 4096 {
        ids.insert(admitted_id.to_owned());
    }
}

/// Converts the configured opacity percentage into a byte alpha. The legacy
/// renderer multiplies the source colour's alpha by OpacityPercent/100 (rounded),
/// so 90 means "90 % opaque" (alpha 230), not "alpha byte 90".
pub fn surface_alpha(opacity_percent: u8, solid_text: bool) -> u8 {
    if solid_text {
        let percent = u16::from(opacity_percent.clamp(10, 100));
        ((percent * 255 + 50) / 100) as u8
    } else {
        255
    }
}

/// Converts reserved percent rectangles into scheduler bands in points.
pub fn reserved_bands_from_areas(areas: &[PercentRect], height_points: f32) -> Vec<(f32, f32)> {
    if !height_points.is_finite() || height_points <= 0.0 {
        return Vec::new();
    }
    areas
        .iter()
        .take(PercentRect::MAX_AREAS)
        .map(|area| {
            let top = f32::from(area.y) * height_points / 100.0;
            let bottom = (f32::from(area.y) + f32::from(area.height)) * height_points / 100.0;
            (top, bottom)
        })
        .filter(|(top, bottom)| bottom > top)
        .collect()
}

/// F10 (runtime) and the persisted mode combine here.
pub fn effective_sc_mode(super_chat_visible: bool, mode: ScMode) -> ScMode {
    if super_chat_visible {
        if mode == ScMode::Off {
            ScMode::Full
        } else {
            mode
        }
    } else {
        ScMode::Off
    }
}

/// Visible card window without scrolling. Mirrors the legacy ScMaxStack rule:
/// up to N cards stack normally; once more than N exist the view height shrinks
/// to the first N cards and the rest are reachable with the wheel. No card is
/// ever discarded here (the 200-card hard cap lives in ScCardStack).
pub fn sc_visible_count(mode: ScMode, total: usize, max_stack: u16) -> usize {
    if total == 0 {
        return 0;
    }
    match mode {
        ScMode::Off => 0,
        ScMode::Badge => 1,
        ScMode::Full | ScMode::Compact => {
            let threshold = usize::from(max_stack);
            if threshold == 0 {
                total
            } else {
                total.min(threshold)
            }
        }
    }
}

/// Legacy merge heat level: floor(log2(count)) capped at 5.
pub fn merge_level(repeat_count: u32) -> u32 {
    let mut count = repeat_count.max(1);
    let mut level = 0;
    while count >= 2 && level < 5 {
        count /= 2;
        level += 1;
    }
    level
}

/// Legacy merged-danmaku growth: 1.0 at ×1, up to max_percent/100 at ×32+.
pub fn merge_scale(repeat_count: u32, merged_max_scale_percent: u16) -> f32 {
    let max = f32::from(merged_max_scale_percent.clamp(100, 180)) / 100.0;
    1.0 + (max - 1.0) * merge_level(repeat_count) as f32 / 5.0
}

fn sc_surface_clips(rect: Rect, height: f32, ppp: f32) -> (Rect, Rect) {
    let split = ((rect.top() + height) * ppp).round() / ppp;
    (
        Rect::from_min_max(rect.min, Pos2::new(rect.right(), split)),
        Rect::from_min_max(Pos2::new(rect.left(), split), rect.max),
    )
}

/// Platform duration with the user multiplier applied; bounded so a hostile
/// or broken platform value can never keep a card forever.
pub fn sc_card_lifetime(duration_secs: u32, duration_scale_percent: u16) -> f64 {
    let scale = f64::from(duration_scale_percent.clamp(20, 400)) / 100.0;
    (card_lifetime_secs(duration_secs) * scale).clamp(0.5, 3600.0)
}

/// Per-message glyph scale when the screen is crowded (legacy
/// ShrinkWhenCrowded / CrowdedScalePercent). The budget is the legacy
/// densityBudget = min(MaxOnScreen, trackCount*2); once 80% of it is on screen
/// ordinary messages shrink. One is full size.
pub fn crowd_scale(active: usize, budget: usize, shrink: bool, crowded_percent: u8) -> f32 {
    if !shrink || budget == 0 {
        return 1.0;
    }
    if active * 10 >= budget * 8 {
        f32::from(crowded_percent.clamp(70, 100)) / 100.0
    } else {
        1.0
    }
}

/// A fixed message wider than the viewport becomes scrolling when the legacy
/// FixedOverflowToScroll option is enabled.
pub fn effective_mode(
    mode: danmaku::DanmakuMode,
    measured_width: f32,
    viewport_width: f32,
    overflow_to_scroll: bool,
) -> danmaku::DanmakuMode {
    match mode {
        danmaku::DanmakuMode::Top | danmaku::DanmakuMode::Bottom
            if overflow_to_scroll && measured_width > viewport_width.max(1.0) =>
        {
            danmaku::DanmakuMode::Scroll
        }
        other => other,
    }
}

/// Vertical band occupied by the paid-message stack. Scrolling lanes avoid it.
/// The legacy renderer checks real flight paths; reserving whole lanes is a
/// conservative approximation that can never overlap the cards.
pub fn sc_reserved_band(
    mode: ScMode,
    corner: crate::core::ScCorner,
    cards: usize,
    height_points: f32,
    margin: f32,
    estimated_card_height: f32,
) -> Option<(f32, f32)> {
    if mode == ScMode::Off
        || cards == 0
        || !height_points.is_finite()
        || height_points <= 0.0
        || !estimated_card_height.is_finite()
    {
        return None;
    }
    let band_height = (estimated_card_height * cards as f32)
        .max(1.0)
        .min(height_points * 0.6);
    if corner.bottom() {
        Some((
            (height_points - margin - band_height).max(0.0),
            height_points,
        ))
    } else {
        Some((0.0, (margin + band_height).min(height_points)))
    }
}

/// Remaining lifetime fraction of one paid-message card, drawn as the 4px
/// progress bar below the card.
pub fn sc_progress_ratio(created: f64, expires: f64, now: f64) -> f32 {
    if !created.is_finite() || !expires.is_finite() || !now.is_finite() || expires <= created {
        return 1.0;
    }
    (((expires - now) / (expires - created)) as f32).clamp(0.0, 1.0)
}

/// One paid-message card rectangle plus its close-button hotspot (points).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScCardRect {
    pub rect: Rect,
    /// Empty rect when the card has no close button (badge mode).
    pub close: Rect,
}

/// Minimal synthetic message used to run the user/text rules against a live
/// event (gift / enter / notice rows).
pub fn rule_probe_message(user: &str, text: &str, user_id: u64) -> danmaku::DanmakuMessage {
    danmaku::DanmakuMessage {
        image_url: None,
        id: String::new(),
        user: truncate_chars(user, 64),
        text: truncate_chars(text, 256),
        color: 0xffffff,
        mode: danmaku::DanmakuMode::Scroll,
        font_size: 25,
        user_id,
        user_level: 0,
        guard_level: 0,
        medal: None,
        image_width: 0,
        image_height: 0,
        image_large: false,
    }
}

/// A click resolved against the last painted paid-message layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScClick {
    None,
    /// Close the card at this painted index.
    Close(usize),
    /// Cycle the paid-message display form (legacy: full -> compact -> badge).
    Toggle(usize),
}

/// Full geometry of the paid-message stack for one frame. Cards are newest
/// first; entries outside the view keep their (possibly off-screen) geometry so
/// painting and hit testing agree, and callers clip to view.
#[derive(Debug, Clone, PartialEq)]
pub struct ScLayout {
    pub view: Rect,
    pub cards: Vec<ScCardRect>,
    /// Content height of every retained card, gaps included.
    pub total: f32,
    pub max_scroll: f32,
    pub scroll: f32,
    /// Draggable scrollbar track/thumb, when the stack overflows the view.
    pub scrollbar: Option<Rect>,
    pub thumb: Option<Rect>,
    pub width: f32,
}

/// Legacy viewport rule: top corners start at 12 px; bottom corners stick to
/// the lower edge. The content anchors to the top for top corners and to the
/// bottom for bottom corners, which makes new cards push the group up.
pub fn sc_view_top(
    area: Rect,
    bottom: bool,
    margin: f32,
    view_height: f32,
    px_to_points: f32,
) -> f32 {
    let height = area.height().max(0.0);
    let px = if px_to_points.is_finite() {
        px_to_points.clamp(0.01, 8.0)
    } else {
        1.0
    };
    if bottom {
        (height - margin - view_height).max(6.0 * px)
    } else {
        (12.0 * px).min(height)
    }
}

/// Fit the side margins and at least one compact row. The configured scale
/// remains intact when a portrait or picture-in-picture player grows again.
fn fitted_sc_scale(area: Rect, requested: f32, px: f32) -> f32 {
    let width = area.width() / (SC_CARD_BASE_WIDTH + 2.0 * SC_CARD_MARGIN);
    let height = (area.height() - 12.0 * px) / (36.0 + SC_CARD_MARGIN);
    requested.min(width).min(height).max(0.05)
}

fn fitted_sc_width(area: Rect, scale: f32) -> f32 {
    sc_card_width_points(scale).min((area.width() - 2.0 * SC_CARD_MARGIN * scale).max(1.0))
}

/// One complete paid-message layout (legacy DrawSuperChats geometry, pure).
pub fn sc_layout(
    area: Rect,
    corner: crate::core::ScCorner,
    scale: f32,
    heights: &[f32],
    scroll_threshold: u16,
    scroll: f32,
    px_to_points: f32,
) -> ScLayout {
    let px = if px_to_points.is_finite() {
        px_to_points.clamp(0.01, 8.0)
    } else {
        1.0
    };
    let scale = if scale.is_finite() { scale } else { 1.0 };
    let scale = fitted_sc_scale(area, scale, px);
    let margin = SC_CARD_MARGIN * scale;
    let gap = SC_CARD_GAP * scale;
    let width = fitted_sc_width(area, scale);
    let left = corner.left();
    let bottom = corner.bottom();
    let height = area.height().max(1.0);
    let mut total = 0.0;
    let heights: Vec<f32> = heights
        .iter()
        .map(|value| {
            if value.is_finite() {
                value.max(1.0)
            } else {
                1.0
            }
        })
        .collect();
    for card_height in &heights {
        total += card_height + gap;
    }
    let natural = (height - 12.0 * px - margin).max(1.0);
    let threshold = usize::from(scroll_threshold);
    let visible = sc_visible_count(ScMode::Full, heights.len(), scroll_threshold);
    let mut cap = 0.0;
    if threshold > 0 && heights.len() > threshold {
        for card_height in heights.iter().take(visible) {
            cap += card_height + gap;
        }
    }
    let view_height = if cap > 0.0 && cap < natural {
        cap.max(40.0).min(natural)
    } else {
        natural
    };
    let view_top = sc_view_top(area, bottom, margin, view_height, px);
    let max_scroll = (total - view_height).max(0.0);
    let scroll = if scroll.is_finite() {
        scroll.clamp(0.0, max_scroll)
    } else {
        0.0
    };
    let content_top = if bottom && total < view_height {
        view_top + (view_height - total)
    } else {
        view_top
    };
    let x = if left {
        area.left() + margin
    } else {
        area.right() - margin - width
    };
    let mut cursor = content_top - scroll;
    let mut cards = Vec::with_capacity(heights.len());
    let close_size = 16.0 * scale;
    for card_height in heights.iter().copied() {
        let y = area.top() + cursor;
        let rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, card_height));
        let close = Rect::from_min_size(
            Pos2::new(
                rect.right() - close_size - 6.0 * scale,
                rect.top() + 6.0 * scale,
            ),
            Vec2::splat(close_size),
        );
        cards.push(ScCardRect { rect, close });
        cursor += card_height + gap;
    }
    let view = Rect::from_min_size(
        Pos2::new(area.left(), area.top() + view_top),
        Vec2::new(area.width().max(1.0), view_height),
    );
    let (scrollbar, thumb) = if max_scroll > 0.5 && total > 0.0 {
        let bar_width = 8.0 * scale;
        let bar_x = if left {
            x - (bar_width + 2.0 * scale)
        } else {
            x + width + 2.0 * scale
        };
        let track = Rect::from_min_size(
            Pos2::new(bar_x, area.top() + view_top),
            Vec2::new(bar_width, view_height),
        );
        let min_thumb = (24.0 * scale).min(view_height * 0.8);
        let thumb_height = min_thumb.max(view_height * (view_height / total));
        let thumb_y = view_top + (view_height - thumb_height) * (scroll / max_scroll);
        let thumb = Rect::from_min_size(
            Pos2::new(bar_x, area.top() + thumb_y),
            Vec2::new(bar_width, thumb_height),
        );
        (Some(track), Some(thumb))
    } else {
        (None, None)
    };
    ScLayout {
        view,
        cards,
        total,
        max_scroll,
        scroll,
        scrollbar,
        thumb,
        width,
    }
}

/// Wheel scroll distance per notch, in logical points.
///
/// The legacy Win32 handler received the raw wheel delta (120 per notch) and
/// applied `scroll -= delta * 0.6`, i.e. 72 px per notch. This build records
/// notches (delta / 120) instead of raw deltas, so reusing the old 0.6
/// coefficient made one notch move **0.6 points** — a full wheel turn barely
/// moved a card. Scaling by 120 restores the legacy feel (72 points/notch).
pub const SC_WHEEL_STEP_POINTS: f32 = 72.0;

/// Wheel scrolling: notches move the stack by [`SC_WHEEL_STEP_POINTS`] and the
/// result never goes negative; a positive delta shows newer cards.
pub fn sc_scroll_after(current: f32, delta: f32, max_scroll: f32) -> f32 {
    let current = if current.is_finite() { current } else { 0.0 };
    let delta = if delta.is_finite() { delta } else { 0.0 };
    (current - delta * SC_WHEEL_STEP_POINTS).clamp(0.0, max_scroll.max(0.0))
}

/// Resolves a click against the painted card rectangles (newest first).
pub fn resolve_sc_click(cards: &[ScCardRect], point: Pos2, viewport: Rect) -> ScClick {
    if !point.x.is_finite() || !point.y.is_finite() || !viewport.contains(point) {
        return ScClick::None;
    }
    for (index, card) in cards.iter().enumerate() {
        if card.close != Rect::NOTHING && card.close.contains(point) {
            return ScClick::Close(index);
        }
    }
    for (index, card) in cards.iter().enumerate() {
        if card.rect.contains(point) {
            return ScClick::Toggle(index);
        }
    }
    ScClick::None
}

/// Badge-mode pill geometry: the legacy widget draws a content-sized pill whose
/// right edge sits on the card's right edge (left corner: on the left edge) and
/// which hugs the same 12 px top offset / bottom margin as the cards.
pub fn sc_badge_rect(
    area: Rect,
    corner: crate::core::ScCorner,
    scale: f32,
    text_width: f32,
    text_height: f32,
    px_to_points: f32,
) -> Rect {
    let scale = if scale.is_finite() {
        scale.max(0.05)
    } else {
        1.0
    };
    let px = if px_to_points.is_finite() {
        px_to_points.clamp(0.01, 8.0)
    } else {
        1.0
    };
    let margin = SC_CARD_MARGIN * scale;
    let width = (text_width + 20.0 * scale)
        .min(area.width() - 2.0 * margin)
        .max(1.0);
    let height = (text_height + 13.0 * scale)
        .min(area.height() - 12.0 * px)
        .max(1.0);
    let x = if corner.left() {
        area.left() + margin
    } else {
        area.right() - margin - width
    };
    let y = if corner.bottom() {
        (area.height() - margin - height).max(6.0 * px) + area.top()
    } else {
        area.top() + 12.0 * px
    };
    Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, height))
}

/// Interaction published to the native window procedure. All rectangles are in
/// physical client pixels so WM_NCHITTEST and WM_MOUSEWHEEL can use them.
#[derive(Debug, Default)]
pub struct InteractionState {
    pub hit: Vec<[f32; 4]>,
    pub close: Vec<[f32; 4]>,
    pub enabled: bool,
    /// Pending click in physical client pixels.
    pub click: Option<(f32, f32)>,
    /// Accumulated wheel notches.
    pub wheel: f32,
    /// Paid-message scrollbar track/thumb in physical client pixels.
    pub bar_track: Option<[f32; 4]>,
    pub bar_thumb: Option<[f32; 4]>,
    /// Active scrollbar drag: (grab offset from thumb top, current y) in physical px.
    pub bar_drag: Option<(f32, f32)>,
    /// Keep the final position until paint, even for a press and release between frames.
    pub bar_release: Option<(f32, f32)>,
}

impl InteractionState {
    fn discard_pending(&mut self) {
        self.click = None;
        self.wheel = 0.0;
        self.bar_drag = None;
        self.bar_release = None;
    }

    fn start_drag(&mut self, x: f32, y: f32) -> bool {
        let (Some(track), Some(thumb)) = (self.bar_track, self.bar_thumb) else {
            return false;
        };
        if !self.enabled || x < track[0] - 4.0 || x > track[2] + 4.0 || y < track[1] || y > track[3]
        {
            return false;
        }
        let grab = if (thumb[1]..=thumb[3]).contains(&y) {
            y - thumb[1]
        } else {
            // A track click centers the thumb instead of preserving an offset outside it.
            (thumb[3] - thumb[1]) / 2.0
        };
        self.bar_release = None;
        self.bar_drag = Some((grab, y));
        true
    }

    fn finish_drag(&mut self, y: f32) -> bool {
        let Some((grab, _)) = self.bar_drag.take() else {
            return false;
        };
        self.bar_release = Some((grab, y));
        true
    }
}

pub type SharedInteraction = std::sync::Arc<std::sync::Mutex<InteractionState>>;

static INTERACTION: std::sync::OnceLock<SharedInteraction> = std::sync::OnceLock::new();

#[cfg(windows)]
thread_local! {
    // For bitmap presentation, layout is provisional until its paint callback runs.
    static BITMAP_SC_HITS: std::cell::RefCell<Option<InteractionState>> = const {
        std::cell::RefCell::new(None)
    };
}

fn edit_sc_hits(edit: impl FnOnce(&mut InteractionState)) {
    #[cfg(windows)]
    let Some(edit) = BITMAP_SC_HITS.with(|hits| {
        if let Some(hits) = hits.borrow_mut().as_mut() {
            edit(hits);
            None
        } else {
            Some(edit)
        }
    }) else {
        return;
    };
    if let Some(mut state) = INTERACTION.get().and_then(|state| state.lock().ok()) {
        edit(&mut state);
    }
}

#[cfg(windows)]
impl InteractionState {
    fn apply_bitmap_hits(&mut self, hits: Option<&Self>) {
        if let Some(hits) = hits.filter(|hits| hits.enabled) {
            self.hit.clone_from(&hits.hit);
            self.close.clone_from(&hits.close);
            self.bar_track = hits.bar_track;
            self.bar_thumb = hits.bar_thumb;
            if self.bar_track.is_none() {
                self.bar_drag = None;
                self.bar_release = None;
            }
            self.enabled = true;
        } else {
            *self = Self::default();
        }
    }
}

/// Registers the interaction state read by the native window procedure. Called
/// once when the overlay app starts.
pub fn install_interaction(state: SharedInteraction) {
    let _ = INTERACTION.set(state);
}

pub fn shared_interaction() -> SharedInteraction {
    INTERACTION
        .get_or_init(|| std::sync::Arc::new(std::sync::Mutex::new(InteractionState::default())))
        .clone()
}

/// Whether the native window currently has any clickable paid-message area.
pub fn interaction_enabled() -> bool {
    INTERACTION
        .get()
        .and_then(|state| state.lock().ok().map(|state| state.enabled))
        .unwrap_or(false)
}

/// Records one click in physical client pixels. Called by the window procedure.
fn record_native_click(x: f32, y: f32) {
    if let Some(state) = INTERACTION.get() {
        if let Ok(mut state) = state.lock() {
            if state.enabled {
                state.click = Some((x, y));
            }
        }
    }
}

/// Accumulates wheel notches from the window procedure.
fn record_native_wheel(notches: f32) {
    if let Some(state) = INTERACTION.get() {
        if let Ok(mut state) = state.lock() {
            if state.enabled {
                state.wheel += notches;
            }
        }
    }
}

/// Publishes the painted paid-message rectangles in physical client pixels.
fn publish_sc_hits(
    hits: &[(ScCardRect, u64)],
    pixels_per_point: f32,
    viewport: Rect,
    enabled: bool,
) {
    edit_sc_hits(|state| {
        state.hit.clear();
        state.close.clear();
        state.enabled = enabled;
        if !enabled {
            return;
        }
        for (ScCardRect { rect, close }, _) in hits {
            // Clip to the visible band before publishing: a card that is
            // scrolled partially out of view must not reserve the whole
            // off-screen rectangle for the mouse (that made the overlay seem
            // to stop being click-through around a tall stack).
            let visible = rect.intersect(viewport);
            if !visible.is_positive() {
                continue;
            }
            let clamp = |value: f32| if value.is_finite() { value } else { 0.0 };
            state.hit.push([
                clamp(visible.left()) * pixels_per_point,
                clamp(visible.top()) * pixels_per_point,
                clamp(visible.right()) * pixels_per_point,
                clamp(visible.bottom()) * pixels_per_point,
            ]);
            if *close != Rect::NOTHING && close.intersects(viewport) {
                let close_visible = close.intersect(viewport);
                state.close.push([
                    clamp(close_visible.left()) * pixels_per_point,
                    clamp(close_visible.top()) * pixels_per_point,
                    clamp(close_visible.right()) * pixels_per_point,
                    clamp(close_visible.bottom()) * pixels_per_point,
                ]);
            }
        }
    });
}

/// Publishes the paid-message scrollbar rectangles (physical pixels) so the
/// window procedure can start a drag and the cursor can change over the bar.
fn publish_sc_bar(track: Option<Rect>, thumb: Option<Rect>, pixels_per_point: f32) {
    edit_sc_hits(|state| {
        let to_physical = |rect: Rect| {
            [
                rect.left() * pixels_per_point,
                rect.top() * pixels_per_point,
                rect.right() * pixels_per_point,
                rect.bottom() * pixels_per_point,
            ]
        };
        state.bar_track = track.map(to_physical);
        state.bar_thumb = thumb.map(to_physical);
    });
}

fn begin_native_bar_drag(x: f32, y: f32) -> bool {
    INTERACTION
        .get()
        .and_then(|state| state.lock().ok())
        .is_some_and(|mut state| state.start_drag(x, y))
}

fn move_native_bar_drag(y: f32) {
    if let Some(state) = INTERACTION.get() {
        if let Ok(mut state) = state.lock() {
            if let Some((offset, _)) = state.bar_drag {
                state.bar_drag = Some((offset, y));
            }
        }
    }
}

/// Ends a scrollbar drag; returns true when a drag was active (the caller must
/// then suppress the click action).
fn end_native_bar_drag(y: f32) -> bool {
    INTERACTION
        .get()
        .and_then(|state| state.lock().ok())
        .is_some_and(|mut state| state.finish_drag(y))
}

fn cancel_native_bar_drag() {
    if let Some(mut state) = INTERACTION.get().and_then(|state| state.lock().ok()) {
        state.bar_drag = None;
    }
}

/// Drag mapping (pure): mouse y on the scrollbar track maps to the scroll offset.
pub fn sc_bar_scroll_for(
    y: f32,
    grab_offset: f32,
    track_y: f32,
    track_height: f32,
    thumb_height: f32,
    max_scroll: f32,
) -> f32 {
    let travel = track_height - thumb_height;
    if !y.is_finite()
        || !grab_offset.is_finite()
        || !travel.is_finite()
        || travel <= 0.0
        || !max_scroll.is_finite()
        || max_scroll <= 0.0
    {
        return 0.0;
    }
    let ratio = ((y - grab_offset - track_y) / travel).clamp(0.0, 1.0);
    ratio * max_scroll
}

/// Disables native hit testing (full mouse passthrough), e.g. no SC cards.
fn clear_sc_hits() {
    edit_sc_hits(|state| {
        state.hit.clear();
        state.close.clear();
        state.enabled = false;
        state.bar_track = None;
        state.bar_thumb = None;
        state.discard_pending();
    });
}

/// Whether a physical client pixel is inside a clickable paid-message area.
fn interaction_contains(x: f32, y: f32) -> bool {
    INTERACTION
        .get()
        .and_then(|state| {
            state.lock().ok().map(|state| {
                state.enabled
                    && state
                        .hit
                        .iter()
                        .chain(state.close.iter())
                        .any(|rect| x >= rect[0] && x <= rect[2] && y >= rect[1] && y <= rect[3])
            })
        })
        .unwrap_or(false)
}

/// Whether a physical client pixel is on the paid-message scrollbar track.
fn interaction_bar_hit(x: f32, y: f32) -> bool {
    INTERACTION
        .get()
        .and_then(|state| {
            state.lock().ok().map(|state| {
                if !state.enabled {
                    return false;
                }
                match state.bar_track {
                    Some(track) => {
                        x >= track[0] - 4.0 && x <= track[2] + 4.0 && y >= track[1] && y <= track[3]
                    }
                    None => false,
                }
            })
        })
        .unwrap_or(false)
}

/// Physical client rectangles that must answer the mouse: painted cards, their
/// close buttons and the scrollbar track. The transparent input window is
/// clipped to exactly this union, so every other pixel reaches the player.
fn interaction_regions() -> Vec<[f32; 4]> {
    INTERACTION
        .get()
        .and_then(|state| {
            state.lock().ok().map(|state| {
                if !state.enabled {
                    return Vec::new();
                }
                let mut regions: Vec<[f32; 4]> = Vec::with_capacity(state.hit.len() + 1);
                regions.extend(state.hit.iter().copied());
                // A close button lives inside its card rect; only add it when
                // it is not already covered, to keep the region small.
                for close in &state.close {
                    let covered = regions.iter().any(|rect| {
                        close[0] >= rect[0]
                            && close[2] <= rect[2]
                            && close[1] >= rect[1]
                            && close[3] <= rect[3]
                    });
                    if !covered {
                        regions.push(*close);
                    }
                }
                if let Some(track) = state.bar_track {
                    regions.push(track);
                }
                regions
            })
        })
        .unwrap_or_default()
}

/// Whether one live event kind is enabled by the current behaviour settings.
pub fn live_event_visible(event: &LiveEvent, behavior: &crate::core::DanmakuBehavior) -> bool {
    match event.kind {
        LiveEventKind::Gift => behavior.show_gifts,
        LiveEventKind::Guard => behavior.show_guards,
        LiveEventKind::Enter | LiveEventKind::Follow => behavior.show_enters,
        LiveEventKind::Notice => behavior.show_notice,
        LiveEventKind::Status => behavior.show_live_stats,
    }
}

// Some platforms send only the event kind. The visible entry and follow
// wording must still be filterable independently of the platform payload.
fn event_allowed(pipeline: &ChatPipeline, event: &LiveEvent) -> bool {
    let label = match event.kind {
        LiveEventKind::Gift => "赠送",
        LiveEventKind::Enter => "进入直播间",
        LiveEventKind::Follow => "关注了主播",
        LiveEventKind::Notice => "公告",
        _ => "",
    };
    pipeline.allows_event(event.source.user_id, &event.user, &event.text)
        && (label.is_empty() || label == event.text || pipeline.allows(&event.user, label))
}

/// One display line for a live event, matching the legacy EventLabel wording.
pub fn live_event_label(event: &LiveEvent) -> String {
    let user = if event.user.is_empty() {
        "观众"
    } else {
        event.user.as_str()
    };
    let count = if event.count > 1 {
        format!(" ×{}", event.count)
    } else {
        String::new()
    };
    let text = match event.kind {
        LiveEventKind::Gift => format!("{user} 赠送 {}{count}", event.text),
        LiveEventKind::Guard => format!("{user} {}", event.text),
        LiveEventKind::Enter => format!("{user} 进入直播间"),
        LiveEventKind::Follow => format!("{user} 关注了主播"),
        LiveEventKind::Notice => format!("公告：{}", event.text),
        LiveEventKind::Status => event.text.clone(),
    };
    truncate_chars(&text, 256)
}

// ---- SC (super chat / paid message) card stack ---------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ScCard {
    pub id: String,
    /// Local click target only. A platform delete still uses the wire ID.
    display_id: u64,
    pub user: String,
    pub text: String,
    pub price_cents: u64,
    pub created: f64,
    pub expires: f64,
    /// Platform translation of the body text, when supplied.
    pub message_trans: String,
    /// Approved avatar URL; empty when the platform sent none.
    pub face: String,
    /// Optional avatar frame image URL (B站 face_frame).
    pub face_frame: String,
    pub user_level: u16,
    pub guard_level: u8,
    pub medal_name: String,
    pub medal_level: u16,
    /// Platform card colours (0xRRGGBB); fallbacks are the documented defaults.
    /// The legacy widget paints the header band with background_color and the
    /// content band with background_bottom_color.
    pub background_color: u32,
    pub background_bottom_color: u32,
    pub background_color_start: u32,
    pub message_font_color: u32,
    pub name_color: u32,
}

/// Paid-message display time. The platform gives the real duration (observed
/// 5 s for a 2 yuan message, 60 s for 30 yuan, 300 s for 2000 yuan); the legacy
/// overlay showed the card for exactly that long, so the overlay does too. The
/// user duration multiplier is applied by sc_card_lifetime.
pub fn card_lifetime_secs(duration_secs: u32) -> f64 {
    f64::from(duration_secs.clamp(1, 3600))
}

/// Keep the existing scalar budget without splitting a displayed grapheme.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut remaining = max_chars - 1;
    let mut result = String::new();
    for cluster in text.graphemes(true) {
        let Some(left) = remaining.checked_sub(cluster.chars().count()) else {
            break;
        };
        result.push_str(cluster);
        remaining = left;
    }
    result.push('…');
    result
}

/// Legacy paid-message price label: the widget prints the integer yuan value
/// followed by the character 元 (for example 30元), never a currency symbol.
pub fn price_label(price_cents: u64) -> String {
    let yuan = price_cents / 100;
    if price_cents % 100 == 0 {
        format!("{yuan}元")
    } else {
        format!("{yuan}.{:02}元", price_cents % 100)
    }
}

/// Kept for older callers/tests: same value without the unit.
pub fn format_price(price_cents: u64) -> String {
    price_label(price_cents)
}

/// Simple, bounded price tiers: low -> blue/green, high -> orange/magenta.
pub fn sc_tier_color(price_cents: u64) -> [u8; 3] {
    match price_cents {
        0 => [130, 175, 255],
        1..=4_999 => [90, 200, 140],
        5_000..=19_999 => [255, 190, 80],
        20_000..=99_999 => [255, 130, 90],
        _ => [240, 90, 210],
    }
}

/// Contrast choice used by the legacy paid-message widget: when the platform
/// name/price colour does not contrast with the card header, pick the darker or
/// lighter fallback (legacy getReadableTextColor, WCAG ratio 4.5).
pub fn readable_text_color(text_rgb: u32, background_rgb: u32) -> Color32 {
    let text = rgb_channels(text_rgb);
    let background = rgb_channels(background_rgb);
    if contrast_ratio(text, background) >= 4.5 {
        return Color32::from_rgb(text[0], text[1], text[2]);
    }
    let dark = [51_u8, 51, 51];
    let light = [255_u8, 255, 255];
    if contrast_ratio(dark, background) >= contrast_ratio(light, background) {
        Color32::from_rgb(dark[0], dark[1], dark[2])
    } else {
        Color32::from_rgb(light[0], light[1], light[2])
    }
}

pub fn rgb_channels(rgb: u32) -> [u8; 3] {
    [
        ((rgb >> 16) & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        (rgb & 0xff) as u8,
    ]
}

fn relative_luminance(rgb: [u8; 3]) -> f64 {
    fn channel(value: u8) -> f64 {
        let value = f64::from(value) / 255.0;
        if value <= 0.03928 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(rgb[0]) + 0.7152 * channel(rgb[1]) + 0.0722 * channel(rgb[2])
}

pub fn contrast_ratio(first: [u8; 3], second: [u8; 3]) -> f64 {
    let a = relative_luminance(first);
    let b = relative_luminance(second);
    let (lighter, darker) = if a > b { (a, b) } else { (b, a) };
    (lighter + 0.05) / (darker + 0.05)
}

/// Width of one paid-message card in egui points: the legacy widget is
/// 270 px wide at 100% scale (405 px at 1080p), so the point size is
/// 270 * sc_points_scale.
pub fn sc_card_width_points(scale: f32) -> f32 {
    if !scale.is_finite() || scale <= 0.0 {
        return SC_CARD_BASE_WIDTH;
    }
    (SC_CARD_BASE_WIDTH * scale).clamp(80.0, 2000.0)
}

#[derive(Debug, Clone)]
pub struct ScCardStack {
    cards: Vec<ScCard>,
    seen: std::collections::VecDeque<String>,
    next_display_id: u64,
    capacity: usize,
}

impl Default for ScCardStack {
    fn default() -> Self {
        Self::new()
    }
}

impl ScCardStack {
    pub fn new() -> Self {
        Self::with_capacity(MAX_SC_CARDS)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            cards: Vec::new(),
            seen: Default::default(),
            next_display_id: 0,
            capacity: capacity.max(1),
        }
    }
    pub fn len(&self) -> usize {
        self.cards.len()
    }
    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }
    /// Oldest first; the renderer walks this in reverse so the newest card sits on top.
    pub fn cards(&self) -> &[ScCard] {
        &self.cards
    }

    /// Insert a card, dropping expired ones first and evicting the oldest card when
    /// the stack is full. Re-sent platform ids (reconnect replays) are ignored.
    pub fn push(&mut self, now: f64, super_chat: &SuperChat) -> Option<ScCard> {
        self.push_with_scale(now, super_chat, 100)
    }

    /// Same as push, with the persisted SC duration scale applied to the
    /// card lifetime (bounded so a bad value cannot keep a card forever).
    pub fn push_with_scale(
        &mut self,
        now: f64,
        super_chat: &SuperChat,
        duration_scale_percent: u16,
    ) -> Option<ScCard> {
        let unix = super_chat.end_time.and_then(|_| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|time| time.as_secs_f64())
        });
        self.push_at(now, unix, super_chat, duration_scale_percent)
    }

    fn push_at(
        &mut self,
        now: f64,
        unix: Option<f64>,
        super_chat: &SuperChat,
        duration_scale_percent: u16,
    ) -> Option<ScCard> {
        if !now.is_finite() {
            return None;
        }
        // Convert the platform deadline to the monotonic overlay clock once.
        // A live push arriving ahead of the local clock gets at most one full
        // lifetime. A late replay must not restart the card or its progress.
        let mut created = now;
        if let (Some(end), Some(unix)) = (super_chat.end_time, unix) {
            let remaining = end as f64 - unix;
            if remaining <= 0.0 {
                return None;
            }
            created -= (f64::from(super_chat.duration_secs) - remaining).max(0.0);
        }
        let expires = created + sc_card_lifetime(super_chat.duration_secs, duration_scale_percent);
        if expires <= now {
            return None;
        }
        self.prune(now);
        let id = truncate_chars(&super_chat.id, SC_ID_MAX_CHARS);
        if !id.is_empty()
            && (self.seen.contains(&id) || self.cards.iter().any(|card| card.id == id))
        {
            return None;
        }
        if self.cards.len() >= self.capacity && self.cards[0].created > created {
            return None;
        }
        while self.cards.len() >= self.capacity {
            self.cards.remove(0);
        }
        self.next_display_id = self.next_display_id.wrapping_add(1);
        let card = ScCard {
            id,
            display_id: self.next_display_id,
            user: truncate_chars(&super_chat.user, SC_USER_MAX_CHARS),
            text: truncate_chars(&super_chat.text, SC_TEXT_MAX_CHARS),
            price_cents: super_chat.price_cents,
            created,
            expires,
            message_trans: truncate_chars(&super_chat.message_trans, SC_TEXT_MAX_CHARS),
            face: super_chat.face.clone(),
            face_frame: super_chat.face_frame.clone(),
            user_level: super_chat.user_level,
            guard_level: super_chat.guard_level,
            medal_name: truncate_chars(
                super_chat
                    .medal
                    .as_ref()
                    .map(|medal| medal.name.as_str())
                    .unwrap_or(""),
                24,
            ),
            medal_level: super_chat
                .medal
                .as_ref()
                .map(|medal| medal.level)
                .unwrap_or(0),
            background_color: super_chat.background_color,
            background_bottom_color: super_chat.background_bottom_color,
            background_color_start: super_chat.background_color_start,
            message_font_color: super_chat.message_font_color,
            name_color: super_chat.name_color,
        };
        self.remember(&card.id);
        let index = self.cards.partition_point(|old| old.created <= created);
        self.cards.insert(index, card.clone());
        Some(card)
    }

    // Bound replay protection even in long-running rooms. Remember removals
    // as well, including deletes received before a delayed HTTP response.
    fn remember(&mut self, id: &str) {
        if !id.is_empty() && !self.seen.iter().any(|old| old == id) {
            if self.seen.len() >= 1024 {
                self.seen.pop_front();
            }
            self.seen.push_back(id.to_owned());
        }
    }

    fn restore(&mut self, now: f64, unix: f64, rows: Vec<SuperChat>, duration_scale_percent: u16) {
        self.prune(now);
        // The platform snapshot is sorted oldest first. Give the newest
        // missing cards priority when only a few free slots remain.
        for card in rows.into_iter().rev() {
            if self.cards.len() >= self.capacity {
                break;
            }
            let Some(end) = card.end_time else {
                continue;
            };
            // A snapshot can only restore an already-started card.
            if end as f64 - unix > f64::from(card.duration_secs) {
                continue;
            }
            self.push_at(now, Some(unix), &card, duration_scale_percent);
        }
    }

    /// Delete messages only address real platform ids; an empty id never matches.
    pub fn remove(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return false;
        }
        self.remember(id);
        let before = self.cards.len();
        self.cards.retain(|card| card.id != id);
        self.cards.len() != before
    }

    fn dismiss(&mut self, display_id: u64) {
        if let Some(index) = self
            .cards
            .iter()
            .position(|card| card.display_id == display_id)
        {
            let card = self.cards.remove(index);
            self.remember(&card.id);
        }
    }

    /// Time-based eviction in insertion order; returns how many cards expired.
    pub fn prune(&mut self, now: f64) -> usize {
        if !now.is_finite() {
            return 0;
        }
        let before = self.cards.len();
        self.cards.retain(|card| now < card.expires);
        before - self.cards.len()
    }

    pub fn clear(&mut self) {
        self.cards.clear();
        self.seen.clear();
    }
}

// ---- terminal connection failure policy ----------------------------------

#[derive(Debug, Clone)]
struct FatalNotice {
    message: String,
    since: Instant,
}
type FatalSlot = Arc<Mutex<Option<FatalNotice>>>;

fn fatal_notice(slot: &FatalSlot) -> Option<FatalNotice> {
    slot.lock().ok().and_then(|guard| guard.clone())
}

/// The overlay closes itself once the error has been on screen long enough.
pub fn fatal_expired(age: Duration) -> bool {
    age.as_secs_f32() >= FATAL_DISPLAY_SECS
}

/// The window-follow thread stops the overlay even if it is hidden and never paints.
pub fn follow_exit_after_fatal(age: Duration) -> bool {
    age.as_secs_f32() >= FOLLOW_FATAL_EXIT_SECS
}

// ---- runtime -------------------------------------------------------------

pub fn run(target: Target, player_pid: u32) -> Result<()> {
    let legacy = settings_from_env(|key| std::env::var(key).ok());
    let mut options = OverlaySettings::default();
    options.font_size = legacy.font_size as u16;
    options.superchat_enabled = legacy.super_chat_visible;
    run_configured(target, player_pid, None, options, legacy.danmaku_visible)
}

pub fn run_authenticated(target: Target, player_pid: u32, vault: &CookieVault) -> Result<()> {
    run_with_options(
        target,
        player_pid,
        Some(vault.clone()),
        OverlaySettings::default(),
    )
}

/// Owns a clone of the explicit vault's directory, never a discovered profile.
/// Settings are a validated snapshot from the same selected Rust data root.
pub fn run_with_options(
    target: Target,
    player_pid: u32,
    vault: Option<CookieVault>,
    options: OverlaySettings,
) -> Result<()> {
    run_configured(target, player_pid, vault, options, true)
}

fn run_configured(
    target: Target,
    player_pid: u32,
    vault: Option<CookieVault>,
    options: OverlaySettings,
    danmaku_visible: bool,
) -> Result<()> {
    ensure!(player_pid != 0, "弹幕覆盖层需要有效播放器进程号");
    options.validate()?;
    let state_dir = data_dir_from_args();
    init_overlay_diag(state_dir.as_deref());
    // The receiver is the generic danmaku::connect entry point. Once the
    // platform workstreams land it dispatches to Bilibili/Douyu/Huya/Douyin; a
    // platform whose transport is unavailable returns an error instead of
    // panicking, and the overlay shows that error and closes.
    #[cfg(not(windows))]
    {
        let _ = target;
        anyhow::bail!("播放器窗口跟随当前仅支持 Windows");
    }
    #[cfg(windows)]
    {
        let process = native::PlayerProcess::open(player_pid)?;
        let shutdown_process = native::PlayerProcess::open(player_pid)?;
        let (sender, receiver) = danmaku::bounded_channel(512);
        let cancellation = Cancellation::new();
        // A graphics/event-loop deadlock must not leave an orphan overlay.
        // This independent guard owns only a SYNCHRONIZE handle and may exit
        // only this dedicated overlay process, never the player's process.
        let shutdown_cancel = cancellation.clone();
        thread::Builder::new()
            .name("overlay-exit-guard".into())
            .spawn(move || native::shutdown_guard(shutdown_process, shutdown_cancel))?;
        let fatal: FatalSlot = Arc::new(Mutex::new(None));
        let worker_cancel = cancellation.clone();
        let worker_fatal = fatal.clone();
        // Diagnostic acceptance runs replace the network receiver with a local
        // synthetic event list; unset in every product launch.
        let fixture = std::env::var(ENV_FIXTURE)
            .ok()
            .map(|path| path.trim().to_owned())
            .filter(|path| !path.is_empty());
        let worker = thread::Builder::new()
            .name("danmaku-receiver".into())
            .spawn(move || {
                let result = match fixture {
                    Some(path) => run_fixture(Path::new(&path), sender, worker_cancel)
                        .map_err(|error| anyhow!("覆盖层诊断夹具失败：{error:#}")),
                    None => match vault {
                        Some(vault) => {
                            danmaku::connect_authenticated(&target, sender, worker_cancel, &vault)
                        }
                        None => danmaku::connect(&target, sender, worker_cancel),
                    },
                };
                if let Err(error) = result {
                    overlay_log(
                        crate::diag::Level::Error,
                        &format!("弹幕连接失败：{error:#}"),
                    );
                    if let Ok(mut slot) = worker_fatal.lock() {
                        *slot = Some(FatalNotice {
                            message: format!("弹幕连接失败：{error:#}"),
                            since: Instant::now(),
                        });
                    }
                }
            })?;
        let title = format!("LiveHub Rust Overlay {}", uuid::Uuid::new_v4().simple());
        // Both players need a per-pixel alpha window. A fullscreen WGL surface
        // can obscure video on the display even when desktop capture looks fine.
        let render_title = format!("LiveHub frame renderer {}", uuid::Uuid::new_v4().simple());
        let render_window_title = render_title.clone();
        let app_cancel = cancellation.clone();
        let app_fatal = fatal.clone();
        let shared = shared_options(options.clone());
        let native_options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([640.0, 360.0])
                .with_decorations(false)
                .with_resizable(false)
                .with_active(false)
                .with_visible(false)
                .with_taskbar(false)
                .with_transparent(false)
                .with_mouse_passthrough(false),
            vsync: false,
            renderer: eframe::Renderer::Glow,
            ..Default::default()
        };
        let result = eframe::run_native(
            &render_title,
            native_options,
            Box::new(move |context| {
                let windows = native::layered::create(&render_window_title, &title)?;
                // A hidden window still needs its first paint; the watcher will show
                // it only when a suitable player client area is in the foreground.
                let (hotkey_sender, hotkey_receiver) = std::sync::mpsc::sync_channel(16);
                let mut app = Overlay::new(
                    context,
                    receiver,
                    app_cancel.clone(),
                    app_fatal.clone(),
                    options,
                    danmaku_visible,
                    hotkey_receiver,
                    shared.clone(),
                    state_dir.clone(),
                );
                if let Some(style) = std::env::var(ENV_ROOM_SC)
                    .ok()
                    .and_then(|value| read_room_sc(player_pid, &value))
                {
                    app.start_room_sc(style);
                }
                let ctx = context.egui_ctx.clone();
                let follow_cancel = app_cancel.clone();
                let follow_fatal = app_fatal;
                thread::Builder::new()
                    .name("overlay-window-follow".into())
                    .spawn(move || {
                        native::follow(
                            process,
                            windows,
                            &ctx,
                            &follow_cancel,
                            &follow_fatal,
                            hotkey_sender,
                            shared,
                        );
                    })
                    .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
                Ok(Box::new(app))
            }),
        )
        .map_err(|_| anyhow!("无法创建透明弹幕窗口"));
        diag_log(&format!("run_native returned: {result:?}"));
        cancellation.cancel();
        // Receiver observes cancellation on a 500ms socket timeout; a bounded
        // HTTP/TLS handshake may still be completing. Never block UI shutdown.
        if worker.is_finished() {
            let _ = worker.join();
        }
        result
    }
}

/// One GPU texture tile of the sprite sheet. egui caps a texture side at 2048,
/// while the shipped sheet is 1920x3360, so it is split into row tiles aligned
/// to whole cell rows (no cell ever straddles a tile boundary).
struct EmojiTile {
    texture: egui::TextureHandle,
    top: u32,
    height: u32,
}

/// Optional local colour-emoji sprite sheet. The image is never bundled with
/// the build; it is loaded from an explicit local path so users who generated
/// a sheet (as the legacy build did) get coloured emoji, and everyone else
/// keeps the monochrome font fallback.
struct ColorEmojiSheet {
    manifest: crate::danmaku::rich::EmojiManifest,
    tiles: Vec<EmojiTile>,
    width: usize,
    height: usize,
    rows_per_tile: u32,
}

/// egui refuses textures whose longer side exceeds this; the loader splits the
/// sheet instead of downscaling so emoji keep their generated resolution.
const MAX_TEXTURE_SIDE: usize = 2048;

pub const ENV_EMOJI_SHEET: &str = "LIVE_HUB_EMOJI_SHEET";
pub const ENV_EMOJI_MANIFEST: &str = "LIVE_HUB_EMOJI_SHEET_MANIFEST";
/// Optional local emoticon dictionary JSON (B站 GetEmoticons response shape),
/// used to wire literal-code images for offline acceptance and smoke tests.
pub const ENV_EMOTICON_JSON: &str = "LIVE_HUB_EMOTICON_JSON";
const MAX_LOCAL_EMOTICON_BYTES: u64 = 1024 * 1024;
const MAX_SHEET_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SHEET_DIMENSION: usize = 8192;

impl ColorEmojiSheet {
    fn load(ctx: &egui::Context, path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() > MAX_SHEET_BYTES {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        let mut manifest = std::env::var_os(ENV_EMOJI_MANIFEST)
            .map(std::path::PathBuf::from)
            .or_else(|| {
                let mut sibling = path.to_path_buf();
                sibling.set_extension("txt");
                sibling.is_file().then_some(sibling)
            })
            .and_then(|manifest| std::fs::read_to_string(manifest).ok())
            .and_then(|text| crate::danmaku::rich::EmojiManifest::parse(&text).ok())
            .unwrap_or_default();
        let image = crate::images::decode_sheet(&bytes).ok()?;
        if image.width == 0
            || image.height == 0
            || image.width > MAX_SHEET_DIMENSION
            || image.height > MAX_SHEET_DIMENSION
            || image.width > MAX_TEXTURE_SIDE
        {
            return None;
        }
        manifest.bind_sheet(image.width, image.height, &image.rgba);
        let cell = manifest.cell.max(1);
        // Whole cell rows per tile keeps every emoji inside exactly one texture.
        let max_rows = (MAX_TEXTURE_SIDE as u32 / cell).max(1);
        let rows_per_tile = max_rows * cell;
        let mut tiles = Vec::new();
        let mut top = 0_u32;
        while (top as usize) < image.height {
            let height = (rows_per_tile).min(image.height as u32 - top);
            let start = top as usize * image.width * 4;
            let end = start + height as usize * image.width * 4;
            let slice = image.rgba.get(start..end)?;
            let texture = ctx.load_texture(
                format!("danmaku-color-emoji-sheet-{}", tiles.len()),
                egui::ColorImage::from_rgba_unmultiplied([image.width, height as usize], slice),
                egui::TextureOptions::LINEAR,
            );
            tiles.push(EmojiTile {
                texture,
                top,
                height,
            });
            top += height;
        }
        if tiles.is_empty() {
            return None;
        }
        Some(Self {
            manifest,
            tiles,
            width: image.width,
            height: image.height,
            rows_per_tile,
        })
    }

    /// Texture and normalised source rectangle for one cell, or None when the
    /// cell is transparent or lies outside the loaded sheet.
    fn cell(&self, x: u32, y: u32) -> Option<(egui::TextureId, Rect)> {
        let cell = self.manifest.cell.max(1);
        if x.saturating_add(cell) as usize > self.width
            || y.saturating_add(cell) as usize > self.height
            || !self.manifest.cell_visible(x, y)
        {
            return None;
        }
        let index = (y / self.rows_per_tile) as usize;
        let tile = self.tiles.get(index)?;
        let local_y = y.checked_sub(tile.top)?;
        if local_y.saturating_add(cell) > tile.height {
            return None;
        }
        let left = x as f32 / self.width as f32;
        let right = (x + cell) as f32 / self.width as f32;
        let top = local_y as f32 / tile.height as f32;
        let bottom = (local_y + cell) as f32 / tile.height as f32;
        Some((
            tile.texture.id(),
            Rect::from_min_max(Pos2::new(left, top), Pos2::new(right, bottom)),
        ))
    }
}

/// Resolves the colour emoji sheet: an explicit path wins, otherwise the
/// bundled copy next to the executable (preview layout ships assets/) and then
/// the current directory (development/tests).
pub fn resolve_emoji_sheet(
    explicit: Option<&Path>,
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<std::path::PathBuf> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    let mut bases: Vec<&Path> = Vec::new();
    if let Some(dir) = exe_dir {
        bases.push(dir);
    }
    if let Some(dir) = cwd {
        if !bases.contains(&dir) {
            bases.push(dir);
        }
    }
    for base in bases {
        for candidate in [
            base.join("assets").join("emoji-sheet.png"),
            base.join("emoji-sheet.png"),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Default sheet path for this process; LIVE_HUB_EMOJI_SHEET still overrides.
pub fn default_emoji_sheet_path() -> Option<std::path::PathBuf> {
    let explicit = std::env::var_os(ENV_EMOJI_SHEET)
        .map(std::path::PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));
    let cwd = std::env::current_dir().ok();
    resolve_emoji_sheet(explicit.as_deref(), exe_dir.as_deref(), cwd.as_deref())
}

/// Loads a local emoticon dictionary used by offline acceptance runs. Both the
/// B站 GetEmoticons shape and the raw Douyin `emoji/list` shape are accepted
/// (the Douyin endpoint is what the live receiver fetches). Bounded and silent:
/// a missing or malformed file simply leaves literal codes as text.
fn load_local_emoticons(path: &Path) -> Option<crate::danmaku::rich::EmoticonDictionary> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_LOCAL_EMOTICON_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    crate::danmaku::rich::parse_bili_emoticons(&text)
        .ok()
        .filter(|dictionary| !dictionary.is_empty())
        .or_else(|| {
            crate::danmaku::rich::parse_douyin_emoticons(&text)
                .ok()
                .filter(|dictionary| !dictionary.is_empty())
        })
}

struct ActiveLiveEvent {
    event: LiveEvent,
    created: f64,
    expires: f64,
    incremental_count: u32,
    reported_total: u32,
}

impl ActiveLiveEvent {
    fn new(event: LiveEvent, now: f64, lifetime: f64) -> Self {
        let (incremental_count, reported_total) = if event.source.cumulative {
            (0, event.count)
        } else {
            (event.count, 0)
        };
        Self {
            event,
            created: now,
            expires: now + lifetime,
            incremental_count,
            reported_total,
        }
    }

    fn matches(&self, next: &LiveEvent) -> bool {
        let current = &self.event;
        current.kind == next.kind
            && current.source.user_id == next.source.user_id
            && current.user == next.user
            && current.text == next.text
            && current.source.combo_id == next.source.combo_id
    }

    fn merge(&mut self, next: &LiveEvent, now: f64, lifetime: f64) {
        if next.kind == LiveEventKind::Gift {
            if next.source.cumulative {
                self.reported_total = self.reported_total.max(next.count);
            } else {
                self.incremental_count = self
                    .incremental_count
                    .saturating_add(next.count)
                    .min(999999);
            }
            self.event.count = self.incremental_count.max(self.reported_total);
            self.expires = (now + lifetime).min(self.created + lifetime.max(10.0));
        }
    }
}

type ScBody = (Vec<String>, Vec<String>, f32);

#[derive(PartialEq)]
struct ScBodyKey {
    scale: f32,
    width: f32,
    dpi: f32,
    color_emoji: bool,
    // Only inline emotes depend on the room dictionary and texture dimensions.
    inline: Option<(u64, u64, EmoteSizeMode)>,
}

struct CachedScBody {
    key: ScBodyKey,
    body: Arc<ScBody>,
}

struct Overlay {
    receiver: crate::danmaku::EventReceiver,
    cancellation: Cancellation,
    fatal: FatalSlot,
    settings: DisplaySettings,
    options: OverlaySettings,
    super_chats: ScCardStack,
    /// Clicking a card changes its presentation for this window only.
    session_sc_mode: Option<ScMode>,
    sc_bodies: std::collections::BTreeMap<u64, CachedScBody>,
    sc_refresh: Option<Receiver<Vec<SuperChat>>>,
    last_sc_refresh: Option<Instant>,
    scheduler: LaneScheduler,
    metrics: SchedulerMetrics,
    start: Instant,
    pending: Vec<PendingMessage>,
    pipeline: ChatPipeline,
    image_loader: crate::images::ImageLoader,
    image_textures: RemoteTextures,
    color_emoji: Option<ColorEmojiSheet>,
    emoticons: crate::danmaku::rich::EmoticonDictionary,
    /// Cache generation of `emoticons`; the receiver thread bumps it whenever it
    /// publishes a new room/platform dictionary, and a change re-reads the cache.
    emoticons_version: u64,
    live_events: std::collections::VecDeque<ActiveLiveEvent>,
    native_hotkeys: Receiver<OverlayHotkey>,
    status: String,
    status_at: Instant,
    feedback: String,
    feedback_at: Instant,
    diag_capture_requested: bool,
    /// Set when a font size change requires re-measuring every painted message.
    reflow_pending: bool,
    /// Native hit-testing state shared with the window procedure.
    interaction: SharedInteraction,
    /// Pixel scroll offset of the paid-message stack (0 = newest cards visible).
    sc_scroll: f32,
    /// Maximum scroll offset painted on the last frame.
    sc_max_scroll: f32,
    /// Last painted card rectangles (points) for click resolution.
    sc_cards: Vec<(ScCardRect, u64)>,
    /// Last paid-message viewport (points), used for hit testing.
    sc_area: Rect,
    /// Last painted scrollbar track/thumb (points) for the drag mapping.
    sc_bar_track: Option<Rect>,
    sc_bar_thumb: Option<Rect>,
    /// Paid-message card rectangle (y0, y1, x0, x1 relative to the overlay
    /// origin) used for the fixed-message obstacle check.
    sc_obstacle: Option<(f32, f32, f32, f32)>,
    /// Live-status rows merged by topic (watched / likes / rank-count).
    live_status: std::collections::BTreeMap<String, (String, f64)>,
    /// Live-event rate window (start, count).
    event_window: (f64, u8),
    /// Bound reconnect deduplication by both ID count and age. IDs from
    /// different event kinds may use the same platform sequence.
    event_ids: std::collections::BTreeSet<(u8, String)>,
    event_order: std::collections::VecDeque<(f64, (u8, String))>,
    /// Upper-left live-event strip in danmaku-area points (for lane avoidance).
    event_band: Option<(f32, f32)>,
    /// Receiver diagnostics: received / admitted / dropped danmaku messages.
    stats_received: u64,
    stats_admitted: u64,
    stats_merged: u64,
    stats_hidden: u64,
    stats_dropped: u64,
    stats_live_events: u64,
    /// Last periodic diagnostics flush.
    last_stats_log: Instant,
    /// Diagnostic frozen paint time (milliseconds); None in product launches.
    diag_freeze_ms: Option<f64>,
    /// Settings shared with the follow thread (applied live by hot reload).
    shared: SharedOptions,
    /// Legacy ToggleOverlay: the user hid the whole overlay (danmaku + SC).
    user_hidden: bool,
    /// Compiled filter/highlight/pin rules (rebuilt on every settings change).
    rules: crate::danmaku_rules::CompiledRules,
    /// Ids still on screen whose text matched a highlight or pin rule.
    highlighted_ids: std::collections::BTreeSet<String>,
    /// A stable merge group has the same measured counter and glyphs until
    /// the count, font, emoticon textures, or layout changes.
    merged_fonts: std::collections::BTreeMap<String, (u32, FontId)>,
    collapsed_at: Option<f64>,
    /// Isolated data directory (from --data-dir) used for the hot-reload poll.
    state_dir: Option<std::path::PathBuf>,
    /// Last observed state.json modification time.
    state_mtime: Option<std::time::SystemTime>,
    /// Last time the settings document was polled.
    last_config_poll: Instant,
}

#[derive(Debug, Clone, Copy)]
struct SchedulerMetrics {
    font_points: f32,
    width: f32,
    height: f32,
    dpi: f32,
}
impl Default for SchedulerMetrics {
    fn default() -> Self {
        Self {
            font_points: -1.0,
            width: -1.0,
            height: -1.0,
            dpi: 1.0,
        }
    }
}

impl Overlay {
    fn new(
        context: &eframe::CreationContext<'_>,
        receiver: crate::danmaku::EventReceiver,
        cancellation: Cancellation,
        fatal: FatalSlot,
        options: OverlaySettings,
        danmaku_visible: bool,
        native_hotkeys: Receiver<OverlayHotkey>,
        shared: SharedOptions,
        state_dir: Option<std::path::PathBuf>,
    ) -> Self {
        // Shared embedded HarmonyOS Sans font and its license are listed in the
        // main launcher's About page and bundled assets/fonts/LICENSE.txt.
        crate::gui::theme::install_overlay_fonts(&context.egui_ctx, options.font_face);
        context.egui_ctx.set_visuals(egui::Visuals {
            window_fill: Color32::TRANSPARENT,
            panel_fill: Color32::TRANSPARENT,
            ..egui::Visuals::dark()
        });
        let settings = DisplaySettings {
            font_size: f32::from(options.font_size),
            danmaku_visible,
            super_chat_visible: options.superchat_enabled && options.sc_mode != ScMode::Off,
        };
        let mut scheduler = LaneScheduler::new(
            640.0,
            240.0,
            font_points(settings.font_size, 1.0),
            danmaku_duration_secs(options.speed_percent) as f32,
        );
        scheduler.set_capacity(usize::from(options.max_visible));
        scheduler.set_line_gap_percent(options.line_gap_percent);
        scheduler.set_fixed_layout(
            options.behavior.top_fixed_zone_percent,
            options.behavior.bottom_fixed_zone_percent,
            options.behavior.max_fixed_per_mode,
        );
        // Legacy admission rate: when the user did not pin AdmissionPerSecond,
        // the legacy renderer derived it from the on-screen cap and the crossing
        // duration (MaxOnScreen / max(2, duration)).
        let pipeline = ChatPipeline::new_for_display(
            options.behavior.clone(),
            options.max_visible,
            danmaku_duration_secs(options.speed_percent),
        );
        let rules = crate::danmaku_rules::compile_with_users(
            &options.behavior.blocked_keywords,
            &options.behavior.blocked_users,
            &options.behavior.highlight_keywords,
            &options.behavior.pin_keywords,
        );
        for error in &rules.errors {
            let line = format!("danmaku rule skipped: {error}");
            diag_log(&line);
            overlay_log(crate::diag::Level::Warn, &line);
        }
        install_interaction(shared_interaction());
        let color_emoji = default_emoji_sheet_path()
            .and_then(|path| ColorEmojiSheet::load(&context.egui_ctx, &path));
        if color_emoji.is_none() {
            diag_log("colour emoji sheet not enabled");
        }
        let emoticons = std::env::var_os(ENV_EMOTICON_JSON)
            .map(std::path::PathBuf::from)
            .filter(|path| !path.as_os_str().is_empty())
            .and_then(|path| load_local_emoticons(&path))
            .unwrap_or_default();
        Self {
            receiver,
            cancellation,
            fatal,
            settings,
            options,
            pipeline,
            native_hotkeys,
            image_loader: crate::images::ImageLoader::new(),
            image_textures: Default::default(),
            color_emoji,
            emoticons,
            emoticons_version: 0,
            live_events: Default::default(),
            super_chats: ScCardStack::new(),
            session_sc_mode: None,
            sc_bodies: Default::default(),
            sc_refresh: None,
            last_sc_refresh: None,
            scheduler,
            metrics: SchedulerMetrics::default(),
            start: Instant::now(),
            pending: Vec::new(),
            status: "正在连接弹幕…".into(),
            status_at: Instant::now(),
            feedback: String::new(),
            feedback_at: Instant::now(),
            diag_capture_requested: false,
            reflow_pending: false,
            interaction: shared_interaction(),
            sc_scroll: 0.0,
            sc_max_scroll: 0.0,
            sc_cards: Vec::new(),
            sc_area: Rect::NOTHING,
            sc_bar_track: None,
            sc_bar_thumb: None,
            sc_obstacle: None,
            live_status: Default::default(),
            event_window: (f64::NEG_INFINITY, 0),
            event_ids: Default::default(),
            event_order: Default::default(),
            event_band: None,
            stats_received: 0,
            stats_admitted: 0,
            stats_merged: 0,
            stats_hidden: 0,
            stats_dropped: 0,
            stats_live_events: 0,
            last_stats_log: Instant::now(),
            diag_freeze_ms: diag_freeze_ms_from(|key| std::env::var(key).ok()),
            state_dir,
            state_mtime: None,
            last_config_poll: Instant::now(),
            shared,
            user_hidden: false,
            rules,
            highlighted_ids: Default::default(),
            merged_fonts: Default::default(),
            collapsed_at: None,
        }
    }

    /// Polls state.json (about once a second) and applies changed overlay
    /// preferences live, mirroring the legacy renderer's mtime hot reload. A
    /// failed or half-written read keeps the current options.
    fn poll_settings(&mut self) {
        let Some(dir) = self.state_dir.clone() else {
            return;
        };
        if self.last_config_poll.elapsed() < Duration::from_millis(1000) {
            return;
        }
        self.last_config_poll = Instant::now();
        let mtime = std::fs::metadata(dir.join("state.json"))
            .and_then(|metadata| metadata.modified())
            .ok();
        if mtime.is_none() || mtime == self.state_mtime {
            return;
        }
        if let Some(options) = crate::core::load_overlay_settings(&dir) {
            self.state_mtime = mtime;
            if options != self.options {
                self.apply_options(options);
            }
        }
    }

    /// Applies a new settings snapshot to the running overlay.
    fn apply_options(&mut self, options: OverlaySettings) {
        if options.font_size != self.options.font_size {
            self.settings.font_size = f32::from(options.font_size);
        }
        let sc_mode_changed = options.superchat_enabled != self.options.superchat_enabled
            || options.sc_mode != self.options.sc_mode;
        if sc_mode_changed {
            self.session_sc_mode = None;
            self.settings.super_chat_visible =
                options.superchat_enabled && options.sc_mode != ScMode::Off;
            self.sc_scroll = 0.0;
        }
        if sc_mode_changed
            || options.sc_corner != self.options.sc_corner
            || options.sc_clickable != self.options.sc_clickable
            || options.sc_scale_percent != self.options.sc_scale_percent
            || options.sc_max_stack != self.options.sc_max_stack
            || options.scale_with_window != self.options.scale_with_window
            || options.scale_reference_height != self.options.scale_reference_height
        {
            // A close-button click received before the reload belongs to the
            // old painted stack. Never apply it to the new layout.
            self.discard_sc_input();
        }
        self.set_chat_delay(options.behavior.delay_ms);
        self.pipeline.reconfigure(ChatPipeline::new_for_display(
            options.behavior.clone(),
            options.max_visible,
            danmaku_duration_secs(options.speed_percent),
        ));
        self.pending
            .retain(|entry| self.pipeline.allows_message(&entry.message));
        self.scheduler
            .retain_messages(|message| self.pipeline.allows_message(message));
        self.retain_live_chat();
        self.live_events.retain(|row| {
            let event = &row.event;
            live_event_visible(event, &options.behavior) && event_allowed(&self.pipeline, event)
        });
        while self.live_events.len() > usize::from(options.behavior.event_max_visible) {
            self.live_events.pop_front();
        }
        self.live_status.retain(|_, (text, _)| {
            options.behavior.show_live_stats && self.pipeline.allows("", text)
        });
        self.rules = crate::danmaku_rules::compile_with_users(
            &options.behavior.blocked_keywords,
            &options.behavior.blocked_users,
            &options.behavior.highlight_keywords,
            &options.behavior.pin_keywords,
        );
        for error in &self.rules.errors {
            let line = format!("danmaku rule skipped: {error}");
            diag_log(&line);
            overlay_log(crate::diag::Level::Warn, &line);
        }
        self.highlighted_ids.clear();
        for message in self
            .scheduler
            .active()
            .iter()
            .map(|entry| &entry.message)
            .chain(self.pending.iter().map(|entry| &entry.message))
        {
            let verdict = self.rules.verdict(message);
            remember_highlight(
                &mut self.highlighted_ids,
                verdict.highlighted || (verdict.pinned && options.behavior.show_top),
                &message.id,
            );
        }
        self.scheduler
            .set_capacity(usize::from(options.max_visible));
        self.scheduler
            .set_duration(danmaku_duration_secs(options.speed_percent) as f32);
        self.scheduler
            .set_line_gap_percent(options.line_gap_percent);
        self.scheduler.set_fixed_layout(
            options.behavior.top_fixed_zone_percent,
            options.behavior.bottom_fixed_zone_percent,
            options.behavior.max_fixed_per_mode,
        );
        self.reflow_pending = true;
        self.options = options;
        self.publish_options();
        self.feedback = "设置已更新".into();
        self.feedback_at = Instant::now();
    }

    /// Publishes the current options to the follow thread (window policy +
    /// configurable global hotkeys) and bumps the version it watches.
    fn publish_options(&mut self) {
        if let Ok(mut shared) = self.shared.lock() {
            shared.version = shared.version.wrapping_add(1);
            shared.options = self.options.clone();
        }
    }

    /// Another player or the launcher can commit new filters between polls.
    /// Update only the shortcut's field and read back the merged settings.
    fn persist_hotkey(&mut self, hotkey: OverlayHotkey) -> Result<()> {
        let Some(dir) = self.state_dir.clone() else {
            return Ok(());
        };
        let mut store = crate::core::Store::open(dir)?;
        store.update_overlay_settings(|saved| match hotkey {
            OverlayHotkey::CycleSuperChat => saved.sc_mode = self.options.sc_mode,
            OverlayHotkey::AreaLarger | OverlayHotkey::AreaSmaller => {
                saved.display_area_percent = self.options.display_area_percent;
            }
            OverlayHotkey::SpeedFaster | OverlayHotkey::SpeedSlower => {
                saved.speed_percent = self.options.speed_percent;
            }
            OverlayHotkey::DelayLess | OverlayHotkey::DelayMore => {
                saved.behavior.delay_ms = self.options.behavior.delay_ms;
            }
            _ => {}
        })?;
        let merged = &store.settings().overlay;
        if merged != &self.options {
            self.apply_options(merged.clone());
        }
        // A second writer can replace the file between commit and metadata().
        self.state_mtime = None;
        Ok(())
    }

    /// Both the hotkeys and settings reload retime the same FIFO. Shift only
    /// the playback delay, preserving any reserved smooth-admission spacing.
    fn set_chat_delay(&mut self, next: u16) {
        let delta = (f64::from(next) - f64::from(self.options.behavior.delay_ms)) / 1000.0;
        for pending in &mut self.pending {
            pending.release_at += delta;
        }
        self.options.behavior.delay_ms = next;
        self.pipeline.set_delay_ms(next);
    }

    fn discard_waiting_chat(&mut self) {
        self.receiver.clear_chat();
        self.pending.clear();
        self.pipeline.reset_admission();
        self.retain_live_chat();
    }

    fn discard_sc_input(&mut self) {
        self.sc_cards.clear();
        self.sc_bar_track = None;
        self.sc_bar_thumb = None;
        if let Ok(mut state) = self.interaction.lock() {
            state.discard_pending();
        }
        clear_sc_hits();
    }

    /// Use the same local state as card clicks. The persisted options remain
    /// the baseline for hot reload, so an unrelated edit keeps this override
    /// and an explicit SC change or hotkey replaces it.
    #[cfg(any(windows, test))]
    fn start_room_sc(&mut self, style: ScMode) {
        self.session_sc_mode = Some(style);
        self.settings.super_chat_visible = self.options.superchat_enabled && style != ScMode::Off;
    }

    /// Cycle from the form on screen. F10 can temporarily show a full card
    /// while the persisted mode is still off.
    fn visible_sc_mode(&self) -> ScMode {
        effective_sc_mode(
            self.settings.super_chat_visible,
            self.session_sc_mode.unwrap_or(self.options.sc_mode),
        )
    }

    fn cycle_sc_mode(&mut self, persist: bool) {
        let next = match self.visible_sc_mode() {
            ScMode::Full => ScMode::Compact,
            ScMode::Compact => ScMode::Badge,
            ScMode::Badge | ScMode::Off => ScMode::Full,
        };
        if persist {
            self.options.sc_mode = next;
            self.session_sc_mode = None;
        } else {
            self.session_sc_mode = Some(next);
        }
        self.settings.super_chat_visible = true;
        self.sc_scroll = 0.0;
    }

    /// Handles the configurable legacy hotkey actions that need overlay state
    /// (display area / speed / delay / SC form / overlay visibility).
    fn apply_extended_hotkey(&mut self, hotkey: OverlayHotkey) {
        let message = match hotkey {
            OverlayHotkey::ToggleOverlay => {
                self.user_hidden = !self.user_hidden;
                self.discard_waiting_chat();
                if self.user_hidden {
                    self.discard_sc_input();
                }
                if self.user_hidden {
                    "覆盖层已隐藏（Ctrl+Alt+O 恢复）".into()
                } else {
                    "覆盖层已显示".into()
                }
            }
            OverlayHotkey::CycleSuperChat => {
                self.discard_sc_input();
                self.cycle_sc_mode(true);
                format!(
                    "SC：{}",
                    match self.options.sc_mode {
                        ScMode::Full => "完整卡片",
                        ScMode::Compact => "折叠成一行",
                        ScMode::Badge => "只留计数角标",
                        ScMode::Off => "关闭",
                    }
                )
            }
            OverlayHotkey::AreaLarger | OverlayHotkey::AreaSmaller => {
                let Some(next) = adjacent_step(
                    &DISPLAY_AREA_STEPS,
                    self.options.display_area_percent,
                    hotkey == OverlayHotkey::AreaLarger,
                ) else {
                    return;
                };
                self.options.display_area_percent = next;
                format!("弹幕显示区域：{}%", self.options.display_area_percent)
            }
            OverlayHotkey::SpeedFaster | OverlayHotkey::SpeedSlower => {
                let Some(next) = adjacent_step(
                    &SPEED_STEPS,
                    self.options.speed_percent,
                    hotkey == OverlayHotkey::SpeedFaster,
                ) else {
                    return;
                };
                self.options.speed_percent = next;
                let duration = danmaku_duration_secs(next);
                self.pipeline
                    .update_display_rate(self.options.max_visible, duration);
                self.scheduler.set_duration(duration as f32);
                self.reflow_pending = true;
                format!("弹幕速度：{}%", self.options.speed_percent)
            }
            OverlayHotkey::DelayLess | OverlayHotkey::DelayMore => {
                let current = self.options.behavior.delay_ms;
                let next = if matches!(hotkey, OverlayHotkey::DelayLess) {
                    current.saturating_sub(DELAY_STEP_MS)
                } else {
                    current.saturating_add(DELAY_STEP_MS).min(15_000)
                };
                if current == next {
                    return;
                }
                self.set_chat_delay(next);
                format!("弹幕延迟：{next} ms")
            }
            _ => return,
        };
        if hotkey != OverlayHotkey::ToggleOverlay {
            self.publish_options();
            if self.persist_hotkey(hotkey).is_err() {
                self.feedback = format!("{message}（保存失败，仅本次生效）");
                self.feedback_at = Instant::now();
                return;
            }
        }
        self.feedback = message;
        self.feedback_at = Instant::now();
    }

    /// A direct emote replaces the fallback text but keeps its prefix and count.
    fn display_label(
        &self,
        message: &danmaku::DanmakuMessage,
        image_ready: bool,
        count: u32,
    ) -> String {
        let mut label = if image_ready {
            message_prefix(message, &self.options)
        } else {
            message_label(message, &self.options)
        };
        if count > 1 {
            label.push_str(&format!(" ×{count}"));
        }
        label
    }

    /// Glyph scale contributed by the platform font size (server normally sends
    /// 25), clamped so a huge platform value cannot exceed one track row.
    fn message_font_scale(&self, message: &danmaku::DanmakuMessage) -> f32 {
        let platform = f32::from(message.font_size.max(1)) / 25.0;
        platform.clamp(0.6, 1.8)
    }

    /// Read every queued shortcut event. This only works while the overlay has
    /// keyboard focus; normal playback keeps the window NOACTIVATE so the player
    /// keeps focus and no global hotkey is registered.
    fn apply_hotkeys(&mut self, ctx: &egui::Context) {
        let mut hotkeys: Vec<OverlayHotkey> = self.native_hotkeys.try_iter().collect();
        ctx.input(|input| {
            for event in &input.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    ..
                } = event
                {
                    if let Some(hotkey) = hotkey_for(*key) {
                        hotkeys.push(hotkey);
                    }
                }
            }
        });
        for hotkey in hotkeys {
            match hotkey {
                OverlayHotkey::FontSmaller
                | OverlayHotkey::FontLarger
                | OverlayHotkey::ToggleDanmaku
                | OverlayHotkey::ToggleSuperChat => {
                    let message = self.settings.apply(hotkey);
                    if hotkey == OverlayHotkey::ToggleDanmaku {
                        self.discard_waiting_chat();
                    }
                    if hotkey == OverlayHotkey::ToggleSuperChat && !self.settings.super_chat_visible
                    {
                        self.discard_sc_input();
                    }
                    if hotkey == OverlayHotkey::ToggleSuperChat && self.settings.super_chat_visible
                    {
                        self.sc_scroll = 0.0;
                        if self.sc_refresh.is_none()
                            && self
                                .last_sc_refresh
                                .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
                            && let Some(refresh) = self.receiver.refresh_sc()
                        {
                            // Before room resolution F10 cannot start a request.
                            // Do not throttle the first refresh that can run.
                            self.sc_refresh = Some(refresh);
                            self.last_sc_refresh = Some(Instant::now());
                        }
                    }
                    if !message.is_empty() {
                        self.feedback = message;
                        self.feedback_at = Instant::now();
                    }
                }
                other => self.apply_extended_hotkey(other),
            }
        }
    }

    fn message_priority(message: &danmaku::DanmakuMessage, highlight: bool) -> u8 {
        if message.guard_level > 0 {
            3
        } else if highlight && message.mode == danmaku::DanmakuMode::Top {
            2
        } else {
            u8::from(highlight)
        }
    }

    fn drain_events(&mut self, now: f64) {
        self.drain_events_at(now, Instant::now());
    }

    fn drain_events_at(&mut self, now: f64, frame: Instant) {
        // A suspended window must not replay an old burst or merge fresh
        // messages into a group whose display deadline has long passed.
        let active = self.scheduler.active().len();
        self.scheduler.advance(now);
        let before = self.pending.len();
        self.pending
            .retain(|entry| now - entry.release_at <= CHAT_FRESHNESS_GRACE.as_secs_f64());
        if self.pending.len() != before || self.scheduler.active().len() != active {
            self.retain_live_chat();
        }
        if let Some((version, dictionary)) = self.receiver.emoticons_after(self.emoticons_version) {
            self.emoticons = dictionary;
            self.emoticons_version = version;
            self.reflow_pending = true;
        }
        // Both a count and a time budget prevent bursts from monopolizing a frame.
        let delay = Duration::from_millis(u64::from(self.options.behavior.delay_ms));
        let chat_cutoff = frame.checked_sub(delay + CHAT_FRESHNESS_GRACE);
        let capacity = self.pipeline.display_capacity();
        let deadline = Instant::now() + Duration::from_millis(2);
        for i in 0..MAX_DANMAKU_PER_FRAME * 16 {
            if i > 0 && Instant::now() >= deadline {
                break;
            }
            let Ok((received, event)) = self.receiver.try_recv_since(chat_cutoff) else {
                break;
            };
            match event {
                DanmakuEvent::Message(mut message) => {
                    self.stats_received = self.stats_received.saturating_add(1);
                    if self.user_hidden || !self.settings.danmaku_visible {
                        self.stats_hidden = self.stats_hidden.saturating_add(1);
                        continue;
                    }
                    let verdict = self.rules.verdict(&message);
                    if verdict.blocked {
                        self.stats_dropped = self.stats_dropped.saturating_add(1);
                        continue;
                    }
                    // Pinned messages become top fixed messages (legacy
                    // PrepareDanmaku), still subject to the ShowTop switch. The
                    // legacy colour rule is `highlight || item.Pinned`, and Pinned
                    // is only set while ShowTop is on, so a pin keyword must not
                    // colour messages when top danmaku are hidden.
                    let pinned = verdict.pinned && self.options.behavior.show_top;
                    if pinned {
                        message.mode = danmaku::DanmakuMode::Top;
                    }
                    let highlight = verdict.highlighted || pinned;
                    let prefix = if self.options.behavior.merge_duplicates {
                        message_prefix(&message, &self.options)
                    } else {
                        String::new()
                    };
                    // Time already spent in the inbox counts towards the user's
                    // delay. An overdue burst still goes through the rate gate.
                    let elapsed = frame.saturating_duration_since(received).min(delay);
                    let arrived = now - elapsed.as_secs_f64();
                    let room = self.pending.len() < capacity;
                    let priority = Self::message_priority(&message, highlight);
                    let admission = if priority == 0 {
                        self.pipeline
                            .admit_for_display(message, arrived, prefix, room)
                            .map(|entry| (entry, None))
                    } else {
                        let waiting = &self.pending;
                        let highlights = &self.highlighted_ids;
                        let earliest = arrived + delay.as_secs_f64();
                        self.pipeline
                            .admit_with_priority(message, arrived, prefix, room, || {
                                // Preserve older messages in a tie. Don't take the
                                // slot that is already due to paint in this frame.
                                waiting
                                    .iter()
                                    .enumerate()
                                    .rev()
                                    .take_while(|(_, row)| {
                                        row.release_at >= earliest && row.release_at > now
                                    })
                                    .filter_map(|(i, row)| {
                                        let rank = Self::message_priority(
                                            &row.message,
                                            highlights.contains(&row.message.id),
                                        );
                                        (rank < priority).then_some((rank, i, row.release_at))
                                    })
                                    .min_by_key(|&(rank, _, _)| rank)
                                    .map(|(_, i, at)| (i, at))
                            })
                    };
                    match admission {
                        Ok((message, replaced)) => {
                            remember_highlight(
                                &mut self.highlighted_ids,
                                highlight,
                                &message.message.id,
                            );
                            if let Some(index) = replaced {
                                let old = std::mem::replace(&mut self.pending[index], message);
                                self.pipeline.forget_replaced(&old.message.id);
                                self.highlighted_ids.remove(&old.message.id);
                                self.stats_dropped = self.stats_dropped.saturating_add(1);
                            } else {
                                self.pending.push(message);
                                self.stats_admitted = self.stats_admitted.saturating_add(1);
                            }
                        }
                        Err(AdmissionSkip::Merged) => {
                            self.stats_merged = self.stats_merged.saturating_add(1);
                        }
                        Err(AdmissionSkip::Dropped) => {
                            self.stats_dropped = self.stats_dropped.saturating_add(1);
                        }
                    }
                }
                DanmakuEvent::SuperChat(super_chat) => {
                    let _ = self.super_chats.push_with_scale(
                        now,
                        &super_chat,
                        self.options.sc_duration_scale_percent,
                    );
                }
                DanmakuEvent::DeleteSuperChat(id) => {
                    let _ = self.super_chats.remove(&id);
                }
                DanmakuEvent::Status(status) => {
                    self.status = status;
                    self.status_at = Instant::now();
                }
                DanmakuEvent::Live(event) => {
                    self.admit_live_event(event, now);
                }
            }
        }
        self.super_chats.prune(now);
        if let Some(rx) = &self.sc_refresh {
            match rx.try_recv() {
                Ok(rows) => {
                    self.sc_refresh = None;
                    if let Ok(time) =
                        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    {
                        self.super_chats.restore(
                            now,
                            time.as_secs_f64(),
                            rows,
                            self.options.sc_duration_scale_percent,
                        );
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => self.sc_refresh = None,
            }
        }
        self.live_events.retain(|row| row.expires > now);
        self.live_status.retain(|_, (_, until)| *until > now);
    }

    /// Legacy live-event admission: visibility switch, keyword/user filter,
    /// per-second rate limit (2/s default, guard/notice get one extra slot),
    /// event-id de-duplication (15 s), gift combo merging, and the merged
    /// watched/likes/rank status line.
    fn admit_live_event(&mut self, event: LiveEvent, now: f64) {
        self.stats_live_events = self.stats_live_events.saturating_add(1);
        if !live_event_visible(&event, &self.options.behavior)
            || !event_allowed(&self.pipeline, &event)
        {
            return;
        }
        let lifetime = f64::from(self.options.behavior.event_duration_secs);
        if event.kind == LiveEventKind::Status {
            let topic = event
                .text
                .split_whitespace()
                .next()
                .unwrap_or("状态")
                .to_string();
            self.live_status
                .insert(topic, (truncate_chars(&event.text, 64), now + 30.0));
            if self.live_status.len() > 8 {
                if let Some(key) = self
                    .live_status
                    .iter()
                    .min_by(|a, b| a.1.1.total_cmp(&b.1.1))
                    .map(|(key, _)| key.clone())
                {
                    self.live_status.remove(&key);
                }
            }
            return;
        }
        if !event.id.is_empty() {
            while self
                .event_order
                .front()
                .is_some_and(|(at, _)| now - at >= 15.0)
            {
                if let Some((_, old)) = self.event_order.pop_front() {
                    self.event_ids.remove(&old);
                }
            }
            let key = (event.kind as u8, event.id.clone());
            if !self.event_ids.insert(key.clone()) {
                return;
            }
            if self.event_order.len() >= 512
                && let Some((_, old)) = self.event_order.pop_front()
            {
                self.event_ids.remove(&old);
            }
            self.event_order.push_back((now, key));
        }
        let priority = matches!(event.kind, LiveEventKind::Guard | LiveEventKind::Notice);
        // Merge repeated gift/combo events into the visible row.
        self.live_events.retain(|row| row.expires > now);
        if let Some(row) = self.live_events.iter_mut().find(|row| row.matches(&event)) {
            row.merge(&event, now, lifetime);
            return;
        }
        // Per-second rate limit: the legacy renderer drops excess events.
        if now - self.event_window.0 >= 1.0 {
            self.event_window = (now, 0);
        }
        let limit =
            u16::from(self.options.behavior.event_rate_per_second.max(1)) + u16::from(priority);
        if u16::from(self.event_window.1) >= limit {
            return;
        }
        self.event_window.1 = self.event_window.1.saturating_add(1);
        let max_visible = usize::from(self.options.behavior.event_max_visible.max(1));
        if self.live_events.len() >= max_visible {
            if !priority {
                return;
            }
            let ordinary = self.live_events.iter().position(|row| {
                !matches!(row.event.kind, LiveEventKind::Guard | LiveEventKind::Notice)
            });
            self.live_events.remove(ordinary.unwrap_or(0));
        }
        self.live_events
            .push_back(ActiveLiveEvent::new(event, now, lifetime));
    }

    // A transient near-zero client area is common while toggling fullscreen.
    // Keep the live lanes for one short transition, but allow an intentionally
    // small window to settle. Use elapsed time even in a frozen preview.
    fn defer_collapsed_viewport(&mut self, rect: Rect, scale: f32, elapsed: f64) -> bool {
        if rect.width() * scale >= 80.0 && rect.height() * scale >= 60.0 {
            self.collapsed_at = None;
            return false;
        }
        self.metrics.width * self.metrics.dpi >= 80.0
            && self.metrics.height * self.metrics.dpi >= 15.0
            && elapsed - *self.collapsed_at.get_or_insert(elapsed) < 0.12
    }

    /// Update lane geometry when the window size, DPI or font size changes.
    /// A size change re-fits the running messages and preserves their flight
    /// progress; a font/DPI change re-measures them on the next paint (see
    /// reflow_active). Neither path ever resets the layer, mirroring the legacy
    /// renderer.
    fn update_metrics(&mut self, rect: Rect, pixels_per_point: f32, now: f64) {
        let dpi = dpi_scale(pixels_per_point);
        let physical_height = if rect.height().is_finite() {
            rect.height() * dpi
        } else {
            0.0
        };
        let base_px = clamp_font_size(self.settings.font_size);
        let scaled_px = effective_font_px(
            base_px,
            physical_height,
            self.options.scale_reference_height,
            self.options.scale_with_window,
        );
        let font = (scaled_px / dpi).clamp(8.0, 96.0);
        let area_height = danmaku_area_points(
            rect.height(),
            self.options.display_area_percent,
            self.options.behavior.bottom_safe_percent,
        );
        let width = rect.width().max(1.0);
        let duration = danmaku_duration_secs(self.options.speed_percent) as f32;
        let previous_count = self.scheduler.active().len();
        // User safety areas are expressed as a percentage of the picture; the
        // lanes live inside the (smaller) danmaku area, so bands outside it are
        // simply never intersected.
        let mut bands = reserved_bands_from_areas(&self.options.reserved_areas, rect.height());
        if let Some(band) = self.event_band {
            bands.push(band);
        }
        // Fixed messages additionally keep clear of the real paid-message card
        // rectangle (horizontal + vertical); scrolling messages only pass under
        // the cards, like the legacy ExcludeClip behaviour.
        self.scheduler.set_font(font);
        self.scheduler.set_duration(duration);
        self.scheduler
            .set_line_gap_percent(self.options.line_gap_percent);
        self.scheduler
            .set_capacity(usize::from(self.options.max_visible));
        self.scheduler.set_fixed_layout(
            self.options.behavior.top_fixed_zone_percent,
            self.options.behavior.bottom_fixed_zone_percent,
            self.options.behavior.max_fixed_per_mode,
        );
        self.scheduler.set_reserved_bands(bands);
        self.scheduler.set_fixed_obstacle(self.sc_obstacle);
        let next = SchedulerMetrics {
            font_points: font,
            width,
            height: area_height,
            dpi,
        };
        let font_changed = (self.metrics.font_points - next.font_points).abs() > 0.01;
        let resized = (self.metrics.width - next.width).abs() > 1.0
            || (self.metrics.height - next.height).abs() > 1.0
            || (self.metrics.dpi - next.dpi).abs() > 0.001;
        if font_changed {
            // Re-measure at paint time; the running messages keep their progress
            // and their preferred track. The viewport must still be synced first:
            // otherwise the scheduler keeps its construction-time width (640) and
            // new messages enter from the middle of the picture instead of the
            // right edge (user-visible "danmaku pop in mid-screen / never on the
            // right" bug).
            self.scheduler.set_viewport(width, area_height);
            self.reflow_pending = true;
        } else if resized {
            self.scheduler.refit(width, area_height, now);
        } else {
            // Defensive: a mismatch can only come from a first frame that took
            // the font-change path before the window was resized.
            let (scheduler_width, _) = self.scheduler.viewport();
            if (scheduler_width - width).abs() > 0.5 {
                self.scheduler.set_viewport(width, area_height);
            }
        }
        self.metrics = next;
        if previous_count != self.scheduler.active().len() {
            self.retain_live_chat();
        }
    }

    fn scheduled_message_width(
        &self,
        painter: &egui::Painter,
        message: &danmaku::DanmakuMessage,
        font: &FontId,
    ) -> f32 {
        // Reserve the full counter once. The old 2.2-em estimate clipped
        // four-digit counts and double-counted a suffix already on the item.
        let count = if self.options.behavior.merge_duplicates {
            9999
        } else {
            1
        };
        self.measured_message_width(painter, message, font, count) + 8.0
    }

    fn measured_message_width(
        &self,
        painter: &egui::Painter,
        message: &danmaku::DanmakuMessage,
        font: &FontId,
        count: u32,
    ) -> f32 {
        let show_images = self.options.behavior.show_images;
        let dictionary = show_images.then_some(&self.emoticons);
        let manifest = self
            .color_emoji
            .as_ref()
            .filter(|_| self.options.show_color_emoji)
            .map(|sheet| &sheet.manifest);
        let direct_image = message
            .image_url
            .as_deref()
            .filter(|_| show_images)
            .and_then(|url| self.image_textures.ready(url));
        let image_width = if let Some(texture) = direct_image {
            let mode = effective_emote_size(self.options.emote_size, message.image_large);
            emote_texture_size(font.size, mode, texture, 8.0).x
        } else {
            0.0
        };
        let label = self.display_label(message, direct_image.is_some(), count);
        let text_width = measure_label_width(
            painter,
            &label,
            font,
            &self.options,
            &self.image_textures,
            dictionary,
            manifest,
        );
        image_width + text_width
    }

    fn merged_message_font(
        &self,
        painter: &egui::Painter,
        item: &danmaku::FlyingDanmaku,
        repeat: u32,
    ) -> FontId {
        let base = self.scaled_message_font(item.scale);
        if repeat <= 1 || !self.options.behavior.enlarge_merged {
            return base;
        }
        // The counter and the enlarged glyphs share the same reservation.
        // Only grow into space actually left over by this label and image.
        let width = self.measured_message_width(painter, &item.message, &base, repeat);
        let scale = merge_scale(repeat, self.options.behavior.merged_max_scale_percent)
            .min((item.width - 8.0) / width.max(1.0))
            .min(item.height / (base.size * 1.35))
            .max(1.0);
        self.scaled_message_font(item.scale * scale)
    }

    fn message_rows(&self, message: &danmaku::DanmakuMessage) -> usize {
        if matches!(
            message.mode,
            danmaku::DanmakuMode::Top | danmaku::DanmakuMode::Bottom
        ) {
            return 1;
        }
        emote_rows(
            self.options.behavior.show_images,
            message.image_url.is_some(),
            self.options.emote_size,
            message.image_large,
        )
    }

    fn scaled_message_font(&self, scale: f32) -> FontId {
        FontId::proportional((self.metrics.font_points * scale).clamp(6.0, 96.0))
    }

    fn display_mode(&self, mode: danmaku::DanmakuMode, width: f32) -> danmaku::DanmakuMode {
        let behavior = &self.options.behavior;
        effective_mode(
            mode,
            width,
            self.metrics.width,
            behavior.fixed_overflow_to_scroll && behavior.show_scrolling,
        )
    }

    /// Re-measures every running message and keeps its completed-flight fraction.
    /// A new image, font size or DPI can change the space it occupies.
    fn reflow_active(&mut self, painter: &egui::Painter, now: f64) {
        let previous = self.scheduler.take_active();
        for item in previous {
            let font = self.scaled_message_font(item.scale);
            let width = self.scheduled_message_width(painter, &item.message, &font);
            let progress = item.progress(now);
            let mut message = item.message;
            message.mode = self.display_mode(message.mode, width);
            let rows = self.message_rows(&message);
            let _ = self.scheduler.push_measured_progress(
                message,
                width,
                rows,
                item.scale,
                progress,
                Some(item.lane),
                now,
            );
        }
        self.reflow_pending = false;
    }

    /// Crowded-screen budget: the legacy renderer derives it from the real track
    /// count (min(MaxOnScreen, trackCount*2)), so a short window shrinks earlier.
    fn crowded_budget(&self) -> usize {
        let tracks = self.scheduler.track_count();
        usize::from(self.options.max_visible).min(tracks.saturating_mul(2).max(1))
    }

    fn paint_danmaku(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        now: f64,
        #[cfg(windows)] sprites: &mut Option<native::layered::SpriteBatch>,
    ) {
        if !self.settings.danmaku_visible {
            self.pending.clear();
            return;
        }
        let clipped = painter.with_clip_rect(Rect::from_min_size(
            rect.min,
            Vec2::new(self.metrics.width, self.metrics.height),
        ));
        let painter = &clipped;
        let reflow = self.reflow_pending;
        if reflow {
            self.merged_fonts.clear();
            self.reflow_active(painter, now);
        }
        let base_font = self.metrics.font_points;
        let budget = self.crowded_budget();
        let active = self.scheduler.active().len();
        let due = self
            .pending
            .iter()
            .take(MAX_DANMAKU_PER_FRAME)
            .take_while(|message| message.release_at <= now)
            .count();
        let take = due.min(
            usize::from(self.options.max_visible)
                .saturating_sub(active)
                .max(1),
        );
        let show_images = self.options.behavior.show_images;
        let max_size = (self.scheduler.line_height() / 1.35).max(8.0);
        if take > 0 {
            let batch: Vec<_> = self.pending.drain(..take).collect();
            for pending in batch {
                let mut message = pending.message;
                let platform = self.message_font_scale(&message);
                let priority = message.guard_level > 0;
                let crowd = if priority {
                    1.0
                } else {
                    crowd_scale(
                        self.scheduler.active().len(),
                        budget,
                        self.options.behavior.shrink_when_crowded,
                        self.options.behavior.crowded_scale_percent,
                    )
                };
                let font_points = (base_font * platform * crowd).clamp(6.0, max_size);
                let scale = (font_points / base_font.max(1.0)).clamp(0.3, 1.8);
                let item_font = self.scaled_message_font(scale);
                let scheduled_width = self.scheduled_message_width(painter, &message, &item_font);
                message.mode = self.display_mode(message.mode, scheduled_width);
                let rows = self.message_rows(&message);
                let _ =
                    self.scheduler
                        .push_measured_scaled(message, scheduled_width, rows, scale, now);
            }
        }
        let items = self.scheduler.active();
        let dictionary = show_images.then_some(&self.emoticons);
        let manifest = if self.options.show_color_emoji {
            self.color_emoji.as_ref().map(|sheet| &sheet.manifest)
        } else {
            None
        };
        for item in items {
            let repeat = self.pipeline.count(&item.message.id);
            let item_font = if repeat < 2 || !self.options.behavior.enlarge_merged {
                self.scaled_message_font(item.scale)
            } else if let Some((count, font)) = self.merged_fonts.get(&item.message.id)
                && *count == repeat
            {
                font.clone()
            } else {
                let resized = self.merged_message_font(painter, item, repeat);
                self.merged_fonts
                    .insert(item.message.id.clone(), (repeat, resized.clone()));
                resized
            };
            let font_points = item_font.size;
            let highlighted = self.highlighted_ids.contains(&item.message.id);
            let base_color = if highlighted {
                color_with_alpha(self.options.behavior.highlight_color, 255)
            } else {
                message_color(item.message.color)
            };
            let color = apply_text_opacity(base_color, self.options.text_opacity_percent);
            let text_height = font_points * 1.2;
            let text_y = rect.top() + item.y + ((item.height - text_height) / 2.0).max(0.0);
            #[cfg(windows)]
            let sprite_start = sprites
                .as_ref()
                .map(|_| native::layered::SpriteBatch::shape_count(painter));
            let (left, top) = (rect.left() + item.x(now), text_y);
            #[cfg(windows)]
            let (left, top) = if sprite_start.is_some() {
                (0.0, 0.0)
            } else {
                (left, top)
            };
            let direct_image = item
                .message
                .image_url
                .as_deref()
                .filter(|_| show_images)
                .and_then(|url| {
                    request_emote_texture(
                        painter,
                        &mut self.image_textures,
                        &self.image_loader,
                        url,
                        &[],
                    )
                });
            let (label, label_left) = if let Some(texture) = direct_image {
                let mode = effective_emote_size(self.options.emote_size, item.message.image_large);
                let size = emote_texture_size(font_points, mode, &texture, 8.0);
                painter.image(
                    texture.id(),
                    Rect::from_min_size(Pos2::new(left, top), size),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                (
                    self.display_label(&item.message, true, repeat),
                    left + size.x,
                )
            } else {
                (self.display_label(&item.message, false, repeat), left)
            };
            if !label.is_empty() {
                let outline = danmaku_outline(&self.options, item_font.size);
                paint_label_segments(
                    painter,
                    Pos2::new(label_left, top),
                    &label,
                    &item_font,
                    color,
                    &self.options,
                    &outline,
                    self.color_emoji.as_ref(),
                    dictionary,
                    manifest,
                    &mut self.image_textures,
                    &self.image_loader,
                );
            }
            #[cfg(windows)]
            if let (Some(batch), Some(first)) = (sprites.as_mut(), sprite_start) {
                batch.capture(painter, first, item, rect.left(), text_y);
            }
        }
        // Stable frames only move existing sprites. No IDs can have disappeared
        // here unless the scheduler reflowed or tried to place new messages.
        if reflow || take > 0 {
            self.retain_live_chat();
        }
    }

    fn retain_live_chat(&mut self) {
        if !self.pipeline.has_display_groups()
            && self.highlighted_ids.is_empty()
            && self.merged_fonts.is_empty()
        {
            return;
        }
        let live_ids: std::collections::BTreeSet<&str> = self
            .scheduler
            .active()
            .iter()
            .map(|item| item.message.id.as_str())
            .chain(self.pending.iter().map(|item| item.message.id.as_str()))
            .collect();
        self.pipeline.retain_ids(&live_ids);
        self.merged_fonts
            .retain(|id, _| live_ids.contains(id.as_str()));
        self.highlighted_ids
            .retain(|id| live_ids.contains(id.as_str()));
    }

    /// Applies a pending native click/wheel against the last painted SC layout.
    fn drain_sc_interaction(&mut self, pixels_per_point: f32) {
        let mode = self.visible_sc_mode();
        let (click, wheel, drag) = {
            let Ok(mut state) = self.interaction.lock() else {
                return;
            };
            // A click can arrive just before F10 or the overlay hide hotkey.
            // Never apply it against an invisible card from the last frame.
            if self.user_hidden || mode == ScMode::Off {
                state.discard_pending();
                return;
            }
            let drag = state.bar_drag.or_else(|| state.bar_release.take());
            (state.click.take(), std::mem::take(&mut state.wheel), drag)
        };
        let scale = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
            pixels_per_point
        } else {
            1.0
        };
        // Scrollbar drag: map the thumb position back to the pixel scroll offset.
        if let (Some((grab_offset, y)), Some(track), Some(thumb)) =
            (drag, self.sc_bar_track, self.sc_bar_thumb)
        {
            self.sc_scroll = sc_bar_scroll_for(
                y / scale,
                grab_offset / scale,
                track.top(),
                track.height(),
                thumb.height(),
                self.sc_max_scroll,
            );
            return;
        }
        if wheel != 0.0 && matches!(mode, ScMode::Full | ScMode::Compact) {
            self.sc_scroll = sc_scroll_after(self.sc_scroll, wheel, self.sc_max_scroll);
        }
        let Some((x, y)) = click else {
            return;
        };
        if !self.options.sc_clickable {
            return;
        }
        let point = Pos2::new(x / scale, y / scale);
        let rects: Vec<ScCardRect> = self.sc_cards.iter().map(|(rect, _)| *rect).collect();
        match resolve_sc_click(&rects, point, self.sc_area) {
            ScClick::Close(index) => {
                if let Some((_, display_id)) = self.sc_cards.get(index) {
                    self.super_chats.dismiss(*display_id);
                }
            }
            ScClick::Toggle(_) => {
                // Legacy widget cycles the display form on click. The legacy
                // order ends with "off"; this build cycles full -> compact ->
                // badge -> full so a click can never leave an invisible state
                // that only a settings round-trip can undo.
                self.cycle_sc_mode(false);
            }
            ScClick::None => {}
        }
    }

    /// Surface alpha for paid-message fills: solid-text mode keeps glyphs
    /// opaque and only the card surfaces use the opacity setting.
    fn sc_surface_alpha(&self) -> u8 {
        surface_alpha(self.options.opacity_percent, self.options.solid_text)
    }

    /// Legacy close button: translucent round background with a white cross.
    fn paint_sc_close(painter: &egui::Painter, rect: Rect, _scale: f32) {
        if !rect.is_positive() {
            return;
        }
        painter.circle_filled(
            rect.center(),
            rect.width() / 2.0,
            Color32::from_black_alpha(90),
        );
        let pad = rect.width() * 0.32;
        let stroke = Stroke::new(
            (rect.width() * 0.12).max(1.0),
            Color32::from_white_alpha(235),
        );
        painter.line_segment(
            [
                Pos2::new(rect.left() + pad, rect.top() + pad),
                Pos2::new(rect.right() - pad, rect.bottom() - pad),
            ],
            stroke,
        );
        painter.line_segment(
            [
                Pos2::new(rect.right() - pad, rect.top() + pad),
                Pos2::new(rect.left() + pad, rect.bottom() - pad),
            ],
            stroke,
        );
    }

    /// Truncates one text run to max_width using the same measurement as the
    /// painter, appending an ellipsis when characters had to be dropped.
    fn truncate_to_width(
        &self,
        painter: &egui::Painter,
        text: &str,
        font: &FontId,
        max_width: f32,
    ) -> String {
        if max_width <= 0.0 {
            return String::new();
        }
        // Headers, compact messages and status labels use a plain egui galley.
        let text = text.replace(['\r', '\n'], " ");
        let measure = |s: &str| {
            painter
                .layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE)
                .size()
                .x
        };
        if measure(&text) <= max_width {
            return text;
        }
        if measure("…") > max_width {
            return String::new();
        }
        let ends: Vec<usize> = text.grapheme_indices(true).map(|(i, _)| i).collect();
        let fit = ends.partition_point(|&end| measure(&format!("{}…", &text[..end])) <= max_width);
        format!("{}…", &text[..ends[fit.saturating_sub(1)]])
    }

    /// Width of one paid-message text fragment, measured with the same segment
    /// renderer that draws it (colour emoji cells and platform emoticon images
    /// included), so wrapping and painting agree.
    fn sc_text_width(&self, painter: &egui::Painter, text: &str, font: &FontId) -> f32 {
        let show_images = self.options.behavior.show_images;
        let manifest = if self.options.show_color_emoji {
            self.color_emoji.as_ref().map(|sheet| &sheet.manifest)
        } else {
            None
        };
        measure_label_width(
            painter,
            text,
            font,
            &self.options,
            &self.image_textures,
            show_images.then_some(&self.emoticons),
            manifest,
        )
    }

    /// Wraps paid-message body text into at most max_lines lines measured with
    /// the same painter that draws it, so emoji/emoticon widths agree.
    fn wrap_sc_lines(
        &self,
        painter: &egui::Painter,
        text: &str,
        font: &FontId,
        width: f32,
        max_lines: usize,
    ) -> Vec<String> {
        let flat = text.replace('\r', "").replace('\n', " ");
        if flat.trim().is_empty() || max_lines == 0 {
            return Vec::new();
        }
        let mut lines: Vec<String> = Vec::new();
        let mut start = 0;
        let mut ends = Vec::new();
        while start < flat.len() && lines.len() < max_lines {
            ends.clear();
            let mut end = start;
            while end < flat.len() {
                let next =
                    if self.options.behavior.show_images && flat[end..].starts_with(['[', '［']) {
                        self.emoticons
                            .try_match_at(&flat, end)
                            .map(|(_, next)| next)
                    } else {
                        None
                    };
                let next =
                    next.unwrap_or_else(|| end + flat[end..].graphemes(true).next().unwrap().len());
                if self.sc_text_width(painter, &flat[start..next], font) > width {
                    break;
                }
                ends.push(next);
                end = next;
            }
            if end == start || (lines.len() + 1 == max_lines && end < flat.len()) {
                // Do not split a flag, joined emoji or emote code to make
                // room for the marker. An exact fit needs no marker at all.
                loop {
                    let tail = format!("{}…", &flat[start..end]);
                    if self.sc_text_width(painter, &tail, font) <= width {
                        lines.push(tail);
                        break;
                    }
                    if ends.pop().is_none() {
                        break;
                    }
                    end = ends.last().copied().unwrap_or(start);
                }
                break;
            }
            lines.push(flat[start..end].to_owned());
            start = end;
        }
        lines
    }
    /// Avatar: platform square image masked into a circle by the texture loader;
    /// falls back to a white circle with the first character, like the legacy
    /// widget. Images are downloaded through the existing bounded pipeline.
    fn paint_sc_avatar(&mut self, painter: &egui::Painter, rect: Rect, card: &ScCard) {
        let full_uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let mut painted = false;
        if !card.face.is_empty() {
            if let Some(texture) = request_image_texture_round(
                painter,
                &mut self.image_textures,
                &self.image_loader,
                &card.face,
            ) {
                painter.image(texture.id(), rect, full_uv, Color32::WHITE);
                painted = true;
            }
        }
        if painted {
            // Optional B站 avatar frame (face_frame), drawn on top of the avatar
            // at 34/30 of the avatar box, like the legacy widget.
            if !card.face_frame.is_empty() {
                if let Some(frame) = request_image_texture(
                    painter,
                    &mut self.image_textures,
                    &self.image_loader,
                    &card.face_frame,
                ) {
                    let frame_size = rect.width() * (34.0 / 30.0);
                    let frame_rect = Rect::from_center_size(rect.center(), Vec2::splat(frame_size));
                    painter.image(frame.id(), frame_rect, full_uv, Color32::WHITE);
                }
            }
            return;
        }
        painter.circle_filled(
            rect.center(),
            rect.width() / 2.0,
            Color32::from_white_alpha(235),
        );
        let _ = full_uv;
        let initial = card
            .user
            .graphemes(true)
            .next()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".into());
        let font = FontId::proportional((rect.width() * 0.5).max(8.0));
        let galley = painter.layout_no_wrap(
            initial,
            font,
            color_with_alpha(card.background_bottom_color, 255),
        );
        painter.galley(
            rect.center() - galley.size() / 2.0,
            galley,
            color_with_alpha(card.background_bottom_color, 255),
        );
    }

    /// Body text + optional platform translation lines for one full card, plus
    /// the resulting content-band height. Shared by the height measurement pass
    /// and the painter so both always agree.
    fn sc_full_content(
        &self,
        painter: &egui::Painter,
        card: &ScCard,
        scale: f32,
        width: f32,
    ) -> ScBody {
        let padx = 10.0 * scale;
        let pady = 8.0 * scale;
        let line_height = 20.0 * scale;
        let text_width = (width - 2.0 * padx).max(1.0);
        let body_font = FontId::proportional((12.0 * scale).max(6.0));
        let lines = self.wrap_sc_lines(painter, &card.text, &body_font, text_width, 8);
        let trans_font = FontId::proportional((10.8 * scale).max(6.0));
        let trans_lines = if card.message_trans.trim().is_empty() {
            Vec::new()
        } else {
            self.wrap_sc_lines(painter, &card.message_trans, &trans_font, text_width, 4)
        };
        let rows = lines.len().max(1) + trans_lines.len();
        let content_height = (rows as f32 * line_height + pady * 2.0).max(38.0 * scale);
        (lines, trans_lines, content_height)
    }

    // A stack can contain 200 cards. Wrap each immutable body once, even when
    // its progress bar or the scrollbar is moving every frame.
    fn sc_body_heights(&mut self, painter: &egui::Painter, scale: f32, width: f32) -> Vec<f32> {
        let mut heights = Vec::with_capacity(self.super_chats.len());
        let dpi = painter.ctx().pixels_per_point();
        for card in self.super_chats.cards().iter().rev() {
            let inline = self.options.behavior.show_images
                && (card.text.contains(['[', '［']) || card.message_trans.contains(['[', '［']));
            let key = ScBodyKey {
                scale,
                width,
                dpi,
                color_emoji: self.options.show_color_emoji,
                inline: inline.then_some((
                    self.emoticons_version,
                    self.image_textures.layout_revision,
                    self.options.emote_size,
                )),
            };
            if let Some(cached) = self.sc_bodies.get(&card.display_id)
                && cached.key == key
            {
                heights.push(68.0 * scale + cached.body.2);
                continue;
            }
            let body = Arc::new(self.sc_full_content(painter, card, scale, width));
            heights.push(68.0 * scale + body.2);
            self.sc_bodies
                .insert(card.display_id, CachedScBody { key, body });
        }
        if self.sc_bodies.len() > self.super_chats.len() {
            let live: std::collections::BTreeSet<_> = self
                .super_chats
                .cards()
                .iter()
                .map(|card| card.display_id)
                .collect();
            self.sc_bodies.retain(|id, _| live.contains(id));
        }
        heights
    }

    /// Full paid-message card, mirroring the B站 full-screen widget: a header
    /// band (background_color) with the circular avatar, name and price, a
    /// content band (background_bottom_color) with the message text, and a
    /// white progress track below the card.
    fn paint_sc_full(
        &mut self,
        painter: &egui::Painter,
        card: &ScCard,
        rect: Rect,
        scale: f32,
        now: f64,
        content: &ScBody,
    ) {
        let alpha = self.sc_surface_alpha();
        let padx = 10.0 * scale;
        let pady = 8.0 * scale;
        let top_height = 50.0 * scale;
        let line_height = 20.0 * scale;
        let avatar = if self.options.sc_show_avatar {
            30.0 * scale
        } else {
            0.0
        };
        let text_x = rect.left()
            + padx
            + if avatar > 0.0 {
                avatar + 6.0 * scale
            } else {
                0.0
            };
        let body_size = (12.0 * scale).max(6.0);
        let body_font = FontId::proportional(body_size);
        let (lines, trans_lines, content_height) = content;
        let content_height = *content_height;
        let radius = egui::CornerRadius::same((6.0 * scale).round().clamp(1.0, 24.0) as u8);
        // Both colors use the same outer silhouette and one physical-pixel
        // split. Clipping, unlike two antialiased fills, neither overlaps the
        // translucent surfaces nor leaves a hairline between them.
        let surface = Rect::from_min_size(
            rect.min,
            Vec2::new(rect.width(), top_height + content_height),
        );
        let (head, body) = sc_surface_clips(surface, top_height, painter.ctx().pixels_per_point());
        painter.with_clip_rect(head).rect_filled(
            surface,
            radius,
            color_with_alpha(card.background_color, alpha),
        );
        painter.with_clip_rect(body).rect_filled(
            surface,
            radius,
            color_with_alpha(card.background_bottom_color, alpha),
        );
        painter.rect_stroke(
            surface,
            radius,
            Stroke::new(
                1.0_f32.max(scale),
                color_with_alpha(card.background_bottom_color, alpha),
            ),
            StrokeKind::Inside,
        );
        if avatar > 0.0 {
            let avatar_rect = Rect::from_min_size(
                Pos2::new(rect.left() + padx, rect.top() + (top_height - avatar) / 2.0),
                Vec2::splat(avatar),
            );
            self.paint_sc_avatar(painter, avatar_rect, card);
        }
        let name_color = readable_text_color(card.name_color, card.background_color);
        let price_color = readable_text_color(0x333333, card.background_color);
        let name_font = FontId::proportional(body_size);
        let right_inset = if self.options.sc_clickable {
            26.0 * scale
        } else {
            padx
        };
        let name = self.truncate_to_width(
            painter,
            &card.user,
            &name_font,
            rect.right() - text_x - right_inset,
        );
        let name_galley = painter.layout_no_wrap(name, name_font.clone(), name_color);
        let name_height = name_galley.size().y;
        painter.galley(
            Pos2::new(text_x, rect.top() + pady + 2.0 * scale),
            name_galley,
            name_color,
        );
        let price_galley = painter.layout_no_wrap(
            price_label(card.price_cents),
            name_font.clone(),
            price_color,
        );
        painter.galley(
            Pos2::new(
                text_x,
                rect.top() + pady + 2.0 * scale + name_height + 2.0 * scale,
            ),
            price_galley,
            price_color,
        );
        let body_color = color_with_alpha(card.message_font_color, 255);
        let show_images = self.options.behavior.show_images;
        let dictionary = show_images.then_some(&self.emoticons);
        let manifest = if self.options.show_color_emoji {
            self.color_emoji.as_ref().map(|sheet| &sheet.manifest)
        } else {
            None
        };
        for (index, line) in lines.iter().enumerate() {
            paint_label_segments(
                painter,
                Pos2::new(
                    rect.left() + padx,
                    rect.top() + top_height + pady + index as f32 * line_height,
                ),
                line,
                &body_font,
                body_color,
                &self.options,
                &[],
                self.color_emoji.as_ref(),
                dictionary,
                manifest,
                &mut self.image_textures,
                &self.image_loader,
            );
        }
        if !trans_lines.is_empty() {
            let trans_font = FontId::proportional((10.8 * scale).max(6.0));
            let trans_color = Color32::from_rgba_unmultiplied(
                body_color.r(),
                body_color.g(),
                body_color.b(),
                200,
            );
            for (index, line) in trans_lines.iter().enumerate() {
                paint_label_segments(
                    painter,
                    Pos2::new(
                        rect.left() + padx,
                        rect.top()
                            + top_height
                            + pady
                            + (lines.len().max(1) + index) as f32 * line_height,
                    ),
                    line,
                    &trans_font,
                    trans_color,
                    &self.options,
                    &[],
                    self.color_emoji.as_ref(),
                    dictionary,
                    manifest,
                    &mut self.image_textures,
                    &self.image_loader,
                );
            }
        }
        // ---- progress track below the card ----
        let track_y = rect.top() + top_height + content_height + 4.0 * scale;
        let track_height = 4.0 * scale;
        let track = Rect::from_min_size(
            Pos2::new(rect.left(), track_y),
            Vec2::new(rect.width(), track_height),
        );
        painter.rect_filled(
            track,
            egui::CornerRadius::same((track_height / 2.0).round().max(1.0) as u8),
            Color32::WHITE,
        );
        let ratio = sc_progress_ratio(card.created, card.expires, now);
        if ratio > 0.001 {
            let fill = Rect::from_min_size(
                track.min,
                Vec2::new((track.width() * ratio).max(1.0), track.height()),
            );
            painter.rect_filled(
                fill,
                egui::CornerRadius::same((track_height / 2.0).round().max(1.0) as u8),
                color_with_alpha(card.background_bottom_color, alpha),
            );
        }
    }

    /// Compact paid-message card: a single 36*scale row with the circular
    /// avatar, a bold-ish "name price元" head and the truncated message body.
    fn paint_sc_compact(&mut self, painter: &egui::Painter, card: &ScCard, rect: Rect, scale: f32) {
        let alpha = self.sc_surface_alpha();
        let height = 36.0 * scale;
        let radius = egui::CornerRadius::same((6.0 * scale).round().clamp(1.0, 24.0) as u8);
        let card_rect = Rect::from_min_size(rect.min, Vec2::new(rect.width(), height));
        painter.rect_filled(
            card_rect,
            radius,
            color_with_alpha(card.background_color, alpha),
        );
        painter.rect_stroke(
            card_rect,
            radius,
            Stroke::new(
                1.0_f32.max(scale),
                color_with_alpha(card.background_bottom_color, 255),
            ),
            StrokeKind::Inside,
        );
        let pad = 6.0 * scale;
        let mut content_left = rect.left() + pad;
        if self.options.sc_show_avatar {
            let avatar = height - pad * 2.0;
            let avatar_rect = Rect::from_min_size(
                Pos2::new(content_left, rect.top() + pad),
                Vec2::splat(avatar),
            );
            self.paint_sc_avatar(painter, avatar_rect, card);
            content_left += avatar + pad;
        }
        let font_size = (12.0 * scale).max(6.0);
        let font = FontId::proportional(font_size);
        let name_color = readable_text_color(card.name_color, card.background_color);
        let body_color = readable_text_color(card.background_bottom_color, card.background_color);
        // Reserve room for the × close button so neither head nor body can slide
        // underneath it.
        let close_reserve = if self.options.sc_clickable {
            16.0 * scale + 6.0 * scale + 4.0 * scale
        } else {
            2.0 * scale
        };
        let right_limit = rect.right() - pad - close_reserve;
        let available = (right_limit - content_left).max(8.0);
        let price = price_label(card.price_cents);
        // The head keeps its price; the name shrinks (with ellipsis) when needed.
        let head_for = |name: &str| format!("{name} {price} ");
        let suffix = painter.layout_no_wrap(head_for(""), font.clone(), name_color);
        let user = self.truncate_to_width(
            painter,
            &card.user,
            &font,
            available * 0.6 - suffix.size().x,
        );
        let head = head_for(&user);
        let head_galley = painter.layout_no_wrap(head.clone(), font.clone(), name_color);
        let line_y = rect.top() + (height - head_galley.size().y) / 2.0;
        let head_width = head_galley.size().x;
        painter.galley(Pos2::new(content_left, line_y), head_galley, name_color);
        let room = (right_limit - content_left - head_width).max(0.0);
        if room > font_size * 1.5 {
            let body_text = card.text.replace('\n', " ");
            let body = self.truncate_to_width(painter, &body_text, &font, room - 2.0);
            let body_galley = painter.layout_no_wrap(body, font, body_color);
            painter.galley(
                Pos2::new(content_left + head_width, line_y),
                body_galley,
                body_color,
            );
        }
    }

    /// Badge form: a content-sized pill showing
    /// "SC ×N  <first 12 characters of the newest message>", anchored to the
    /// card's right edge (left edge for the left corners) with the platform
    /// card colours. Returns the painted rect for hit testing.
    fn paint_sc_badge(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        scale: f32,
        px_to_points: f32,
    ) -> Option<Rect> {
        let newest = self.super_chats.cards().last()?;
        let count = self.super_chats.cards().len();
        let text = format!(
            "SC ×{count}  {}",
            truncate_chars(&newest.text, SC_BADGE_PREVIEW_CHARS).replace(['\r', '\n'], " ")
        );
        let font = FontId::proportional((13.0 * scale).max(6.0));
        let color = color_with_alpha(newest.message_font_color, 255);
        let text = self.truncate_to_width(
            painter,
            &text,
            &font,
            rect.width() - 4.0 * SC_CARD_MARGIN * scale,
        );
        let galley = painter.layout_no_wrap(text, font, color);
        let mut badge = sc_badge_rect(
            rect,
            self.options.sc_corner,
            scale,
            galley.size().x,
            galley.size().y,
            px_to_points,
        );
        // Snap to whole physical pixels: rounding the content-sized pill in
        // points can leave it 1-3 px short of the card's right edge.
        if px_to_points.is_finite() && px_to_points > 0.0 {
            let ppp = 1.0 / px_to_points;
            let width = (badge.width() * ppp).round().max(1.0) / ppp;
            let right = (badge.right() * ppp).round() / ppp;
            let height = (badge.height() * ppp).round().max(1.0) / ppp;
            let top = (badge.top() * ppp).round() / ppp;
            badge = Rect::from_min_size(Pos2::new(right - width, top), Vec2::new(width, height));
        }
        let radius = egui::CornerRadius::same((badge.height() / 2.0).round().max(1.0) as u8);
        painter.rect_filled(
            badge,
            radius,
            color_with_alpha(newest.background_bottom_color, 255),
        );
        painter.galley(
            Pos2::new(
                badge.left() + 10.0 * scale,
                badge.center().y - galley.size().y / 2.0,
            ),
            galley,
            color,
        );
        Some(badge)
    }

    fn paint_super_chats(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        pixels_per_point: f32,
        now: f64,
    ) {
        let mode = self.visible_sc_mode();
        if mode != ScMode::Full || self.super_chats.is_empty() {
            self.sc_bodies.clear();
        }
        if mode == ScMode::Off || self.super_chats.cards().is_empty() {
            clear_sc_hits();
            self.sc_cards.clear();
            self.sc_scroll = 0.0;
            self.sc_max_scroll = 0.0;
            self.sc_obstacle = None;
            self.sc_bar_track = None;
            self.sc_bar_thumb = None;
            publish_sc_bar(None, None, pixels_per_point);
            return;
        }
        let scale = sc_points_scale(
            self.options.sc_scale_percent,
            rect.height(),
            self.options.scale_reference_height,
            self.options.scale_with_window,
        );
        let px_to_points = 1.0 / dpi_scale(pixels_per_point);
        let scale = fitted_sc_scale(rect, scale, px_to_points);
        if mode == ScMode::Badge {
            let Some(badge) = self.paint_sc_badge(painter, rect, scale, px_to_points) else {
                clear_sc_hits();
                return;
            };
            self.sc_area = rect;
            self.sc_cards = vec![(
                ScCardRect {
                    rect: badge,
                    close: Rect::NOTHING,
                },
                0,
            )];
            self.sc_bar_track = None;
            self.sc_bar_thumb = None;
            self.update_sc_obstacle(rect);
            publish_sc_bar(None, None, pixels_per_point);
            publish_sc_hits(
                &self.sc_cards,
                pixels_per_point,
                rect,
                self.options.sc_clickable,
            );
            return;
        }
        // Newest first: the legacy stack paints the newest card closest to the
        // corner and pushes older cards away from it.
        let count = self.super_chats.len();
        let heights: Vec<f32> = if mode == ScMode::Compact {
            vec![36.0 * scale; count]
        } else {
            self.sc_body_heights(painter, scale, fitted_sc_width(rect, scale))
        };
        let layout = sc_layout(
            rect,
            self.options.sc_corner,
            scale,
            &heights,
            self.options.sc_max_stack,
            self.sc_scroll,
            px_to_points,
        );
        self.sc_area = layout.view;
        self.sc_max_scroll = layout.max_scroll;
        self.sc_scroll = layout.scroll;
        let clickable = self.options.sc_clickable;
        let scrollable = layout.max_scroll > 0.5;
        let clipped = painter.with_clip_rect(layout.view);
        let painter = &clipped;
        self.sc_cards.clear();
        for (index, position) in layout.cards.iter().enumerate() {
            let card_rect = position.rect;
            if !card_rect.intersects(layout.view) {
                continue;
            }
            let card = self.super_chats.cards()[count - 1 - index].clone();
            if mode == ScMode::Compact {
                self.paint_sc_compact(painter, &card, card_rect, scale);
            } else {
                let body = self.sc_bodies[&card.display_id].body.clone();
                self.paint_sc_full(painter, &card, card_rect, scale, now, &body);
            }
            let close = if clickable {
                Self::paint_sc_close(painter, position.close, scale);
                position.close
            } else {
                Rect::NOTHING
            };
            self.sc_cards.push((
                ScCardRect {
                    rect: card_rect,
                    close,
                },
                card.display_id,
            ));
        }
        let dragging = self
            .interaction
            .lock()
            .map(|state| state.bar_drag.is_some())
            .unwrap_or(false);
        if let (Some(track), Some(thumb)) = (layout.scrollbar, layout.thumb) {
            painter.rect_filled(
                track,
                egui::CornerRadius::same(2),
                Color32::from_white_alpha(70),
            );
            painter.rect_filled(
                thumb,
                egui::CornerRadius::same(2),
                Color32::from_white_alpha(if dragging { 235 } else { 190 }),
            );
        }
        self.sc_bar_track = layout.scrollbar;
        self.sc_bar_thumb = layout.thumb;
        publish_sc_bar(layout.scrollbar, layout.thumb, pixels_per_point);
        self.update_sc_obstacle(rect);
        publish_sc_hits(
            &self.sc_cards,
            pixels_per_point,
            layout.view,
            clickable || scrollable,
        );
    }

    fn update_sc_obstacle(&mut self, canvas: Rect) {
        // The scroll viewport can span the entire player even with one short
        // card. Only the painted stack can obstruct a fixed line.
        let visible = self
            .sc_cards
            .iter()
            .map(|(card, _)| card.rect.intersect(self.sc_area))
            .chain(self.sc_bar_track)
            .filter(Rect::is_positive)
            .fold(Rect::NOTHING, Rect::union)
            .translate(-canvas.min.to_vec2());
        let obstacle = visible.is_positive().then_some((
            visible.top(),
            visible.bottom(),
            visible.left(),
            visible.right(),
        ));
        if obstacle != self.sc_obstacle
            && obstacle.is_some()
            && self.scheduler.active().iter().any(|item| {
                matches!(
                    item.message.mode,
                    danmaku::DanmakuMode::Top | danmaku::DanmakuMode::Bottom
                ) && visible.intersects(Rect::from_min_size(
                    Pos2::new(item.x(item.start), item.y),
                    Vec2::new(item.width, item.height),
                ))
            })
        {
            self.reflow_pending = true;
        }
        self.sc_obstacle = obstacle;
    }

    /// Window scale used by the live-event strip (legacy _uiScale): picture
    /// height over the reference height, or 1.0 at a fixed logical size.
    fn event_ui_scale(&self, rect: Rect) -> f32 {
        sc_points_scale(
            100,
            rect.height(),
            self.options.scale_reference_height,
            self.options.scale_with_window,
        )
        .clamp(0.45, 4.5)
    }

    /// Viewport rectangle of the upper-left live-event strip. It avoids the
    /// paid-message cards and the user safety areas, like the legacy
    /// MeasureEventReservation search.
    fn event_band_rect(&self, rect: Rect) -> Option<Rect> {
        if rect.width() < 40.0 || rect.height() < 40.0 {
            return None;
        }
        let event_rows = self.live_events.len();
        let status_rows = self.live_status.len().min(1);
        if event_rows == 0 && status_rows == 0 {
            return None;
        }
        let ui = self.event_ui_scale(rect);
        let width = (rect.width() - 20.0 * ui).min(350.0 * ui);
        let height = (event_rows as f32 * 30.0 + status_rows as f32 * 24.0) * ui;
        let area_height = danmaku_area_points(
            rect.height(),
            self.options.display_area_percent,
            self.options.behavior.bottom_safe_percent,
        );
        if width < 12.0 * ui + 8.0 || height > area_height {
            return None;
        }
        let obstacle = self.sc_obstacle.map(|(y0, y1, x0, x1)| {
            (
                rect.top() + y0,
                rect.top() + y1,
                rect.left() + x0,
                rect.left() + x1,
            )
        });
        let reserved: Vec<Rect> = self
            .options
            .reserved_areas
            .iter()
            .map(|area| {
                Rect::from_min_size(
                    Pos2::new(
                        rect.left() + f32::from(area.x) * rect.width() / 100.0,
                        rect.top() + f32::from(area.y) * rect.height() / 100.0,
                    ),
                    Vec2::new(
                        f32::from(area.width) * rect.width() / 100.0,
                        f32::from(area.height) * rect.height() / 100.0,
                    ),
                )
            })
            .collect();
        let step = (8.0 * ui).max(4.0);
        let mut y = rect.top() + 10.0 * ui;
        while y + height <= rect.top() + area_height {
            let candidate = Rect::from_min_size(
                Pos2::new(rect.left() + 10.0 * ui, y),
                Vec2::new(width, height),
            );
            let blocked_by_sc = obstacle.is_some_and(|(top, bottom, left, right)| {
                candidate.top() < bottom
                    && candidate.bottom() > top
                    && candidate.left() < right
                    && candidate.right() > left
            });
            let blocked_by_area = reserved.iter().any(|area| area.intersects(candidate));
            if !blocked_by_sc && !blocked_by_area {
                return Some(candidate);
            }
            y += step;
        }
        None
    }

    /// Legacy live-event strip: upper-left rows with the dark translucent
    /// background, a white 13*ui label per event, and the merged room-status
    /// line at the bottom of the strip.
    fn paint_live_events(&self, painter: &egui::Painter, rect: Rect) {
        let Some(band) = self.event_band_rect(rect) else {
            return;
        };
        let ui = self.event_ui_scale(rect);
        let background = Color32::from_rgba_unmultiplied(22, 35, 52, 180);
        let row_height = 28.0 * ui;
        let row_gap = 2.0 * ui;
        let font = FontId::proportional((13.0 * ui).max(8.0));
        let mut y = band.top();
        for row_data in &self.live_events {
            let event = &row_data.event;
            let row = Rect::from_min_size(
                Pos2::new(band.left(), y),
                Vec2::new(band.width(), row_height),
            );
            painter.rect_filled(row, egui::CornerRadius::same(2), background);
            let label = self.truncate_to_width(
                painter,
                &live_event_label(event),
                &font,
                (row.width() - 12.0 * ui).max(8.0),
            );
            painter.text(
                Pos2::new(row.left() + 6.0 * ui, row.center().y),
                egui::Align2::LEFT_CENTER,
                label,
                font.clone(),
                Color32::WHITE,
            );
            y += row_height + row_gap;
        }
        if !self.live_status.is_empty() {
            let mut values: Vec<&str> = Vec::new();
            for topic in ["看过", "点赞", "高能榜"] {
                if let Some((text, _)) = self.live_status.get(topic) {
                    values.push(text);
                }
            }
            if values.is_empty() {
                values = self
                    .live_status
                    .values()
                    .map(|(text, _)| text.as_str())
                    .collect();
            }
            let row = Rect::from_min_size(
                Pos2::new(band.left(), y),
                Vec2::new(band.width(), 22.0 * ui),
            );
            painter.rect_filled(row, egui::CornerRadius::same(2), background);
            let text = self.truncate_to_width(
                painter,
                &values.join(" · "),
                &font,
                (row.width() - 12.0 * ui).max(8.0),
            );
            painter.text(
                Pos2::new(row.left() + 6.0 * ui, row.center().y),
                egui::Align2::LEFT_CENTER,
                text,
                font,
                Color32::WHITE,
            );
        }
    }

    fn paint_status(&self, painter: &egui::Painter, rect: Rect, pixels_per_point: f32) {
        let dpi = dpi_scale(pixels_per_point);
        let margin = (12.0 / dpi).clamp(6.0, 20.0);
        let status_font = FontId::proportional((15.0 / dpi).clamp(10.0, 19.0));
        let hint_font = FontId::proportional((13.0 / dpi).clamp(9.0, 17.0));
        let mut top = rect.bottom() - margin;
        let mut line = |text, font, color, gap: f32| {
            let galley = painter.layout_no_wrap(text, font, color);
            top -= galley.size().y + gap;
            let position = Pos2::new(rect.left() + margin, top);
            (position, galley, color)
        };
        let hint = self.options.show_shortcut_hint.then(|| {
            line(
                hint_text(&self.settings),
                hint_font,
                Color32::from_white_alpha(150),
                0.0,
            )
        });
        let status = (self.status_at.elapsed().as_secs_f32() < STATUS_VISIBLE_SECS
            && !self.status.is_empty())
        .then(|| {
            line(
                self.status.clone(),
                status_font.clone(),
                Color32::from_white_alpha(200),
                3.0,
            )
        });
        let feedback = (!self.feedback.is_empty()
            && self.feedback_at.elapsed().as_secs_f32() < FEEDBACK_VISIBLE_SECS)
            .then(|| {
                line(
                    self.feedback.clone(),
                    status_font,
                    Color32::from_rgb(255, 214, 102),
                    3.0,
                )
            });
        let lines = [hint, status, feedback];
        let (offset, suppress_hint) = if lines.iter().any(Option::is_some) {
            let bounds = lines.each_ref().map(|line| {
                line.as_ref().map_or(Rect::NOTHING, |(pos, galley, _)| {
                    Rect::from_min_size(*pos, galley.size()).expand(1.0)
                })
            });
            let sc = self.sc_obstacle.map(|(top, bottom, left, right)| {
                Rect::from_min_max(
                    rect.min + Vec2::new(left, top),
                    rect.min + Vec2::new(right, bottom),
                )
            });
            let active = if self.settings.danmaku_visible {
                self.scheduler.active()
            } else {
                &[]
            };
            status_placement(rect, &bounds, active, sc)
        } else {
            (Vec2::ZERO, false)
        };
        for (index, line) in lines.into_iter().enumerate() {
            if index == 0 && suppress_hint {
                continue;
            }
            if let Some((position, galley, color)) = line {
                paint_galley_with_outline(painter, position + offset, galley, color, 1.0);
            }
        }
    }

    fn paint_fatal(&self, ctx: &egui::Context, notice: &FatalNotice) {
        let rect = ctx.content_rect();
        let dpi = dpi_scale(ctx.pixels_per_point());
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("live-hub-chat-overlay"),
        ));
        let remaining = (FATAL_DISPLAY_SECS - notice.since.elapsed().as_secs_f32()).max(0.0);
        let text = format!(
            "{}\n覆盖层将在 {:.0} 秒后关闭",
            truncate_chars(&notice.message, 240),
            remaining.ceil()
        );
        let font = FontId::proportional((18.0 / dpi).clamp(12.0, 26.0));
        let galley = painter.layout(
            text,
            font,
            Color32::from_rgb(255, 214, 214),
            (rect.width() * 0.8).max(240.0),
        );
        let size = galley.size();
        let center = rect.center();
        let background = Rect::from_center_size(center, size + Vec2::splat(24.0));
        painter.rect_filled(
            background,
            egui::CornerRadius::same(10),
            Color32::from_black_alpha(200),
        );
        painter.rect_stroke(
            background,
            egui::CornerRadius::same(10),
            Stroke::new(1.0_f32, Color32::from_rgb(235, 110, 110)),
            StrokeKind::Inside,
        );
        painter.galley(center - size / 2.0, galley, Color32::WHITE);
    }
}

const MAX_REMOTE_TEXTURES: usize = 96;
const MAX_NEW_TEXTURES_PER_FRAME: usize = 16;

struct RemoteTexture {
    texture: egui::TextureHandle,
    loaded_frame: u64,
    last_used_frame: u64,
    used_for_emote: bool,
}

/// Newly uploaded textures become visible to emote layout at the next frame
/// boundary. The scheduler and painter can then share a stable set without
/// copying the texture map or racing the background loader.
#[derive(Default)]
struct RemoteTextures {
    entries: std::collections::BTreeMap<String, RemoteTexture>,
    frame: u64,
    layout_revision: u64,
    layout_texture_loaded: bool,
}

impl RemoteTextures {
    fn begin_frame(&mut self) -> bool {
        let mut reflow = std::mem::take(&mut self.layout_texture_loaded);
        while self.entries.len() > MAX_REMOTE_TEXTURES {
            let key = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| (entry.last_used_frame, entry.loaded_frame))
                .map(|(key, _)| key.clone())
                .expect("over-capacity texture cache is nonempty");
            reflow |= self
                .entries
                .remove(&key)
                .is_some_and(|entry| entry.used_for_emote);
        }
        self.frame += 1;
        if reflow {
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
        reflow
    }

    fn ready(&self, url: &str) -> Option<&egui::TextureHandle> {
        let entry = self.entries.get(url)?;
        (entry.loaded_frame < self.frame).then_some(&entry.texture)
    }

    fn insert(&mut self, key: String, texture: egui::TextureHandle, round: bool) {
        // Rectangular card frames share the unmasked cache with emotes. They
        // may publish a texture after danmaku has used its text fallback.
        self.layout_texture_loaded |= !round;
        self.entries.insert(
            key,
            RemoteTexture {
                texture,
                loaded_frame: self.frame,
                last_used_frame: self.frame,
                used_for_emote: false,
            },
        );
    }
}

fn request_emote_texture(
    painter: &egui::Painter,
    textures: &mut RemoteTextures,
    loader: &crate::images::ImageLoader,
    url: &str,
    mirrors: &[String],
) -> Option<egui::TextureHandle> {
    if !textures.entries.contains_key(url) {
        let _ = request_image_texture_masked(painter, textures, loader, url, mirrors, false)?;
    }
    let entry = textures.entries.get_mut(url)?;
    entry.last_used_frame = textures.frame;
    entry.used_for_emote = true;
    (entry.loaded_frame < textures.frame).then(|| entry.texture.clone())
}

/// Returns a cached GPU texture for one approved remote image, starting the
/// bounded background download on first use. Never blocks the paint thread.
fn request_image_texture(
    painter: &egui::Painter,
    textures: &mut RemoteTextures,
    loader: &crate::images::ImageLoader,
    url: &str,
) -> Option<egui::TextureHandle> {
    request_image_texture_masked(painter, textures, loader, url, &[], false)
}

/// Circular avatar variant used by paid-message cards: the alpha channel is
/// masked to a circle when the texture is created so avatars look round without
/// extra draw calls.
fn request_image_texture_round(
    painter: &egui::Painter,
    textures: &mut RemoteTextures,
    loader: &crate::images::ImageLoader,
    url: &str,
) -> Option<egui::TextureHandle> {
    request_image_texture_masked(painter, textures, loader, url, &[], true)
}

fn request_image_texture_masked(
    painter: &egui::Painter,
    textures: &mut RemoteTextures,
    loader: &crate::images::ImageLoader,
    url: &str,
    mirrors: &[String],
    round: bool,
) -> Option<egui::TextureHandle> {
    let round_key = round.then(|| format!("round:{url}"));
    let key = round_key.as_deref().unwrap_or(url);
    if let Some(entry) = textures.entries.get_mut(key) {
        entry.last_used_frame = textures.frame;
        return Some(entry.texture.clone());
    }
    // Leave a small upload allowance. Eviction at a frame boundary keeps
    // emote geometry stable throughout measurement and painting.
    if textures.entries.len() >= MAX_REMOTE_TEXTURES + MAX_NEW_TEXTURES_PER_FRAME {
        return None;
    }
    let ctx = painter.ctx().clone();
    let image = loader.request_with_mirrors(url, mirrors, move || ctx.request_repaint())?;
    let mut rgba = std::borrow::Cow::Borrowed(image.rgba.as_slice());
    if round {
        let rgba = rgba.to_mut();
        let width = image.width as f32;
        let height = image.height as f32;
        let center = (width / 2.0, height / 2.0);
        let radius = width.min(height) / 2.0;
        for y in 0..image.height {
            for x in 0..image.width {
                let dx = x as f32 + 0.5 - center.0;
                let dy = y as f32 + 0.5 - center.1;
                let distance = (dx * dx + dy * dy).sqrt();
                let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
                let index = (y * image.width + x) * 4 + 3;
                if let Some(alpha) = rgba.get_mut(index) {
                    *alpha = (u16::from(*alpha) * (coverage * 255.0) as u16 / 255) as u8;
                }
            }
        }
    }
    let texture = painter.ctx().load_texture(
        "danmaku-remote-image",
        egui::ColorImage::from_rgba_unmultiplied([image.width, image.height], &rgba),
        egui::TextureOptions::LINEAR,
    );
    textures.insert(
        round_key.unwrap_or_else(|| url.to_owned()),
        texture.clone(),
        round,
    );
    painter.ctx().request_repaint();
    Some(texture)
}

/// Outline offsets for the configured edge style (empty when stroke is off).
fn danmaku_outline(options: &OverlaySettings, font_points: f32) -> Vec<(f32, f32)> {
    if options.stroke_enabled {
        stroke_offsets(
            options.border_style,
            f32::from(options.stroke_width),
            font_points,
        )
    } else {
        Vec::new()
    }
}

fn label_segments<'a>(
    label: &'a str,
    dictionary: Option<&crate::danmaku::rich::EmoticonDictionary>,
    manifest: Option<&crate::danmaku::rich::EmojiManifest>,
) -> Vec<crate::danmaku::rich::TextSegment> {
    crate::danmaku::rich::split_text_segments(label, dictionary, manifest)
}

fn emote_texture_size(
    font_size: f32,
    mode: EmoteSizeMode,
    texture: &egui::TextureHandle,
    max_width_factor: f32,
) -> Vec2 {
    let (_, height) = emoticon_size(font_size, mode, 0, 0);
    Vec2::new(
        (height * texture.aspect_ratio()).min(font_size * max_width_factor),
        height,
    )
}

fn measure_label_width(
    painter: &egui::Painter,
    label: &str,
    font: &FontId,
    options: &OverlaySettings,
    textures: &RemoteTextures,
    dictionary: Option<&crate::danmaku::rich::EmoticonDictionary>,
    manifest: Option<&crate::danmaku::rich::EmojiManifest>,
) -> f32 {
    use crate::danmaku::rich::TextSegment;
    let mut width = 0.0;
    for segment in label_segments(label, dictionary, manifest) {
        match segment {
            TextSegment::Text(run) => {
                if !run.is_empty() {
                    width += painter
                        .layout_no_wrap(run, font.clone(), Color32::WHITE)
                        .size()
                        .x;
                }
            }
            TextSegment::EmojiCell { .. } => width += font.size * 1.18,
            TextSegment::Emoticon { code, url } => {
                width += if let Some(texture) = textures.ready(&url) {
                    emote_texture_size(font.size, options.emote_size, texture, 6.0).x
                } else {
                    painter
                        .layout_no_wrap(code, font.clone(), Color32::WHITE)
                        .size()
                        .x
                };
            }
        }
    }
    width
}

#[allow(clippy::too_many_arguments)]
fn paint_label_segments(
    painter: &egui::Painter,
    position: Pos2,
    label: &str,
    font: &FontId,
    color: Color32,
    options: &OverlaySettings,
    outline: &[(f32, f32)],
    emoji: Option<&ColorEmojiSheet>,
    dictionary: Option<&crate::danmaku::rich::EmoticonDictionary>,
    manifest: Option<&crate::danmaku::rich::EmojiManifest>,
    textures: &mut RemoteTextures,
    loader: &crate::images::ImageLoader,
) -> f32 {
    use crate::danmaku::rich::TextSegment;
    let outline_color = Color32::from_black_alpha(230);
    let full_uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    let mut cursor = position.x;
    for segment in label_segments(label, dictionary, manifest) {
        match segment {
            TextSegment::Text(run) => {
                if run.is_empty() {
                    continue;
                }
                let galley = painter.layout_no_wrap(run, font.clone(), color);
                let width = galley.size().x;
                for (dx, dy) in outline.iter().copied() {
                    painter.galley_with_override_text_color(
                        Pos2::new(cursor + dx, position.y + dy),
                        galley.clone(),
                        outline_color,
                    );
                }
                painter.galley_with_override_text_color(
                    Pos2::new(cursor, position.y),
                    galley,
                    color,
                );
                cursor += width;
            }
            TextSegment::EmojiCell { x, y } => {
                // Legacy emoji sprite cells are drawn at 1.18x the glyph size and
                // centred on the text line, so the image and the glyphs share a
                // baseline instead of sitting on the top edge.
                let cell = font.size * 1.18;
                let top = position.y + (font.size - cell) / 2.0;
                if let Some(sheet) = emoji {
                    if let Some((texture, uv)) = sheet.cell(x, y) {
                        painter.image(
                            texture,
                            Rect::from_min_size(Pos2::new(cursor, top), Vec2::splat(cell)),
                            uv,
                            Color32::WHITE,
                        );
                    }
                }
                cursor += cell;
            }
            TextSegment::Emoticon { code, url } => {
                let mirrors = dictionary.map_or(&[][..], |dictionary| dictionary.mirrors(&code));
                if let Some(texture) =
                    request_emote_texture(painter, textures, loader, &url, mirrors)
                {
                    let size = emote_texture_size(font.size, options.emote_size, &texture, 6.0);
                    let top = position.y + (font.size - size.y) / 2.0;
                    painter.image(
                        texture.id(),
                        Rect::from_min_size(Pos2::new(cursor, top), size),
                        full_uv,
                        Color32::WHITE,
                    );
                    cursor += size.x;
                } else {
                    // Text fallback until the bounded image request completes.
                    let galley = painter.layout_no_wrap(code, font.clone(), color);
                    let width = galley.size().x;
                    for (dx, dy) in outline.iter().copied() {
                        painter.galley_with_override_text_color(
                            Pos2::new(cursor + dx, position.y + dy),
                            galley.clone(),
                            outline_color,
                        );
                    }
                    painter.galley_with_override_text_color(
                        Pos2::new(cursor, position.y),
                        galley,
                        color,
                    );
                    cursor += width;
                }
            }
        }
    }
    cursor - position.x
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl eframe::App for Overlay {
    #[cfg(windows)]
    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        native::layered::shutdown(gl);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx();
        #[cfg(windows)]
        if native::layered::has_presenter() {
            BITMAP_SC_HITS.with(|hits| *hits.borrow_mut() = Some(InteractionState::default()));
            let mut sprites =
                native::layered::sprites_enabled().then(native::layered::SpriteBatch::default);
            self.draw_overlay(ctx, &mut sprites);
            let hits = BITMAP_SC_HITS.with(|hits| hits.borrow_mut().take().unwrap());
            native::layered::schedule(ctx, hits, sprites.unwrap_or_default());
            return;
        }
        self.draw_overlay(
            ctx,
            #[cfg(windows)]
            &mut None,
        );
    }
}

impl Overlay {
    fn draw_overlay(
        &mut self,
        ctx: &egui::Context,
        #[cfg(windows)] sprites: &mut Option<native::layered::SpriteBatch>,
    ) {
        // Opt-in renderer evidence contains only this overlay's RGBA pixels,
        // never a desktop capture. Refuse to replace any existing file.
        for event in ctx.input(|input| input.events.clone()) {
            if let egui::Event::Screenshot { image, .. } = event {
                if let Some(path) = std::env::var_os("LIVE_HUB_OVERLAY_DIAG_SCREENSHOT") {
                    use image::ImageEncoder;
                    let result = (|| -> std::io::Result<()> {
                        let file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(path)?;
                        let bytes: Vec<u8> = image
                            .pixels
                            .iter()
                            .flat_map(|color| color.to_array())
                            .collect();
                        image::codecs::png::PngEncoder::new(file)
                            .write_image(
                                &bytes,
                                image.size[0] as u32,
                                image.size[1] as u32,
                                image::ExtendedColorType::Rgba8,
                            )
                            .map_err(std::io::Error::other)
                    })();
                    diag_log(if result.is_ok() {
                        "renderer screenshot saved"
                    } else {
                        "renderer screenshot not saved"
                    });
                }
            }
        }
        // A terminal receiver error is shown once, then the overlay exits instead
        // of spinning on a platform whose transport cannot work.
        if let Some(notice) = fatal_notice(&self.fatal) {
            #[cfg(windows)]
            native::layered::set_content_hidden(false);
            self.paint_fatal(ctx, &notice);
            ctx.request_repaint_after(Duration::from_millis(100));
            if fatal_expired(notice.since.elapsed()) {
                self.cancellation.cancel();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        if self.cancellation.is_cancelled() {
            static CLOSE_LOGGED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !CLOSE_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                diag_log("app: cancellation observed; sending Close");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        self.apply_hotkeys(ctx);
        let face = self.options.font_face;
        self.poll_settings();
        if face != self.options.font_face {
            crate::gui::theme::install_overlay_fonts(ctx, self.options.font_face);
            self.metrics = SchedulerMetrics::default();
        }
        #[cfg(windows)]
        native::layered::set_content_hidden(self.user_hidden);
        if self.last_stats_log.elapsed() >= Duration::from_secs(30) {
            self.last_stats_log = Instant::now();
            overlay_log(
                crate::diag::Level::Info,
                &format!(
                    "danmaku stats: received={} admitted={} dropped={} queue_dropped={} active={} sc_cards={} live_events={} merged={} hidden={}",
                    self.stats_received,
                    self.stats_admitted,
                    self.stats_dropped,
                    self.receiver.dropped_count(),
                    self.scheduler.active().len(),
                    self.super_chats.cards().len(),
                    self.stats_live_events,
                    self.stats_merged,
                    self.stats_hidden
                ),
            );
            if self.stats_received == 0
                && self.status_at.elapsed().as_secs_f32() >= STATUS_VISIBLE_SECS
            {
                self.status = "暂未收到新弹幕".into();
                self.status_at = Instant::now();
            }
        }
        let real_now = self.start.elapsed().as_secs_f64();
        let now = match self.diag_freeze_ms {
            Some(freeze) if real_now * 1000.0 >= freeze => freeze / 1000.0,
            _ => real_now,
        };
        let pixels_per_point = ctx.pixels_per_point();
        let rect = ctx.content_rect();
        self.drain_sc_interaction(pixels_per_point);
        self.drain_events(now);
        if self.image_textures.begin_frame() {
            self.reflow_pending = true;
        }
        if self.defer_collapsed_viewport(rect, dpi_scale(pixels_per_point), real_now) {
            self.discard_sc_input();
            clear_sc_hits();
            ctx.request_repaint_after(Duration::from_millis(16));
            return;
        }
        let band = self
            .event_band_rect(rect)
            .map(|band| (band.top() - rect.top(), band.bottom() - rect.top()));
        if band != self.event_band {
            self.event_band = band;
            // An event strip appearing over an active lane needs a refit too.
            if let Some((top, bottom)) = band
                && self
                    .scheduler
                    .active()
                    .iter()
                    .any(|row| row.y < bottom && row.y + row.height > top)
            {
                self.reflow_pending = true;
            }
        }
        self.update_metrics(rect, pixels_per_point, now);
        // Legacy ToggleOverlay hides every overlay layer (the connection keeps
        // running); the shortcut hint is part of the overlay and hides too.
        if self.user_hidden {
            clear_sc_hits();
            self.sc_cards.clear();
            self.sc_bodies.clear();
            self.sc_obstacle = None;
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let mut painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("live-hub-chat-overlay"),
        ));
        if !self.options.solid_text {
            painter.set_opacity(f32::from(self.options.opacity_percent) / 100.0);
        }
        #[cfg(windows)]
        if let Some(batch) = sprites.as_mut() {
            batch.set_canvas(rect, self.metrics.height, pixels_per_point, self.start);
        }
        self.paint_danmaku(
            &painter,
            rect,
            now,
            #[cfg(windows)]
            sprites,
        );
        self.paint_super_chats(&painter, rect, pixels_per_point, now);
        // Legacy draw order: danmaku, paid cards, live events, transient status.
        self.paint_live_events(&painter, rect);
        self.paint_status(&painter, rect, pixels_per_point);
        if !self.diag_capture_requested
            && std::env::var_os("LIVE_HUB_OVERLAY_DIAG_SCREENSHOT").is_some()
            && now >= 4.0
        {
            self.diag_capture_requested = true;
            #[cfg(windows)]
            let captured = native::layered::request_capture();
            #[cfg(not(windows))]
            let captured = false;
            if !captured {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
        }
        if std::env::var_os("LIVE_HUB_OVERLAY_DIAG_LOG").is_some() && (now.fract() < 0.05) {
            diag_log(&format!(
                "render frame: t={now:.2} pending={} active={} cards={} canvas={}x{}",
                self.pending.len(),
                self.scheduler.active().len(),
                self.super_chats.len(),
                rect.width(),
                rect.height()
            ));
        }
        let idle = self.scheduler.active().is_empty()
            && self.super_chats.len() == 0
            && self.live_events.is_empty()
            && self.pending.is_empty();
        #[cfg(windows)]
        let idle = idle || sprites.is_some();
        ctx.request_repaint_after(Duration::from_millis(if idle { 100 } else { 33 }));
    }
}

/// Paint a laid-out galley with a black outline/shadow, then the text itself.
/// Reusing one galley keeps the outline cheap even with hundreds of danmaku.
fn paint_galley_with_outline(
    painter: &egui::Painter,
    position: Pos2,
    galley: Arc<egui::Galley>,
    text_color: Color32,
    outline: f32,
) {
    if galley.is_empty() {
        return;
    }
    let outline_color = Color32::from_black_alpha(230);
    for (dx, dy) in [
        (-1.0_f32, 0.0_f32),
        (1.0, 0.0),
        (0.0, -1.0),
        (0.0, 1.0),
        (1.0, 1.0),
    ] {
        painter.galley_with_override_text_color(
            position + Vec2::new(dx * outline, dy * outline),
            galley.clone(),
            outline_color,
        );
    }
    painter.galley_with_override_text_color(position, galley, text_color);
}

#[cfg(windows)]
mod native;
#[cfg(windows)]
pub(crate) use native::window_cloaked;

#[cfg(test)]
mod tests;
