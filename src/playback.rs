//! Playback planning is pure; spawning is restricted to the launch entry point.
//!
//! Relayed FLV starts a loopback child and waits for its single 'READY <port>'
//! stdout line before the player is spawned. Explicit Bili direct/HLS can opt out.
//! The relay acknowledges its own process-handle watch before launch succeeds,
//! so closing the launcher does not remove player-lifetime supervision.
use crate::auth::CookieVault;
use crate::core::{
    BufferMode, Enhancement, Platform, PlaybackPreferences, Player, ResolvedStream, Settings,
    Target,
};
use crate::platforms;
use crate::room_state::{RoomObservation, RoomState};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};
use url::Url;

#[path = "potplayer_reload.rs"]
pub mod potplayer_reload;
mod title_lookup;

/// Upper bound for the relay's one-line READY handshake.
const RELAY_READY_TIMEOUT: Duration = Duration::from_secs(10);
/// Relay stdout is a single protocol line; anything else is not our protocol.
const RELAY_READY_BYTES: u64 = 4096;
const RELAY_READY_LINES: usize = 16;
const POTPLAYER_STYLE_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the supervisor checks whether the player or relay already exited.
const SUPERVISE_POLL: Duration = Duration::from_millis(100);
/// The original launcher's mpv helpers: dynamic window title (resolution, fps,
/// codec, bitrate) and the refresh / jump-to-live keys, loaded explicitly.
const TITLE_SCRIPT_RELATIVE: &str = "assets/lua/live-title.lua";
const RESYNC_SCRIPT_RELATIVE: &str = "assets/lua/live-resync.lua";
/// Per-session hint files live in the temp root; bound the directory name so a
/// stale entry is harmless. mpv receives UTF-8 paths as distinct options.
const TITLE_HINT_DIR: &str = "live-hub-rust-title";
pub(crate) const RELAY_MPV_SESSION: &str = "LIVE_HUB_MPV_SESSION";
const TITLE_HINT_MAX_CHARS: usize = 512;
/// Prune abandoned hint directories once they reach this age.
const TITLE_HINT_STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// Direct streams and relays that have stopped delivering media need room status.
const ROOM_STATE_POLL: Duration = Duration::from_secs(10);
/// Failed room checks back off instead of hammering a rate-limited platform.
const ROOM_STATE_MAX_BACKOFF: Duration = Duration::from_secs(60);
/// How often the room watcher re-checks its stop flag while sleeping.
const ROOM_STATE_STOP_CHECK: Duration = Duration::from_millis(250);
// Independent overlay processes read the final, PID-bound detachment state.
// Retain the hint files briefly after publishing the terminal UI event.
const DETACHED_HINT_GRACE: Duration = Duration::from_secs(2);

pub struct PlaybackPlan {
    pub player: Player,
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
}

/// The GUI-facing launch contract: exactly 'title' and 'player_pid'.
#[derive(Debug, Serialize)]
pub struct LaunchOutcome {
    pub title: String,
    pub player_pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackEvent {
    CheckingPlayer,
    PotPlayerStyleFallback,
    Resolving,
    RoomObserved {
        state: crate::room_state::RoomState,
        title: Option<String>,
        note: String,
    },
    WaitingForLive {
        note: String,
    },
    WaitingRelay,
    StartingPlayer,
    RegisteringPlayer,
    PlayerStarted {
        title: String,
        player_pid: u32,
    },
    Detached {
        player_pid: u32,
    },
    PlayerTitle {
        title: String,
    },
    Playing {
        title: String,
        player_pid: u32,
    },
    RelayStatistics {
        telemetry: RelayTelemetry,
    },
    HealthSample {
        player_pid: u32,
        sample: Option<crate::playback_health::Reading>,
    },
    RelayExited {
        exit_code: Option<i32>,
    },
    Ended {
        exit_code: Option<i32>,
    },
    Stopped,
}

pub type PlaybackObserver = Arc<dyn Fn(PlaybackEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoEdge {
    pub connection: u64,
    pub attempt: u64,
    pub epoch: u64,
    pub pts_ms: u32,
}

/// Counters for one player connection, distinct from process-wide totals
/// that also include short-lived player probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayStreamProgress {
    pub connection: u64,
    pub attempt: u64,
    pub tags: u64,
    pub bytes: u64,
}

/// A bounded, public-safe view of relay counters. Never carries the private
/// loopback URL, its session token, platform headers or upstream media URL.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayTelemetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_progress: Option<RelayStreamProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_edge: Option<VideoEdge>,
    pub active_streams: usize,
    pub total_streams: u64,
    pub reconnects: u64,
    pub failures: u64,
    pub consecutive_failures: u64,
    pub stable_segments: u64,
    pub forwarded_bytes: u64,
    pub forwarded_tags: u64,
    pub budget_exhaustions: u64,
    pub state: String,
    pub waiting_state: Option<String>,
    /// FLV onMetaData video bitrate reported by the relay. The legacy launcher
    /// probed the same metadata before launch; the relay already owns that tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_bitrate_kbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_description: Option<String>,
    // ---- Read-only synchronization diagnostics (see docs/relay-playback.md) ----
    // These are populated from the bounded relay counters and are safe to show in
    // the session page: they carry no media URL, query, Cookie or room id.
    /// In-response media clock discontinuities that were rebased.
    #[serde(default)]
    pub timeline_jumps: u64,
    /// Media clock generations (epoch transitions, including reconnect resets).
    #[serde(default)]
    pub timeline_epochs: u64,
    /// Tags dropped because they belonged to an older media clock generation.
    #[serde(default)]
    pub timeline_discarded_tags: u64,
    /// Current common affine clock correction in milliseconds (output - input).
    #[serde(default)]
    pub clock_shift_ms: i64,
    /// Latest forwarded video-minus-audio delta in the input clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub av_delta_in_ms: Option<i64>,
    /// Latest forwarded video-minus-audio delta in the output clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub av_delta_out_ms: Option<i64>,
    /// The 32-bit FLV output clock was exhausted; the session must be reopened.
    #[serde(default)]
    pub timeline_exhausted: bool,
    /// Media URL policy rejections (CDN/redirect policy) in this relay process.
    #[serde(default)]
    pub policy_rejections: u64,
    /// Redacted rule/stage/host/status of the most recent policy rejection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_policy_reject: Option<crate::relay::PolicyRejectDiagnostics>,
}

impl RelayTelemetry {
    fn selected(
        statistics: &crate::relay::RelayStatistics,
    ) -> Option<&crate::relay::RelayConnectionStatistics> {
        use crate::relay::RelayConnectionState as State;
        statistics
            .connections
            .iter()
            .filter(|connection| {
                matches!(
                    connection.state,
                    State::Streaming | State::Waiting | State::Connecting | State::Retrying
                )
            })
            .max_by_key(|connection| match connection.state {
                State::Streaming => 4,
                State::Waiting => 3,
                State::Retrying => 2,
                _ => 1,
            })
            .or_else(|| {
                statistics
                    .connections
                    .iter()
                    .max_by_key(|connection| connection.id)
            })
    }

    pub fn from_statistics(statistics: &crate::relay::RelayStatistics) -> Self {
        use crate::relay::RelayConnectionState as State;
        let selected = Self::selected(statistics);
        let video_edge = selected
            .filter(|c| {
                statistics.active_streams == 1
                    && c.state == State::Streaming
                    && !c.timeline_exhausted
                    && c.flow.video_age_ms.is_some_and(|ms| ms <= 700)
                    && c.flow.write_age_ms.is_some_and(|ms| ms <= 700)
                    && c.flow.writing_ms.is_none_or(|ms| ms < 250)
            })
            .and_then(|c| {
                Some(VideoEdge {
                    connection: c.id,
                    attempt: c.upstream_attempts,
                    epoch: c.flow.video_epoch,
                    pts_ms: c.flow.video_pts_ms?,
                })
            });
        let state = selected
            .map(|connection| match connection.state {
                State::Connecting => "connecting",
                State::Streaming => "streaming",
                State::Retrying => "retrying",
                State::Waiting => "waiting",
                State::Ended => "ended",
                State::Exhausted => "exhausted",
                State::PolicyRejected => "policy_rejected",
                State::PlayerDisconnected => "player_disconnected",
                State::WriteFailed => "write_failed",
            })
            .unwrap_or("idle")
            .to_owned();
        let waiting_state = selected
            .and_then(|connection| connection.waiting_state.as_deref())
            .filter(|state| matches!(*state, "offline" | "replay_unavailable" | "verification"))
            .map(str::to_owned);
        Self {
            stream_progress: selected
                .filter(|c| c.state == State::Streaming && statistics.active_streams == 1)
                .map(|c| RelayStreamProgress {
                    connection: c.id,
                    attempt: c.upstream_attempts,
                    tags: c.forwarded_tags,
                    bytes: c.forwarded_bytes,
                }),
            video_edge,
            active_streams: statistics.active_streams,
            total_streams: statistics.total_streams,
            reconnects: statistics.reconnects,
            failures: statistics.failures,
            // The counter describes the same stream as state. Failed probes
            // remain in the cumulative total, including after disconnection.
            consecutive_failures: selected.map_or(0, |connection| connection.consecutive_failures),
            stable_segments: statistics.stable_segments,
            forwarded_bytes: statistics.forwarded_bytes,
            forwarded_tags: statistics.forwarded_tags,
            budget_exhaustions: statistics.budget_exhaustions,
            state,
            waiting_state,
            stream_bitrate_kbps: statistics
                .stream_info
                .as_ref()
                .map(|info| info.video_kbps)
                .filter(|kbps| *kbps > 0),
            stream_description: statistics.stream_info.as_ref().and_then(|info| {
                let mut fields = Vec::new();
                if info.width > 0 && info.height > 0 {
                    fields.push(format!("{}x{}", info.width, info.height));
                }
                if info.fps.is_finite() && info.fps > 0.0 {
                    fields.push(format!("{}fps", info.fps.round() as u32));
                }
                if let Some(codec) = info.codec.as_deref() {
                    fields.push(codec.to_owned());
                }
                if info.video_kbps > 0 {
                    fields.push(format!("{}kbps", info.video_kbps));
                }
                (!fields.is_empty()).then(|| fields.join(" · "))
            }),
            timeline_jumps: statistics.timeline_jumps,
            timeline_epochs: statistics.timeline_epochs,
            timeline_discarded_tags: statistics.timeline_discarded_tags,
            clock_shift_ms: selected.map_or(0, |connection| connection.clock_shift_ms),
            av_delta_in_ms: selected.and_then(|connection| connection.av_delta_in_ms),
            av_delta_out_ms: selected.and_then(|connection| connection.av_delta_out_ms),
            timeline_exhausted: selected.is_some_and(|connection| connection.timeline_exhausted),
            policy_rejections: statistics.policy_rejections,
            last_policy_reject: statistics
                .last_policy_reject
                .clone()
                .or_else(|| selected.and_then(|connection| connection.last_policy_reject.clone())),
        }
    }
}

#[derive(Default)]
struct ControlState {
    startup: crate::startup::Trace,
    metrics: Mutex<crate::player_metrics::PlayerMetrics>,
    trail: Mutex<crate::playback_trace::Trail>,
    cli_history_root: Option<PathBuf>,
    // Starting -> Running or Cancelled. Cancellation cannot cross the atomic
    // transition to Running and accidentally stop an already playing session.
    lifecycle: AtomicU8,
    stop: AtomicBool,
}

#[derive(Clone, Default)]
pub struct PlaybackControl(Arc<ControlState>);

impl PlaybackControl {
    /// The CLI returns before media is ready. Only its existing per-player
    /// helper may commit history. Desktop sessions own their own history.
    pub fn for_cli(root: PathBuf) -> Self {
        Self(Arc::new(ControlState {
            cli_history_root: Some(root),
            ..Default::default()
        }))
    }

    /// Private session path for the matching overlay child. Never include it
    /// in the public launch result or logs.
    pub fn mpv_state_path(&self) -> Option<PathBuf> {
        self.0
            .metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state_file
            .clone()
    }

    pub(crate) fn jump_live(&self, pid: u32) -> Result<()> {
        ensure!(self.is_running() && !self.is_stop_requested(), "本场已结束");
        let path = self.mpv_state_path().context("当前播放器不支持追到直播")?;
        let sample = crate::player_metrics::activity(Player::Mpv, Some(&path), pid)
            .context("播放器正在准备，请稍后再试")?;
        ensure!(
            sample.mode == crate::playback_health::Mode::Running && sample.generation > 0,
            "请先恢复正常播放，再追到直播"
        );
        let mut request = path.as_os_str().to_os_string();
        request.push(".jump");
        write_hint(
            Path::new(&request),
            &format!(
                "v1 {} {} {}\n",
                jiff::Timestamp::now().as_second(),
                pid,
                sample.generation
            ),
        )?;
        Ok(())
    }

    pub(crate) fn player_metrics(&self, pid: u32, force: bool, player: Player) -> String {
        self.0
            .metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .summary(pid, force, player)
    }

    pub fn cancel_start(&self) -> bool {
        self.0
            .lifecycle
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
    /// Only controls processes owned by this launch; no PID lookup/kill is used.
    pub fn stop(&self) {
        self.0.stop.store(true, Ordering::Release);
    }
    pub fn is_start_cancelled(&self) -> bool {
        self.0.lifecycle.load(Ordering::Acquire) == 2
    }
    pub fn is_stop_requested(&self) -> bool {
        self.0.stop.load(Ordering::Acquire)
    }
    #[cfg(feature = "gui")]
    pub(crate) fn record_incident(&self, dir: &Path, message: &str) -> bool {
        let now = Instant::now();
        let before = self
            .0
            .trail
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .before(now);
        // A fresh correlation ID is unrelated to any playback credential.
        let id = uuid::Uuid::new_v4().simple().to_string();
        let line = format!("incident={id} {message} {before}");
        let saved = crate::diag::append(dir, "avsync", crate::diag::Level::Info, &line);
        if saved {
            self.0
                .trail
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .enable_followup(now, id);
        }
        saved
    }

    pub fn is_running(&self) -> bool {
        self.0.lifecycle.load(Ordering::Acquire) == 1
    }
    pub fn has_finished(&self) -> bool {
        self.0.lifecycle.load(Ordering::Acquire) == 3
    }
    fn check_start(&self) -> Result<()> {
        if self.is_start_cancelled() || self.is_stop_requested() {
            return Err(LaunchCancelled.into());
        }
        Ok(())
    }
    fn commit_running(&self) -> Result<()> {
        self.check_start()?;
        self.0
            .lifecycle
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| anyhow::anyhow!(LaunchCancelled))?;
        Ok(())
    }
    /// Complete the owned launch only after every player/relay handle has been
    /// reaped. Custom SessionLauncher implementations use this same handshake
    /// before publishing Stopped/Ended, so resync never guesses from a PID.
    pub fn finish(&self) {
        if !self.is_start_cancelled() {
            self.0.lifecycle.store(3, Ordering::Release);
        }
    }
}

#[derive(Debug)]
pub struct LaunchCancelled;
impl std::fmt::Display for LaunchCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("已取消本次启动")
    }
}
impl std::error::Error for LaunchCancelled {}

fn notify(observer: &PlaybackObserver, event: PlaybackEvent) {
    // A UI callback must not unwind across child ownership and leak processes.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| observer(event)));
}

static RESOLVERS_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
const MAX_RESOLVERS_IN_FLIGHT: usize = 8;
struct ResolverPermit;
impl Drop for ResolverPermit {
    fn drop(&mut self) {
        RESOLVERS_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Cancellation returns promptly even when a blocking platform request is still
/// finishing its bounded timeout. A global permit caps those abandoned workers.
fn cancellable_request<T, F>(control: &PlaybackControl, work: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    loop {
        control.check_start()?;
        let count = RESOLVERS_IN_FLIGHT.load(Ordering::Acquire);
        if count < MAX_RESOLVERS_IN_FLIGHT
            && RESOLVERS_IN_FLIGHT
                .compare_exchange(count, count + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    let permit = ResolverPermit;
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("playback-platform-request".into())
        .spawn(move || {
            let _permit = permit;
            let _ = sender.send(work());
        })
        .context("无法启动平台解析线程")?;
    loop {
        control.check_start()?;
        match receiver.recv_timeout(Duration::from_millis(25)) {
            Ok(result) => {
                control.check_start()?;
                return result;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("平台解析线程异常结束"),
        }
    }
}

fn cancellable_delay(control: &PlaybackControl, duration: Duration) -> Result<()> {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        control.check_start()?;
        thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(25)),
        );
    }
    control.check_start()
}

/// One bounded recovery attempt for a Douyin room that asks for human
/// verification. A captcha page is a business result, not a transport failure,
/// so the platform adapter cannot resolve it alone: the launcher may refresh the
/// app's own dedicated session cookie once and retry the current room exactly
/// once. A failed/cancelled refresh never loops and never starts a second player.
fn resolve_with_recovery<T>(
    platform: Platform,
    first: impl FnOnce() -> Result<T>,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
    refresh: impl FnOnce() -> Result<bool>,
    retry: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let error = match first() {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    if platform != Platform::Douyin || !platforms::is_verification_required(&error) {
        return Err(error);
    }
    if cancelled() {
        return Err(LaunchCancelled.into());
    }
    crate::diag::log(
        "playback",
        crate::diag::Level::Warn,
        "douyin resolution reported a verification requirement; attempting one silent refresh",
    );
    match refresh() {
        Ok(true) => {
            if cancelled() {
                return Err(LaunchCancelled.into());
            }
            match retry() {
                Ok(value) => Ok(value),
                Err(retry_error) if platforms::is_verification_required(&retry_error) => Err(
                    retry_error.context("静默刷新后抖音仍要求网页验证：请在「账号与登录」页完成「抖音网页验证」后重新播放当前房间"),
                ),
                Err(retry_error) => Err(retry_error),
            }
        }
        Ok(false) => Err(error.context(
            "抖音要求网页验证，自动静默刷新未成功（可能处于冷却、未找到可用浏览器或已被取消）：请在「账号与登录」页完成「抖音网页验证」后重新播放当前房间",
        )),
        Err(refresh_error) => {
            crate::diag::log(
                "playback",
                crate::diag::Level::Warn,
                &format!("douyin silent refresh failed: {refresh_error:#}"),
            );
            Err(error.context(
                "抖音要求网页验证，自动刷新未成功：请在「账号与登录」页完成「抖音网页验证」后重新播放当前房间",
            ))
        }
    }
}

type StreamLookup =
    Arc<dyn Fn() -> Result<(ResolvedStream, crate::platforms::StreamHints)> + Send + Sync>;
type RoomLookup = Arc<dyn Fn() -> Result<crate::room_state::RoomObservation> + Send + Sync>;

fn resolve_until_ready(
    control: &PlaybackControl,
    observer: &PlaybackObserver,
    wait_for_live: bool,
    resolve: StreamLookup,
    room: RoomLookup,
    retry: Duration,
) -> Result<(ResolvedStream, crate::platforms::StreamHints)> {
    loop {
        notify(observer, PlaybackEvent::Resolving);
        let worker = resolve.clone();
        match cancellable_request(control, move || worker()) {
            Ok(result) => return Ok(result),
            Err(error) if error.downcast_ref::<LaunchCancelled>().is_some() => return Err(error),
            Err(error)
                if wait_for_live
                    && error.downcast_ref::<platforms::AdapterError>()
                        == Some(&platforms::AdapterError::ReplayUnavailable) =>
            {
                let worker = room.clone();
                let observation = cancellable_request(control, move || worker())?;
                notify(
                    observer,
                    PlaybackEvent::RoomObserved {
                        state: observation.state,
                        title: observation.title.clone(),
                        note: observation.note.clone(),
                    },
                );
                if observation.state != crate::room_state::RoomState::Replay {
                    return Err(error).context("未确认可用重播流，未按下播处理");
                }
                notify(
                    observer,
                    PlaybackEvent::WaitingForLive {
                        note: "房间处于重播，暂未取得媒体；等待直播恢复，可随时取消".into(),
                    },
                );
                cancellable_delay(control, retry)?;
            }
            Err(error)
                if wait_for_live
                    && error.downcast_ref::<platforms::AdapterError>()
                        == Some(&platforms::AdapterError::Offline) =>
            {
                let worker = room.clone();
                let observation = cancellable_request(control, move || worker())?;
                notify(
                    observer,
                    PlaybackEvent::RoomObserved {
                        state: observation.state,
                        title: observation.title.clone(),
                        note: observation.note.clone(),
                    },
                );
                match observation.state {
                    crate::room_state::RoomState::Offline => {
                        notify(
                            observer,
                            PlaybackEvent::WaitingForLive {
                                note: "房间尚未开播，等待重开；可随时取消".into(),
                            },
                        );
                        cancellable_delay(control, retry)?;
                    }
                    crate::room_state::RoomState::Replay => {
                        return Err(error).context("房间正在重播，尚未取得可播放的重播流");
                    }
                    crate::room_state::RoomState::Unknown => {
                        return Err(error).context("尚不能确认房间状态，未按下播等待处理");
                    }
                    crate::room_state::RoomState::Live => {
                        return Err(error).context("平台显示直播中，但本次取流未成功，请重试");
                    }
                }
            }
            Err(error)
                if matches!(
                    error.downcast_ref::<platforms::AdapterError>(),
                    None | Some(
                        platforms::AdapterError::InvalidResponse(_)
                            | platforms::AdapterError::Transport
                    )
                ) =>
            {
                // Some platforms report only "no media" from their playback
                // endpoint. Only the independent official room status may turn
                // this into an offline notice; keep unknown and live failures.
                let worker = room.clone();
                let checked = cancellable_request(control, move || worker());
                match checked {
                    Ok(observation) if observation.state == RoomState::Offline => {
                        notify(
                            observer,
                            PlaybackEvent::RoomObserved {
                                state: observation.state,
                                title: observation.title,
                                note: observation.note,
                            },
                        );
                        if !wait_for_live {
                            return Err(platforms::AdapterError::Offline.into());
                        }
                        notify(
                            observer,
                            PlaybackEvent::WaitingForLive {
                                note: "平台已确认下播，等待重新开播；可随时取消".into(),
                            },
                        );
                        cancellable_delay(control, retry)?;
                    }
                    Ok(observation) if observation.state == RoomState::Replay => {
                        return Err(error).context("平台显示重播，暂未取得可播放媒体");
                    }
                    Err(cancelled) if cancelled.downcast_ref::<LaunchCancelled>().is_some() => {
                        return Err(cancelled);
                    }
                    _ => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn command(program: &Path) -> Command {
    let mut result = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        result.creation_flags(0x08000000); // CREATE_NO_WINDOW for subprocess console tools.
    }
    result
}

pub fn find_player(player: Player, settings: &Settings) -> Result<PathBuf> {
    let explicit = match player {
        Player::Mpv => &settings.mpv,
        Player::PotPlayer => &settings.potplayer,
    };
    if let Some(path) = explicit {
        ensure!(path.is_file(), "播放器路径不存在，请在设置中重新指定");
        return Ok(path.clone());
    }
    let names: &[&str] = match player {
        Player::Mpv => &["mpv.exe", "mpv"],
        Player::PotPlayer => &["PotPlayerMini64.exe", "PotPlayerMini.exe"],
    };
    let executable_dir = std::env::current_exe()?
        .parent()
        .context("missing executable directory")?
        .to_path_buf();
    for directory in [
        executable_dir.clone(),
        executable_dir.join("bin"),
        executable_dir.join("bin/mpv"),
    ] {
        for name in names {
            let path = directory.join(name);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&paths) {
            if !directory.is_absolute() {
                continue;
            }
            for name in names {
                let path = directory.join(name);
                if path.is_file() {
                    return Ok(path);
                }
            }
        }
    }
    bail!("尚未设置播放器，请在设置中填写 mpv 或 PotPlayer 程序路径")
}

pub fn plan(player: Player, executable: PathBuf, stream: &ResolvedStream) -> Result<PlaybackPlan> {
    plan_with_preferences(player, executable, stream, &PlaybackPreferences::default())
}

fn selects_stats(arg: &str) -> bool {
    let (name, value) = arg.split_once('=').unwrap_or((arg, ""));
    match name {
        "--load-stats-overlay" | "--no-load-stats-overlay" => true,
        "--script" | "--scripts" | "--scripts-append" | "--scripts-add" => {
            value.split(';').any(|path| {
                path.rsplit(['/', '\\'])
                    .next()
                    .is_some_and(|part| part.eq_ignore_ascii_case("stats.lua"))
            })
        }
        _ => false,
    }
}

pub fn plan_with_preferences(
    player: Player,
    executable: PathBuf,
    stream: &ResolvedStream,
    preferences: &PlaybackPreferences,
) -> Result<PlaybackPlan> {
    preferences.validate()?;
    let url = Url::parse(&stream.url).context("invalid media URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "媒体地址必须是 HTTP/HTTPS"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "媒体地址不能包含登录信息"
    );
    let title: String = stream
        .title
        .chars()
        .filter(|c| !c.is_control())
        .take(512)
        .collect();
    let mut args: Vec<OsString> = Vec::new();
    match player {
        Player::Mpv => {
            args.extend(
                [
                    "--force-window=immediate",
                    "--keep-open=yes",
                    "--keep-open-pause=no",
                    "--ytdl=no",
                    "--hwdec=auto-safe",
                    // Compatibility profile from jubo-live v1.0.3–v1.1.2 (the
                    // versions the user reports as sync-stable): they did NOT
                    // force --video-sync or --framedrop. mpv already defaults to
                    // video-sync=audio; the extra --framedrop=vo added in v1.1.3
                    // is the only launch difference before the cumulative drift
                    // reports, so do not force it here. Advanced users can still
                    // add it through mpv extra args if their machine needs it.
                    //
                    // This smooths audio-delay measurements; it does not repair
                    // an incorrect device clock or establish long-playback sync.
                    // A biased WASAPI delay can still make audio lead video
                    // while mpv's internal avsync remains close to zero.
                    "--autosync=30",
                    "--cache=yes",
                    "--network-timeout=15",
                    "--stream-lavf-o=reconnect=1,reconnect_streamed=1,reconnect_delay_max=5",
                ]
                .iter()
                .map(OsString::from),
            );
            if preferences.custom_mpv_style {
                let directory = style_resources()?.join("mpv");
                ensure!(
                    directory.join("mpv.conf").is_file(),
                    "缺少 mpv 定制资源，请重新解压完整软件包"
                );
                args.push(format!("--config-dir={}", directory.display()).into());
            }
            match preferences.buffer_mode {
                BufferMode::LowLatency | BufferMode::FollowLive => args.extend(
                    ["--cache-secs=3", "--demuxer-readahead-secs=2"]
                        .iter()
                        .map(OsString::from),
                ),
                BufferMode::Stable => args.extend(
                    ["--cache-secs=15", "--demuxer-readahead-secs=10"]
                        .iter()
                        .map(OsString::from),
                ),
            }
            if preferences.economical_render {
                // Opt-in scaling tradeoff for several simultaneous windows.
                // Keep the normal hardware fallback, clocks and user overrides.
                args.extend(
                    [
                        "--vo=gpu-next,gpu",
                        "--scale=bilinear",
                        "--dscale=bilinear",
                        "--cscale=bilinear",
                        "--correct-downscaling=no",
                        "--deband=no",
                        "--interpolation=no",
                    ]
                    .iter()
                    .map(OsString::from),
                );
            } else {
                match preferences.enhancement {
                    Enhancement::Off => (),
                    Enhancement::Light => args.push("--scale-antiring=0.7".into()),
                    Enhancement::High => args.extend(
                        ["--vo=gpu-next,gpu", "--profile=high-quality"]
                            .iter()
                            .map(OsString::from),
                    ),
                }
            }
            #[cfg(windows)]
            crate::mpv_audio::append_defaults(&mut args, &preferences.mpv_extra_args);
            args.push(format!("--title={title}").into());
            args.push(format!("--force-media-title={title}").into());
            for (name, value) in &stream.headers {
                ensure!(
                    !name.contains(['\r', '\n', ':']) && !value.contains(['\r', '\n']),
                    "非法媒体请求头"
                );
                if name.eq_ignore_ascii_case("user-agent") {
                    args.push(format!("--user-agent={value}").into());
                } else if name.eq_ignore_ascii_case("referer") {
                    args.push(format!("--referrer={value}").into());
                } else {
                    // mpv string-list options use doubled backslashes and escaped commas.
                    let header = format!("{name}: {value}")
                        .replace('\\', "\\\\")
                        .replace(',', "\\,");
                    args.push(format!("--http-header-fields-append={header}").into());
                }
            }
            preferences.validate()?;
            // Keep explicit stats choices (including an external stats.lua) intact.
            if !preferences
                .mpv_extra_args
                .iter()
                .any(|arg| selects_stats(arg))
                && let Some(stats) = style_resources()
                    .ok()
                    .map(|base| base.join("mpv/scripts/stats.lua"))
                    .filter(|p| p.is_file())
            {
                args.push("--load-stats-overlay=no".into());
                args.push(
                    format!(
                        "--script={}",
                        stats.display().to_string().replace('\\', "/")
                    )
                    .into(),
                );
            }
            args.extend(preferences.mpv_extra_args.iter().map(OsString::from));
            args.push("--".into());
            args.push(stream.url.clone().into());
        }
        Player::PotPlayer => {
            args.push("/new".into());
            args.push(stream.url.clone().into());
            if !preferences
                .potplayer_extra_args
                .iter()
                .any(|arg| arg.to_ascii_lowercase().starts_with("/title="))
            {
                args.push(format!("/title={title}").into());
            }
            // PotPlayer does not infer the site origin from a bare CDN URL.
            // Relays clear headers. Never forward arbitrary headers or cookies.
            if stream.headers.iter().any(|(key, value)| {
                key.eq_ignore_ascii_case("referer") && value == "https://live.bilibili.com/"
            }) && !preferences.potplayer_extra_args.iter().any(|arg| {
                arg.split_once('=')
                    .is_some_and(|(key, _)| key.eq_ignore_ascii_case("/referer"))
            }) {
                args.push("/referer=https://live.bilibili.com/".into());
            }
            args.extend(preferences.potplayer_extra_args.iter().map(OsString::from));
        }
    }
    Ok(PlaybackPlan {
        player,
        executable,
        arguments: args,
    })
}

fn style_resources() -> Result<PathBuf> {
    let launcher = std::env::current_exe()?;
    Ok(launcher
        .parent()
        .context("无法定位播放器资源")?
        .join("assets/player-styles"))
}

fn prepare_styled_potplayer(player: &Path, control: &PlaybackControl) -> Result<PathBuf> {
    control.check_start()?;
    let package = style_resources()?;
    let script = package.join("Prepare-PotPlayer.ps1");
    ensure!(
        script.is_file(),
        "缺少 Fluent Glass 外观资源，请重新解压软件包"
    );
    let shell = PathBuf::from(std::env::var_os("SystemRoot").context("需要 Windows 版 PotPlayer")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut child = command(&shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(script)
        .arg("-Player")
        .arg(player)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("无法准备 PotPlayer 定制外观")?;
    let deadline = Instant::now() + POTPLAYER_STYLE_TIMEOUT;
    let completion: Result<()> = (|| {
        loop {
            control.check_start()?;
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            ensure!(Instant::now() < deadline, "Fluent Glass 准备超时");
            thread::sleep(SUPERVISE_POLL);
        }
    })();
    if let Err(error) = completion {
        terminate(&mut child);
        return Err(error);
    }
    let output = child.wait_with_output()?;
    ensure!(output.status.success(), "Fluent Glass 准备失败");
    let runtime = PathBuf::from(String::from_utf8(output.stdout)?.trim());
    ensure!(
        runtime.is_absolute() && runtime.is_file(),
        "定制 PotPlayer 未生成"
    );
    Ok(runtime)
}

fn select_potplayer_style(
    executable: PathBuf,
    control: &PlaybackControl,
    observer: &PlaybackObserver,
    prepare: impl FnOnce(&Path, &PlaybackControl) -> Result<PathBuf>,
) -> Result<PathBuf> {
    control.check_start()?;
    let prepared = prepare(&executable, control);
    control.check_start()?;
    match prepared {
        Ok(runtime) => Ok(runtime),
        Err(_) => {
            notify(observer, PlaybackEvent::PotPlayerStyleFallback);
            Ok(executable)
        }
    }
}

// Preparing a local, optional skin does not depend on room resolution.
// Cancellation of either stage must still leave no player or helper behind.
struct PendingStyle {
    worker: PlaybackControl,
    result: mpsc::Receiver<Result<PathBuf>>,
    join: Option<thread::JoinHandle<()>>,
}

impl PendingStyle {
    fn start(
        executable: &Path,
        prepare: impl FnOnce(&Path, &PlaybackControl) -> Result<PathBuf> + Send + 'static,
    ) -> Option<Self> {
        let (tx, result) = mpsc::sync_channel(1);
        let worker = PlaybackControl::default();
        let worker_control = worker.clone();
        let path = executable.to_owned();
        let join = thread::Builder::new()
            .name("pot-appearance".into())
            .spawn(move || {
                let _ = tx.send(prepare(&path, &worker_control));
            })
            .ok()?;
        Some(Self {
            worker,
            result,
            join: Some(join),
        })
    }

    fn finish(&self, control: &PlaybackControl) -> Result<PathBuf> {
        loop {
            control.check_start()?;
            match self.result.recv_timeout(Duration::from_millis(25)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => bail!("PotPlayer 外观准备提前结束"),
            }
        }
    }
}
impl Drop for PendingStyle {
    fn drop(&mut self) {
        self.worker.cancel_start();
        if let Some(worker) = self.join.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Default)]
struct FirstLookup {
    style: Option<PendingStyle>,
    #[cfg(windows)]
    audio: Option<crate::mpv_audio::EarlyProbe>,
}

impl FirstLookup {
    fn take(pending: &Mutex<Self>) -> Self {
        std::mem::take(&mut *pending.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

pub fn spawn_plan(plan: &PlaybackPlan) -> Result<Child> {
    spawn_plan_checked(plan, || Ok(()))
}

fn spawn_plan_checked(plan: &PlaybackPlan, check_start: impl Fn() -> Result<()>) -> Result<Child> {
    spawn_prepared(
        plan,
        check_start,
        #[cfg(windows)]
        None,
    )
}

fn spawn_prepared(
    plan: &PlaybackPlan,
    check_start: impl Fn() -> Result<()>,
    #[cfg(windows)] probe: Option<crate::mpv_audio::EarlyProbe>,
) -> Result<Child> {
    check_start()?;
    let mut process = command(&plan.executable);
    if plan.player == Player::Mpv {
        process.env("JUBO_THUMBFAST_MPV", &plan.executable);
    }
    // The audio policy applies to the mpv child only; the function itself keeps
    // the player check so PotPlayer can never receive mpv output settings.
    #[cfg(windows)]
    crate::mpv_audio::configure_launch(
        plan.player,
        &plan.executable,
        &plan.arguments,
        &mut process,
        &check_start,
        probe.as_ref(),
    )?;
    #[cfg(windows)]
    if plan.player == Player::PotPlayer {
        use std::os::windows::process::CommandExt;
        for argument in &plan.arguments {
            process.raw_arg(potplayer_windows_argument(
                argument.to_str().context("PotPlayer参数编码无效")?,
            )?);
        }
    } else {
        process.args(&plan.arguments);
    }
    #[cfg(not(windows))]
    process.args(&plan.arguments);
    // A user may cancel while probing audio support or preparing arguments.
    // Check again before opening a window. The caller handles a race in spawn.
    check_start()?;
    process
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("无法启动播放器，请检查程序路径")
}

/// PotPlayer parses its raw command line rather than the usual Windows argv:
/// `/title="two words"` works, but `"/title=two words"` becomes part of the URL.
/// Quote only each option's value, exactly as the legacy launcher does. This is
/// passed directly to CreateProcess, never to a shell.
fn potplayer_windows_argument(argument: &str) -> Result<String> {
    fn quoted(value: &str) -> String {
        let mut output = String::from("\"");
        let mut slashes = 0usize;
        for character in value.chars() {
            if character == '\\' {
                slashes += 1;
                continue;
            }
            if character == '"' {
                output.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                output.push('"');
            } else {
                output.extend(std::iter::repeat_n('\\', slashes));
                output.push(character);
            }
            slashes = 0;
        }
        output.extend(std::iter::repeat_n('\\', slashes * 2));
        output.push('"');
        output
    }
    ensure!(
        !argument.chars().any(char::is_control),
        "PotPlayer参数不能含控制字符"
    );
    if argument.starts_with('/') {
        if let Some((name, value)) = argument.split_once('=') {
            ensure!(
                name.len() > 1
                    && name[1..]
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_:-".contains(&b)),
                "PotPlayer选项名无效"
            );
            Ok(format!("{name}={}", quoted(value)))
        } else {
            ensure!(
                argument[1..]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_:-".contains(&b)),
                "PotPlayer选项名无效"
            );
            Ok(argument.into())
        }
    } else {
        Ok(quoted(argument))
    }
}

/// Kills a child and blocks until it is reaped. Safe when it already exited and
/// always waits, so no process handle is left unreaped after a failed launch.
fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Builds the relay child command: target, quality and session token on the
/// command line, resolved stream and settings through the environment.
fn relay_command(
    executable: &Path,
    target: &Target,
    token: &str,
    settings: &Settings,
    initial: &ResolvedStream,
    credential_root: Option<&Path>,
) -> Result<Command> {
    let mut relay = command(executable);
    relay
        .args([
            "relay",
            &format!("{}:{}", target.platform, target.room),
            "--quality",
            &target.quality.to_string(),
            "--token",
            token,
            "--watch-player",
        ])
        .env("LIVE_HUB_INITIAL_STREAM", serde_json::to_string(initial)?)
        .env("LIVE_HUB_RELAY_SETTINGS", serde_json::to_string(settings)?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Reconnects inside the relay must resolve with the same explicit vault.
    // Only the directory path crosses the process boundary; cookie values do not.
    if let Some(root) = credential_root {
        relay.env("LIVE_HUB_CREDENTIAL_ROOT", root);
        // <data>/credentials -> <data>: relay.log and relay state must follow the
        // launcher's explicit data directory (the relay has no --data-dir arg).
        if let Some(data_root) = root.parent() {
            relay.env("LIVE_HUB_DATA_DIR", data_root);
        }
    }
    Ok(relay)
}

/// Spawns the independent relay child and waits for its explicit READY line.
///
/// Every failure path terminates and reaps the child before returning an
/// actionable error, so a failed launch never leaves a relay process behind.
#[cfg(test)]
fn await_relay_ready(child: Child, token: &str, timeout: Duration) -> Result<(Child, String)> {
    await_relay_ready_controlled(child, token, timeout, &PlaybackControl::default())
}

fn await_relay_ready_controlled(
    mut child: Child,
    token: &str,
    timeout: Duration,
    control: &PlaybackControl,
) -> Result<(Child, String)> {
    let Some(stdout) = child.stdout.take() else {
        terminate(&mut child);
        bail!("无法读取中转进程的输出");
    };
    let (sender, receiver) = mpsc::sync_channel::<std::result::Result<u16, &'static str>>(1);
    let reader_thread = thread::Builder::new()
        .name("relay-ready".into())
        .spawn(move || {
            // Bound the handshake even if a broken child streams arbitrary output.
            let mut reader = BufReader::new(stdout).take(RELAY_READY_BYTES);
            let mut line = String::new();
            for _ in 0..RELAY_READY_LINES {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        let _ = sender.send(Err(
                            "中转进程在输出就绪信息前退出，请检查端口占用或平台连接",
                        ));
                        return;
                    }
                    Ok(_) => {
                        if let Some(port) = line
                            .trim()
                            .strip_prefix("READY ")
                            .and_then(|port| port.parse::<u16>().ok())
                        {
                            let _ = sender.send(Ok(port));
                            return;
                        }
                    }
                    Err(_) => {
                        let _ = sender.send(Err("无法读取中转进程的就绪输出"));
                        return;
                    }
                }
            }
            let _ = sender.send(Err("中转进程输出了无效的就绪信息"));
        });
    if let Err(error) = reader_thread {
        terminate(&mut child);
        return Err(error).context("无法启动中转就绪读取线程");
    }
    let deadline = Instant::now() + timeout;
    let readiness = loop {
        if let Err(error) = control.check_start() {
            terminate(&mut child);
            return Err(error);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break Err(mpsc::RecvTimeoutError::Timeout);
        }
        match receiver.recv_timeout(remaining.min(Duration::from_millis(25))) {
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            value => break value,
        }
    };
    match readiness {
        Ok(Ok(port)) if port > 0 => {
            // Best effort: a relay that exits right after READY must not hand the
            // player a dead loopback address.
            if let Ok(Some(status)) = child.try_wait() {
                bail!("中转进程在就绪后立即退出（{status}），请检查端口占用或网络设置");
            }
            Ok((child, format!("http://127.0.0.1:{port}/live.flv?t={token}")))
        }
        Ok(Ok(_)) => {
            terminate(&mut child);
            bail!("中转进程报告了无效的监听端口")
        }
        Ok(Err(message)) => {
            terminate(&mut child);
            bail!("{message}")
        }
        Err(_) => {
            terminate(&mut child);
            bail!(
                "等待中转进程就绪超时（{} 秒），已终止该进程",
                timeout.as_secs()
            )
        }
    }
}

fn start_relay_controlled(
    target: &Target,
    player: Player,
    settings: &Settings,
    initial: &ResolvedStream,
    credential_root: Option<&Path>,
    control: &PlaybackControl,
    hint_session: uuid::Uuid,
) -> Result<(Child, String)> {
    control.check_start()?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let executable = std::env::current_exe().context("无法定位启动器程序")?;
    let mut relay = relay_command(
        &executable,
        target,
        &token,
        settings,
        initial,
        credential_root,
    )?;
    control.0.startup.attach(&mut relay);
    // Only the random, session-local identifier crosses this boundary.
    // The HTTP token, the player PID and media credentials remain independent.
    if player == Player::Mpv {
        relay.env(RELAY_MPV_SESSION, hint_session.simple().to_string());
    } else {
        relay.env_remove(RELAY_MPV_SESSION);
    }
    relay.env(
        "LIVE_HUB_PREFETCH",
        match player {
            Player::PotPlayer => "potplayer",
            Player::Mpv
                if follow_live(&settings.playback)
                    && matches!(target.platform, Platform::Bili | Platform::Douyu) =>
            {
                "edge"
            }
            Player::Mpv => "mpv",
        },
    );
    let child = relay.spawn().context("无法启动 Rust 中转进程")?;
    await_relay_ready_controlled(child, &token, RELAY_READY_TIMEOUT, control)
}

struct Children {
    player: Child,
    relay: Option<Child>,
}

impl Children {
    // The player can already accept local files while registration or
    // supervisor setup is pending. Stop only the original subscription.
    fn abort_start(mut self, kind: Player, control: &PlaybackControl) {
        let detached = kind == Player::Mpv
            && control
                .mpv_state_path()
                .is_some_and(|path| crate::player_metrics::mpv_detached(&path, self.player.id()));
        if !detached {
            terminate(&mut self.player);
        }
        if let Some(mut relay) = self.relay {
            terminate(&mut relay);
        }
        control.finish();
        #[cfg(not(windows))]
        if detached {
            let _ = thread::Builder::new()
                .name("detached-player-reaper".into())
                .spawn(move || {
                    let _ = self.player.wait();
                });
        }
    }
}

/// Watches the player for the whole session. When it exits the relay is killed,
/// and a relay that died on its own is reaped as soon as it is noticed.
fn supervise_controlled(
    mut player: Child,
    player_kind: Player,
    title: String,
    mut relay: Option<Child>,
    relay_url: Option<String>,
    control: PlaybackControl,
    observer: PlaybackObserver,
    room_watch_stop: Arc<AtomicBool>,
) {
    let telemetry_stop = Arc::new(AtomicBool::new(false));
    // Keep pre-incident player counters alongside the overlay's window events.
    // The two live metric slots are overwritten every second.
    let display_metrics = control.mpv_state_path();
    let mut next_display_sample = Instant::now();
    let mut next_readiness_sample = Instant::now();
    let readiness_start = next_readiness_sample;
    let mut pot_progress = crate::player_metrics::PotProgressGate::default();
    let mut playback_reported = false;
    // The desktop also records bounded direct-stream samples. They must not
    // be passed to relay-only stall detection, which needs transfer evidence.
    if relay_url.is_some()
        || (control.0.cli_history_root.is_none() && crate::diag::is_initialized())
    {
        let stop = telemetry_stop.clone();
        let observer = observer.clone();
        let player_pid = player.id();
        let path = display_metrics.clone();
        let control = control.clone();
        // Statistics HTTP has its own bounded socket timeout. Keeping it off the
        // process-owner thread means a slow response cannot delay explicit stop.
        let _ = thread::Builder::new()
            .name("relay-session-statistics".into())
            .spawn(move || {
                while !stop.load(Ordering::Acquire)
                    && control.is_running()
                    && !control.is_stop_requested()
                {
                    let requested = Instant::now();
                    let statistics = relay_url
                        .as_ref()
                        .and_then(|url| crate::relay::query_statistics(url).ok());
                    if stop.load(Ordering::Acquire) || !control.is_running() {
                        break;
                    }
                    let mut sample = None;
                    if let Some(stats) = statistics {
                        let mut telemetry = RelayTelemetry::from_statistics(&stats);
                        if requested.elapsed() > Duration::from_millis(500) {
                            telemetry.video_edge = None;
                        }
                        notify(&observer, PlaybackEvent::RelayStatistics { telemetry });
                        // Concurrent probe connections cannot identify the player's input.
                        if stats.active_streams <= 1
                            && let Some(connection) = RelayTelemetry::selected(&stats)
                            && let Some(activity) = crate::player_metrics::activity(
                                player_kind,
                                path.as_deref(),
                                player_pid,
                            )
                            && requested.elapsed() < Duration::from_secs(2)
                        {
                            sample =
                                Some(crate::playback_health::Reading::new(connection, activity));
                        }
                    }
                    if !stop.load(Ordering::Acquire) && control.is_running() {
                        let activity = if relay_url.is_some() {
                            sample.map(|r| r.player)
                        } else {
                            crate::player_metrics::activity(
                                player_kind,
                                path.as_deref(),
                                player_pid,
                            )
                        };
                        let post = control
                            .0
                            .trail
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .record(Instant::now(), activity, sample);
                        if let Some(post) = post {
                            crate::diag::log("avsync", crate::diag::Level::Info, &post);
                        }
                        if relay_url.is_some() {
                            notify(
                                &observer,
                                PlaybackEvent::HealthSample { player_pid, sample },
                            );
                        }
                    }
                    let next = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < next
                        && !stop.load(Ordering::Acquire)
                        && !control.is_stop_requested()
                    {
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            });
    }
    loop {
        let stopping = control.is_stop_requested();
        let player_status = player.try_wait();
        let player_exited = matches!(player_status, Ok(Some(_)) | Err(_));
        let due = Instant::now() >= next_readiness_sample;
        // A stop can arrive between periodic samples. Recheck media ownership
        // before terminating a window the user may now use for another file.
        let mpv = if player_kind == Player::Mpv && !player_exited && (due || stopping) {
            display_metrics
                .as_deref()
                .map(|path| crate::player_metrics::mpv_phase(path, player.id()))
        } else {
            None
        };
        if mpv == Some(crate::player_metrics::MpvPhase::Detached) {
            telemetry_stop.store(true, Ordering::Release);
            room_watch_stop.store(true, Ordering::Release);
            if let Some(mut child) = relay.take() {
                terminate(&mut child);
            }
            control.finish();
            notify(
                &observer,
                PlaybackEvent::Detached {
                    player_pid: player.id(),
                },
            );
            thread::sleep(DETACHED_HINT_GRACE);
            // Dropping the Windows child handle preserves the user's player.
            // Elsewhere reap the child when it eventually exits.
            #[cfg(not(windows))]
            {
                drop(observer);
                let _ = player.wait();
            }
            return;
        }
        if stopping {
            telemetry_stop.store(true, Ordering::Release);
            terminate(&mut player);
            if let Some(mut child) = relay.take() {
                terminate(&mut child);
            }
            control.finish();
            room_watch_stop.store(true, Ordering::Release);
            notify(&observer, PlaybackEvent::Stopped);
            return;
        }
        if !player_exited && due {
            next_readiness_sample = Instant::now()
                + if playback_reported {
                    Duration::from_secs(1)
                } else {
                    Duration::from_millis(250)
                };
        }
        if !player_exited && !playback_reported && due {
            let player_pid = player.id();
            let playing = match player_kind {
                Player::Mpv => mpv == Some(crate::player_metrics::MpvPhase::Playing),
                Player::PotPlayer => pot_progress.poll(player_pid, readiness_start),
            };
            if playing {
                playback_reported = true;
                control.0.startup.mark("playing_confirmed");
                notify(
                    &observer,
                    PlaybackEvent::Playing {
                        title: title.clone(),
                        player_pid,
                    },
                );
            }
        }
        if !player_exited
            && let Some(path) = &display_metrics
            && crate::diag::is_initialized()
            && Instant::now() >= next_display_sample
        {
            next_display_sample = Instant::now() + Duration::from_secs(10);
            if let Some(sample) = crate::player_metrics::latest_mpv_sample(path, player.id()) {
                crate::diag::log(
                    "mpv-display",
                    crate::diag::Level::Info,
                    &format!("pid={} {sample}", player.id()),
                );
            }
        }
        if let Some(child) = relay.as_mut() {
            let relay_status = child.try_wait();
            if matches!(relay_status, Ok(Some(_)) | Err(_)) {
                telemetry_stop.store(true, Ordering::Release);
                let exit_code = relay_status.ok().flatten().and_then(|status| status.code());
                notify(&observer, PlaybackEvent::RelayExited { exit_code });
                relay = None; // try_wait already reaped this child.
            }
        }
        if player_exited {
            telemetry_stop.store(true, Ordering::Release);
            if let Some(mut child) = relay.take() {
                terminate(&mut child);
            }
            control.finish();
            room_watch_stop.store(true, Ordering::Release);
            notify(
                &observer,
                PlaybackEvent::Ended {
                    exit_code: player_status
                        .ok()
                        .flatten()
                        .and_then(|status| status.code()),
                },
            );
            return;
        }
        thread::sleep(SUPERVISE_POLL);
    }
}

/// Resolves the plan and starts the player, cleaning up the relay on every
/// failure and supervising both children afterwards.
#[cfg(test)]
fn launch_resolved<F, B>(
    target: &Target,
    player: Player,
    executable: PathBuf,
    resolved: &ResolvedStream,
    start_relay: F,
    bind_player: B,
) -> Result<LaunchOutcome>
where
    F: FnOnce(&ResolvedStream) -> Result<(Child, String)>,
    B: FnOnce(&str, u32) -> Result<()> + Send + 'static,
{
    let direct_compatibility = PlaybackPreferences {
        relay_bili: false,
        // The launch-orchestration tests spawn this test binary as a synthetic
        // player, so they must not run the real mpv audio preflight. An explicit
        // null output keeps the output-policy path inactive while the rest of
        // the mpv plan (and the relay/supervisor behaviour) is still exercised.
        mpv_extra_args: vec!["--ao=null".to_owned()],
        ..Default::default()
    };
    launch_resolved_controlled(
        target,
        player,
        executable,
        #[cfg(windows)]
        None,
        resolved,
        None,
        None,
        &crate::platforms::StreamHints::default(),
        |initial, _| start_relay(initial),
        bind_player,
        &direct_compatibility,
        &PlaybackControl::default(),
        Arc::new(|_| {}),
    )
}

pub fn uses_relay(
    target: &Target,
    stream: &ResolvedStream,
    preferences: &PlaybackPreferences,
) -> bool {
    if target.platform != Platform::Bili {
        return true;
    }
    preferences.relay_bili
        && !Url::parse(&stream.url)
            .is_ok_and(|url| url.path().to_ascii_lowercase().contains(".m3u8"))
}

// ---- mpv title / OSD hints ------------------------------------------------
//
// live-title.lua reads these UTF-8 text files through mpv script-opts, exactly
// like the legacy launcher: base (window title), media (bottom control bar),
// bitrate, room state, relay state and the autoreplay OSD wording. File names
// mirror the original runtime directory; the directory itself is session-scoped
// under the temp root so a finished session can never leak its OFFLINE/UNKNOWN
// hint into the next one.

/// The two title texts the legacy launcher handed to live-title.lua.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitleHintTexts {
    /// "主播 - 直播间标题": mpv window title base.
    pub base: String,
    /// 直播间标题 only: bottom control bar plus date/time.
    pub media: String,
}

/// Split a resolved stream title into the original base/media hints.
///
/// Bilibili/Huya/Douyu resolve "anchor - room title" (or just one part); the room
/// title is everything after the first separator. Douyin resolves the room title
/// alone, so both hints carry that text. The authoritative 直播间标题 replaces the
/// media hint as soon as a room observation is available.
pub fn title_hint_texts(platform: Platform, title: &str) -> TitleHintTexts {
    let base = sanitize_title_text(title);
    let base = if base.is_empty() {
        "直播".to_owned()
    } else {
        base
    };
    let media = match platform {
        Platform::Douyin => base.clone(),
        _ => match base.split_once(" - ") {
            Some((_, room)) if !room.trim().is_empty() => sanitize_title_text(room),
            _ => base.clone(),
        },
    };
    TitleHintTexts { base, media }
}

/// Text the original launcher wrote into session-<id>.state.txt; live-title.lua
/// turns it into the title suffix and the OSD notice.
pub fn room_state_hint_text(platform: Platform, state: RoomState) -> String {
    match state {
        RoomState::Live => "LIVE".to_owned(),
        RoomState::Offline => "OFFLINE".to_owned(),
        RoomState::Replay => match platform {
            Platform::Bili => "LOOP".to_owned(),
            Platform::Douyu => "RECORDING".to_owned(),
            _ => "REPLAY".to_owned(),
        },
        // A fresh UNKNOWN must overwrite a stale LIVE; the timestamp proves it is new.
        RoomState::Unknown => format!("UNKNOWN|{}", utc_ticks()),
    }
}

fn utc_ticks() -> i64 {
    // .NET DateTime.UtcNow.Ticks: 100 ns units since 0001-01-01.
    const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;
    UNIX_EPOCH_TICKS + (jiff::Timestamp::now().as_nanosecond() / 100) as i64
}

/// Turns the relay's cumulative forwarded-byte counter into a smoothed kbps
/// value for platforms whose stream metadata carries no bitrate.
///
/// The legacy launcher wrote Douyu's nominal multirates[].bit; when that value is
/// unavailable this measured fallback follows live-title.lua's own smoothing
/// (100 kbps rounding and a 500 kbps hysteresis step) so the title does not
/// flicker at rounding boundaries.
#[derive(Debug, Default)]
pub struct BitrateEstimator {
    last_bytes: Option<u64>,
    smoothed: Option<f64>,
    shown: Option<u32>,
}

impl BitrateEstimator {
    /// Shorter windows are dominated by scheduling noise.
    const MIN_WINDOW: Duration = Duration::from_millis(1200);
    const SMOOTHING: f64 = 0.35;
    const STEP_KBPS: u32 = 500;

    /// Feed one cumulative counter sample. Returns a new publishable value only
    /// when it moved by at least one display step.
    pub fn observe(&mut self, forwarded_bytes: u64, elapsed: Duration) -> Option<u32> {
        let Some(previous) = self.last_bytes.replace(forwarded_bytes) else {
            return None;
        };
        if forwarded_bytes < previous {
            self.smoothed = None;
            self.shown = None;
            return None;
        }
        if elapsed < Self::MIN_WINDOW || forwarded_bytes == previous {
            return None;
        }
        let bytes = (forwarded_bytes - previous) as f64;
        let kbps = bytes * 8.0 / 1000.0 / elapsed.as_secs_f64();
        let smoothed = match self.smoothed {
            Some(previous) => previous + (kbps - previous) * Self::SMOOTHING,
            None => kbps,
        };
        self.smoothed = Some(smoothed);
        let rounded = ((smoothed / 100.0).round() * 100.0).clamp(0.0, u32::MAX as f64) as u32;
        match self.shown {
            Some(shown) if rounded.abs_diff(shown) < Self::STEP_KBPS => None,
            _ => {
                self.shown = Some(rounded);
                Some(rounded)
            }
        }
    }
}

/// Files live-title.lua reads for one playback session.
pub struct HintPaths {
    pub directory: PathBuf,
    pub base: PathBuf,
    pub media: PathBuf,
    pub bitrate: PathBuf,
    pub state: PathBuf,
    pub relay: Option<PathBuf>,
}

impl HintPaths {
    fn state_file(root: &Path, session: uuid::Uuid) -> PathBuf {
        let name = session.simple().to_string();
        root.join(&name).join(format!("session-{name}.state.txt"))
    }

    pub(crate) fn relay_mpv_state(value: &str) -> Option<PathBuf> {
        let session = uuid::Uuid::parse_str(value).ok()?;
        if session.simple().to_string() != value {
            return None;
        }
        Some(Self::state_file(
            &std::env::temp_dir().join(TITLE_HINT_DIR),
            session,
        ))
    }

    fn for_session(
        root: &Path,
        session: uuid::Uuid,
        platform: Platform,
        room: &str,
        relay: bool,
    ) -> Self {
        let state = Self::state_file(root, session);
        let session = session.simple().to_string();
        let directory = root.join(&session);
        let platform = platform_slug(platform);
        let room = hint_file_component(room);
        Self {
            base: directory.join(format!("{platform}-{room}.anchor.txt")),
            media: directory.join(format!("session-{session}.media-title.txt")),
            bitrate: directory.join(format!("{platform}-{room}.bitrate.txt")),
            state,
            relay: relay.then(|| directory.join(format!("session-{session}.relay.txt"))),
            directory,
        }
    }
}

/// Inputs for SessionHints::prepare.
pub struct HintSpec<'a> {
    pub platform: Platform,
    pub room: &'a str,
    /// Full title: 主播 - 直播间标题 when both parts are known.
    pub base: &'a str,
    /// 直播间标题 for the bottom control bar.
    pub media: &'a str,
    /// True when the player reads from the loopback relay.
    pub relay: bool,
    /// Whether this relayed session actually waits for the next broadcast.
    pub wait_for_live: bool,
    /// Nominal bitrate from the platform response (Douyu multirates).
    pub bitrate_kbps: Option<u32>,
    /// Room observation collected while resolving: authoritative media title
    /// and initial room state.
    pub room_observation: Option<&'a RoomObservation>,
}

impl<'a> HintSpec<'a> {
    pub fn new(platform: Platform, room: &'a str, base: &'a str, media: &'a str) -> Self {
        Self {
            platform,
            room,
            base,
            media,
            relay: false,
            wait_for_live: true,
            bitrate_kbps: None,
            room_observation: None,
        }
    }
}

#[derive(Default)]
struct BitrateHint {
    published: Option<u32>,
    estimator: BitrateEstimator,
    sample: Option<(u64, u64, Instant)>,
}

impl BitrateHint {
    fn measure(&mut self, progress: RelayStreamProgress, at: Instant) -> Option<u32> {
        let current = (progress.connection, progress.attempt, at);
        let elapsed = self
            .sample
            .replace(current)
            .filter(|(id, attempt, _)| (*id, *attempt) == (current.0, current.1))
            .map(|(_, _, previous)| at.saturating_duration_since(previous))
            .filter(|gap| *gap <= Duration::from_secs(6));
        if elapsed.is_none() {
            // A new connection or a gap cannot be compared to the previous
            // byte counter. The first sample establishes the new baseline.
            self.estimator = BitrateEstimator::default();
        }
        let _ = self
            .estimator
            .observe(progress.bytes, elapsed.unwrap_or_default());
        self.estimator.shown.filter(|rate| *rate > 0)
    }
}

struct HintState {
    paths: HintPaths,
    lease: Option<fs::File>,
    platform: Platform,
    media: Mutex<String>,
    state: Mutex<String>,
    wait_for_live: bool,
    /// Progress, not the mere existence of a stream, suppresses redundant room probes.
    last_media: Mutex<Option<(u64, u64, Instant)>>,
    last_relay_hint: Mutex<Option<&'static str>>,
    nominal_bitrate: Option<u32>,
    bitrate: Mutex<BitrateHint>,
}

impl Drop for HintState {
    fn drop(&mut self) {
        drop(self.lease.take());
        let _ = fs::remove_dir_all(&self.paths.directory);
    }
}

/// One playback session's mpv hint files, shared by the launch path, the
/// supervisor/relay observer and the Bilibili room watcher.
///
/// Dropping the last clone removes the session directory. A crashed launcher can
/// leave at most one directory, which the next launch prunes after 24 hours.
#[derive(Clone)]
pub struct SessionHints(Arc<HintState>);

impl SessionHints {
    /// Prepare hint files under the per-user temp root.
    pub fn prepare(spec: HintSpec<'_>) -> Option<Self> {
        let root = std::env::temp_dir().join(TITLE_HINT_DIR);
        Self::prepare_in(&root, spec)
    }

    /// Prepare hint files in an explicit root (contract tests and diagnostics).
    pub fn prepare_in(root: &Path, spec: HintSpec<'_>) -> Option<Self> {
        Self::prepare_session(root, uuid::Uuid::new_v4(), spec)
    }

    fn prepare_session(root: &Path, id: uuid::Uuid, spec: HintSpec<'_>) -> Option<Self> {
        prune_stale_hint_directories(root, TITLE_HINT_STALE_AFTER);
        let paths = HintPaths::for_session(root, id, spec.platform, spec.room, spec.relay);
        fs::create_dir_all(&paths.directory).ok()?;
        let lease = hint_lease(&paths.directory).ok()?;
        let fallback = title_hint_texts(spec.platform, spec.base);
        let authoritative = spec
            .room_observation
            .and_then(|observation| observation.title.as_deref())
            .map(sanitize_title_text)
            .filter(|title| !title.is_empty());
        let media = authoritative
            .clone()
            .unwrap_or_else(|| sanitize_title_text(spec.media));
        let media = if media.is_empty() {
            fallback.media
        } else {
            media
        };
        let base_title = if fallback.base.is_empty() {
            media.clone()
        } else {
            fallback.base
        };
        let initial_state = room_state_hint_text(
            spec.platform,
            spec.room_observation
                .map_or(RoomState::Unknown, |observation| observation.state),
        );
        let initial_bitrate = spec.bitrate_kbps.filter(|kbps| *kbps > 0);
        let _ = write_hint(&paths.base, &base_title);
        let _ = write_hint(&paths.media, &media);
        if let Some(kbps) = initial_bitrate {
            let _ = write_hint(&paths.bitrate, &kbps.to_string());
        }
        let _ = write_hint(&paths.state, &initial_state);
        if let Some(relay) = paths.relay.as_deref() {
            let _ = write_hint(relay, "");
        }
        Some(Self(Arc::new(HintState {
            paths,
            lease: Some(lease),
            platform: spec.platform,
            media: Mutex::new(media),
            state: Mutex::new(initial_state),
            wait_for_live: spec.wait_for_live,
            last_media: Mutex::new(None),
            last_relay_hint: Mutex::new(None),
            nominal_bitrate: initial_bitrate,
            bitrate: Mutex::new(BitrateHint {
                published: initial_bitrate,
                ..Default::default()
            }),
        })))
    }

    pub fn paths(&self) -> &HintPaths {
        &self.0.paths
    }

    /// mpv script-opts for the packaged Lua helpers.
    pub fn script_opts(&self, title_script: &Path, resync: Option<&Path>) -> Vec<OsString> {
        let mut arguments = Vec::new();
        let (Some(script), Some(base), Some(media), Some(state)) = (
            mpv_option_path(title_script),
            mpv_option_path(&self.0.paths.base),
            mpv_option_path(&self.0.paths.media),
            mpv_option_path(&self.0.paths.state),
        ) else {
            return arguments;
        };
        arguments.push(format!("--script={script}").into());
        arguments.push(format!("--script-opts-append=live_title_base_file={base}").into());
        arguments.push(format!("--script-opts-append=live_title_media_file={media}").into());
        arguments.push(format!("--script-opts-append=live_title_state_file={state}").into());
        if self.0.wait_for_live {
            arguments.push("--script-opts-append=live_resync_wait_for_live=yes".into());
        }
        if let Some(relay) = self.0.paths.relay.as_deref().and_then(mpv_option_path) {
            arguments.push(format!("--script-opts-append=live_title_relay_file={relay}").into());
            if self.0.wait_for_live {
                arguments.push("--script-opts-append=live_title_autoreplay=yes".into());
            }
            if let Some(bitrate) = mpv_option_path(&self.0.paths.bitrate) {
                arguments
                    .push(format!("--script-opts-append=live_title_bitrate_file={bitrate}").into());
            }
        }
        if let Some(resync) = resync.and_then(mpv_option_path) {
            arguments.push(format!("--script={resync}").into());
        }
        arguments
    }

    /// Inserts the hint options before the -- separator so they stay options.
    pub fn apply_to(&self, plan: &mut PlaybackPlan, title_script: &Path, resync: Option<&Path>) {
        let mut arguments = self.script_opts(title_script, resync);
        if arguments.is_empty() {
            return;
        }
        let position = plan
            .arguments
            .iter()
            .position(|argument| argument == "--")
            .unwrap_or(plan.arguments.len());
        if resync.and_then(mpv_option_path).is_some()
            && !plan.arguments[..position].iter().any(|argument| {
                argument.to_str().is_some_and(|arg| {
                    matches!(arg, "--idle" | "--no-idle") || arg.starts_with("--idle=")
                })
            })
        {
            // Keep the controlled player alive even if its first source fails
            // before the Lua script can see file-loaded.
            arguments.push("--idle=yes".into());
            arguments.push("--script-opts-append=live_resync_startup_idle=yes".into());
        }
        plan.arguments.splice(position..position, arguments);
    }

    /// Feed a playback event into the relay/bitrate/state hint files.
    pub fn observe(&self, event: &PlaybackEvent) {
        self.observe_at(event, Instant::now());
    }

    /// Deterministic entry point used by the contract tests.
    pub fn observe_at(&self, event: &PlaybackEvent, at: Instant) {
        match event {
            PlaybackEvent::RelayStatistics { telemetry } => self.observe_relay(telemetry, at),
            PlaybackEvent::RelayExited { .. } => self.relay_unavailable(),
            PlaybackEvent::RoomObserved { state, title, .. } => {
                self.write_state(&room_state_hint_text(self.0.platform, *state));
                if let Some(title) = title {
                    let title = sanitize_title_text(title);
                    if !title.is_empty() {
                        self.write_media(&title);
                    }
                }
            }
            _ => {}
        }
    }

    /// Write the authoritative room state / title learned by a room observation.
    pub fn observe_room(&self, observation: &RoomObservation) {
        self.write_state(&room_state_hint_text(self.0.platform, observation.state));
        // Completed connections remain in relay statistics. A newer official
        // room check must be able to clear their old offline/replay banner.
        if self.0.wait_for_live && matches!(observation.state, RoomState::Live | RoomState::Replay)
        {
            let mut previous = self
                .0
                .last_relay_hint
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if matches!(*previous, Some("OFFLINE"))
                || (observation.state == RoomState::Live
                    && previous.is_some_and(|s| s.starts_with("REPLAY-UNAVAILABLE")))
            {
                self.write_relay("RECONNECTING", &mut previous);
            }
        }
        if let Some(title) = observation.title.as_deref() {
            let title = sanitize_title_text(title);
            if !title.is_empty() {
                self.write_media(&title);
            }
        }
    }

    fn observe_relay(&self, telemetry: &RelayTelemetry, at: Instant) {
        if self.0.paths.relay.is_none() {
            return;
        }
        {
            // A completed connection can retain an old wait reason. For a
            // retry-enabled session only an active waiter owns that reason.
            let waiting = telemetry.state == "waiting" || !self.0.wait_for_live;
            let next = if waiting || telemetry.waiting_state.is_none() {
                relay_hint(telemetry).unwrap_or("RECONNECTING")
            } else {
                "RECONNECTING"
            };
            let mut previous = self
                .0
                .last_relay_hint
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.write_relay(next, &mut previous);
            if waiting {
                match telemetry.waiting_state.as_deref() {
                    Some("offline") => {
                        self.write_state(&room_state_hint_text(self.0.platform, RoomState::Offline))
                    }
                    Some("replay_unavailable") => {
                        self.write_state(&room_state_hint_text(self.0.platform, RoomState::Replay))
                    }
                    _ => {}
                }
            }
        }
        // A probe can start and finish between samples. Only the selected
        // connection's counters describe its progress. Fall back to the old
        // aggregate representation for telemetry without a stream snapshot.
        let stream = telemetry.stream_progress.unwrap_or(RelayStreamProgress {
            connection: telemetry.total_streams,
            attempt: telemetry.reconnects,
            tags: telemetry.forwarded_tags,
            bytes: telemetry.forwarded_bytes,
        });
        let progress =
            if telemetry.state == "streaming" && telemetry.active_streams == 1 && stream.tags > 0 {
                let mut last = self.0.last_media.lock().unwrap_or_else(|e| e.into_inner());
                let advances =
                    last.is_none_or(|(id, tags, _)| id != stream.connection || stream.tags > tags);
                if advances {
                    *last = Some((stream.connection, stream.tags, at));
                }
                advances
            } else {
                false
            };
        // Sample the already mapped video PTS on the existing telemetry
        // cadence. A simultaneous probe cannot identify the playing stream.
        let mut edge = self.0.paths.state.as_os_str().to_os_string();
        edge.push(".edge");
        if let Some(v) = telemetry.video_edge.filter(|_| progress) {
            let _ = write_hint(
                Path::new(&edge),
                &format!(
                    "v1 {} {} {} {} {}\n",
                    jiff::Timestamp::now().as_millisecond(),
                    v.connection,
                    v.attempt,
                    v.epoch,
                    v.pts_ms
                ),
            );
        } else {
            let _ = fs::remove_file(edge);
        }
        if progress {
            let resumed = {
                self.0
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .as_str()
                    == "OFFLINE"
            };
            if resumed {
                self.write_state(&room_state_hint_text(self.0.platform, RoomState::Live));
            }
        }
        if telemetry.active_streams > 1 {
            // Skip the ambiguous sample. The next unambiguous measurement
            // must still match the same connection, attempt and time window.
            return;
        }
        let mut bitrate = self.0.bitrate.lock().unwrap_or_else(|e| e.into_inner());
        if telemetry.state != "streaming" {
            bitrate.sample = None;
            return;
        }
        // Exact metadata wins, then the platform's nominal bitrate. Measured
        // values can be revised without displacing either authoritative value.
        let declared = telemetry
            .stream_bitrate_kbps
            .filter(|kbps| *kbps > 0)
            .or(self.0.nominal_bitrate);
        let desired = if declared.is_some() || !bitrate_hint_platform(self.0.platform) {
            bitrate.sample = None;
            declared
        } else {
            bitrate.measure(stream, at)
        };
        if desired != bitrate.published {
            let text = desired.map(|kbps| kbps.to_string()).unwrap_or_default();
            if write_hint(&self.0.paths.bitrate, &text).is_ok() {
                bitrate.published = desired;
            }
        }
    }

    fn relay_has_recent_media(&self, now: Instant) -> bool {
        self.0
            .last_media
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|(_, _, at)| now.saturating_duration_since(at) < ROOM_STATE_POLL)
    }

    fn finish_room_poll(&self, started: Instant, observation: &RoomObservation) {
        // Only serialize publication, never a platform request. A live media
        // sample arriving during a slow check takes precedence over its reply.
        let last = self.0.last_media.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|(_, _, at)| at < started) {
            self.observe_room(observation);
        }
    }

    fn write_media(&self, text: &str) {
        let mut current = self
            .0
            .media
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *current == text {
            return;
        }
        if write_hint(&self.0.paths.media, text).is_ok() {
            *current = text.to_owned();
        }
    }

    fn write_state(&self, text: &str) {
        let mut current = self
            .0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *current == text {
            return;
        }
        if write_hint(&self.0.paths.state, text).is_ok() {
            *current = text.to_owned();
        }
    }

    fn write_relay(&self, text: &'static str, previous: &mut Option<&'static str>) {
        if *previous != Some(text)
            && let Some(path) = self.0.paths.relay.as_deref()
            && write_hint(path, text).is_ok()
        {
            *previous = Some(text);
        }
    }

    fn relay_unavailable(&self) {
        let mut edge = self.0.paths.state.as_os_str().to_os_string();
        edge.push(".edge");
        let _ = fs::remove_file(edge);
        let mut previous = self
            .0
            .last_relay_hint
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.0.wait_for_live || *previous != Some("OFFLINE") {
            self.write_relay("RECONNECTING", &mut previous);
        }
    }
}

/// Platforms whose stream metadata carries no bitrate for mpv; the legacy
/// launcher wrote hint files for these (Huya uses demux-bitrate instead).
fn bitrate_hint_platform(platform: Platform) -> bool {
    matches!(platform, Platform::Douyu | Platform::Douyin)
}

fn platform_slug(platform: Platform) -> &'static str {
    match platform {
        Platform::Bili => "bili",
        Platform::Huya => "huya",
        Platform::Douyu => "douyu",
        Platform::Douyin => "douyin",
    }
}

/// The original file names embed the room; keep the component filesystem-safe.
fn hint_file_component(value: &str) -> String {
    let mut component: String = value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(64)
        .collect();
    if component.is_empty() {
        component.push_str("room");
    }
    component
}

/// Remove session directories left behind by a crashed launcher.
pub fn prune_stale_hint_directories(root: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let stale = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > max_age);
        if stale {
            if let Ok(file) = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(entry.path().join("active.lock"))
                && fs2::FileExt::try_lock_exclusive(&file).is_err()
            {
                continue;
            }
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn hint_lease(directory: &Path) -> Result<fs::File> {
    let lease = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("active.lock"))?;
    fs2::FileExt::lock_shared(&lease)?;
    Ok(lease)
}

/// One watcher per monitored player. A healthy relay already supplies telemetry;
/// room checks resume when that relay stops forwarding or when playing directly.
struct RoomWatch {
    target: Target,
    vault: Option<CookieVault>,
    yt_dlp: Option<PathBuf>,
    monitor: bool,
}

#[derive(Serialize, Deserialize)]
struct DirectRefresh {
    target: Target,
    yt_dlp: Option<PathBuf>,
    vault: Option<PathBuf>,
}

/// Passed through a private pipe, never in arguments or on disk.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CliHistory {
    root: PathBuf,
    target: Target,
    title: String,
}

impl CliHistory {
    fn record(self) {
        // A removed temporary data directory should not be recreated by a
        // helper. Do not persist invalid targets or write a raw title to logs.
        if !self.root.is_absolute() || !self.root.is_dir() || self.target.validate().is_err() {
            return;
        }
        if crate::core::Store::open(self.root.clone())
            .and_then(|mut store| store.record_play(self.title, self.target))
            .is_err()
        {
            crate::diag::append(
                &self.root.join("logs"),
                "playback",
                crate::diag::Level::Warn,
                "播放已确认，保存观看历史失败",
            );
        }
    }
}

fn observe_cli_mpv(pending: &mut Option<CliHistory>, path: &Path, player_pid: u32) {
    if pending.is_some() {
        match crate::player_metrics::mpv_phase(path, player_pid) {
            crate::player_metrics::MpvPhase::Playing => {
                if let Some(history) = pending.take() {
                    history.record();
                }
            }
            crate::player_metrics::MpvPhase::Detached => *pending = None,
            crate::player_metrics::MpvPhase::Waiting => {}
        }
    }
}

#[derive(Serialize, Deserialize)]
struct HintFollower {
    target: Target,
    session: String,
    owner_pid: u32,
    player_pid: u32,
    relay: Option<String>,
    monitor: bool,
    #[serde(default)]
    nominal_bitrate: Option<u32>,
    #[serde(default = "default_wait_for_live")]
    wait_for_live: bool,
    vault: Option<PathBuf>,
    #[serde(default)]
    history: Option<CliHistory>,
}

fn default_wait_for_live() -> bool {
    true
}

fn track_presentation(path: &Path, pid: u32, trace: crate::startup::Trace) {
    let mut marker = path.as_os_str().to_os_string();
    marker.push(".startup");
    while !trace.expired() && path.exists() {
        if let Ok(file) = fs::File::open(&marker) {
            let mut line = String::new();
            if file.take(128).read_to_string(&mut line).is_ok() && line.ends_with('\n') {
                let mut words = line.split_whitespace();
                if words.next() == Some("v1")
                    && words.next().and_then(|s| s.parse().ok()) == Some(pid)
                {
                    let mut values = words.map(str::parse::<u64>);
                    if let (Some(Ok(loaded)), Some(Ok(playing)), Some(Ok(shown)), None) =
                        (values.next(), values.next(), values.next(), values.next())
                        && loaded <= playing
                        && playing <= shown
                        && shown < 46_000
                    {
                        trace.measure("mpv_loaded_since_script", loaded);
                        trace.measure("mpv_playing_since_script", playing);
                        trace.measure("mpv_presentation", shown);
                    }
                }
                return;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
}

impl HintFollower {
    fn follow(self) -> Result<()> {
        let timing = crate::startup::Trace::inherit();
        self.target.validate()?;
        let mut history = self.history.filter(|h| h.target == self.target);
        let player = crate::relay::WatchedProcess::open(self.player_pid)?;
        // The launcher writes all hints while it is alive. Wait on its exact
        // process handle before taking over, including after a CLI play returns.
        let owner = crate::relay::WatchedProcess::open(self.owner_pid)?;
        let root = std::env::temp_dir().join(TITLE_HINT_DIR);
        let paths = HintPaths::for_session(
            &root,
            uuid::Uuid::parse_str(&self.session)?,
            self.target.platform,
            &self.target.room,
            self.relay.is_some(),
        );
        ensure!(paths.base.is_file(), "播放标题文件已清理");
        let lease = hint_lease(&paths.directory)?;
        // Acknowledge both handles while the launcher still holds the player.
        // A late start can therefore never attach to a reused PID.
        std::io::stdout().lock().write_all(b"READY\n")?;
        std::io::stdout().flush()?;
        if let Some(trace) = timing {
            let path = paths.state.clone();
            let pid = self.player_pid;
            let _ = thread::Builder::new()
                .name("mpv-first-frame".into())
                .spawn(move || {
                    track_presentation(&path, pid, trace);
                });
        }
        let mut next_check = Instant::now();
        while owner.is_running() && player.is_running() {
            observe_cli_mpv(&mut history, &paths.state, self.player_pid);
            // The launcher owns cleanup while it is alive.
            if Instant::now() >= next_check {
                if !paths.directory.is_dir()
                    || crate::player_metrics::mpv_detached(&paths.state, self.player_pid)
                {
                    return Ok(());
                }
                next_check = Instant::now() + Duration::from_secs(1);
            }
            thread::sleep(ROOM_STATE_STOP_CHECK);
        }
        if !player.is_running()
            || crate::player_metrics::mpv_detached(&paths.state, self.player_pid)
        {
            if player.is_running() {
                thread::sleep(DETACHED_HINT_GRACE);
            }
            drop(lease);
            let _ = fs::remove_dir_all(paths.directory);
            return Ok(());
        }
        let media = fs::read_to_string(&paths.media).unwrap_or_default();
        let state = fs::read_to_string(&paths.state).unwrap_or_default();
        let bitrate = fs::read_to_string(&paths.bitrate)
            .ok()
            .and_then(|v| v.trim().parse().ok());
        let hints = SessionHints(Arc::new(HintState {
            paths,
            lease: Some(lease),
            platform: self.target.platform,
            media: Mutex::new(media),
            state: Mutex::new(state),
            nominal_bitrate: self.nominal_bitrate,
            bitrate: Mutex::new(BitrateHint {
                published: bitrate,
                ..Default::default()
            }),
            wait_for_live: self.wait_for_live,
            last_media: Mutex::new(None),
            last_relay_hint: Mutex::new(None),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        if self.monitor {
            let vault = self.vault.map(CookieVault::open).transpose()?;
            let watch = RoomWatch {
                target: self.target,
                vault,
                yt_dlp: None,
                monitor: true,
            };
            spawn_room_state_watcher(hints.clone(), watch, stop.clone());
        }
        while player.is_running()
            && !crate::player_metrics::mpv_detached(&hints.paths().state, self.player_pid)
        {
            observe_cli_mpv(&mut history, &hints.paths().state, self.player_pid);
            if let Some(url) = &self.relay {
                let requested = Instant::now();
                match crate::relay::query_statistics(url) {
                    Ok(stats) => {
                        let mut telemetry = RelayTelemetry::from_statistics(&stats);
                        if requested.elapsed() > Duration::from_millis(500) {
                            telemetry.video_edge = None;
                        }
                        hints.observe_relay(&telemetry, Instant::now());
                    }
                    Err(_) => hints.relay_unavailable(),
                }
            }
            let next = Instant::now() + Duration::from_secs(2);
            while Instant::now() < next && player.is_running() {
                observe_cli_mpv(&mut history, &hints.paths().state, self.player_pid);
                thread::sleep(ROOM_STATE_STOP_CHECK);
            }
        }
        stop.store(true, Ordering::Release);
        if player.is_running() {
            thread::sleep(DETACHED_HINT_GRACE);
        }
        // The background room monitor can be in a bounded HTTP request as this
        // process exits. Remove the finished session even if it still holds a clone.
        let _ = fs::remove_dir_all(&hints.paths().directory);
        Ok(())
    }

    fn start(
        hints: &SessionHints,
        watch: &RoomWatch,
        player_pid: u32,
        relay: Option<String>,
        trace: &crate::startup::Trace,
        history: Option<CliHistory>,
    ) -> Result<()> {
        let name = hints
            .paths()
            .directory
            .file_name()
            .and_then(|v| v.to_str())
            .context("invalid hint directory")?;
        let request = Self {
            target: watch.target.clone(),
            session: name.to_owned(),
            owner_pid: std::process::id(),
            player_pid,
            relay,
            monitor: watch.monitor,
            nominal_bitrate: hints.0.nominal_bitrate,
            wait_for_live: hints.0.wait_for_live,
            vault: watch.vault.as_ref().map(|v| v.root().to_owned()),
            history,
        };
        let bytes = serde_json::to_vec(&request)?;
        let mut helper = command(&std::env::current_exe()?);
        trace.attach(&mut helper);
        let mut child = helper
            .arg("mpv-helper")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let registration = (|| -> Result<()> {
            child
                .stdin
                .take()
                .context("missing helper input")?
                .write_all(&bytes)?;
            let mut ready = child.stdout.take().context("missing helper output")?;
            let (tx, rx) = mpsc::channel();
            thread::Builder::new()
                .name("mpv-hint-registration".into())
                .spawn(move || {
                    let mut line = [0u8; 6];
                    let _ = tx.send(ready.read_exact(&mut line).is_ok() && line == *b"READY\n");
                })?;
            ensure!(
                rx.recv_timeout(Duration::from_secs(4)) == Ok(true),
                "mpv 标题辅助进程未就绪"
            );
            Ok(())
        })();
        if let Err(error) = registration {
            terminate(&mut child);
            return Err(error);
        }
        Ok(())
    }
}

/// The Lua refresh command receives the resolved URL over stdout. Credentials
/// stay in the selected vault and the short-lived CDN URL is never persisted.
pub fn run_mpv_helper(refresh_request: Option<&str>) -> Result<()> {
    let Some(input) = refresh_request else {
        let mut bytes = Vec::new();
        std::io::stdin().take(65537).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 65536, "mpv helper input is too large");
        return serde_json::from_slice::<HintFollower>(&bytes)?.follow();
    };
    ensure!(input.len() <= 65536, "mpv refresh request is too large");
    let request: DirectRefresh = serde_json::from_str(input)?;
    request.target.validate()?;
    ensure!(
        request.target.platform == Platform::Bili,
        "仅支持刷新 B 站直链"
    );
    let settings = Settings {
        yt_dlp: request.yt_dlp,
        // The existing player is consuming a direct Bili stream. Use the
        // same cross-format quality ranking on refresh as at launch.
        playback: PlaybackPreferences {
            relay_bili: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let resolved = if let Some(root) = request.vault {
        platforms::resolve_authenticated(&request.target, &settings, &CookieVault::open(root)?)?
    } else {
        platforms::resolve(&request.target, &settings)?
    };
    println!("{}", serde_json::to_string(&resolved.url)?);
    Ok(())
}

fn spawn_room_state_watcher(hints: SessionHints, watch: RoomWatch, stop: Arc<AtomicBool>) {
    let _ = thread::Builder::new()
        .name("playback-room-state".into())
        .spawn(move || {
            let mut interval = ROOM_STATE_POLL;
            loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let started = Instant::now();
                if hints.relay_has_recent_media(started) {
                    interval = ROOM_STATE_POLL;
                } else {
                    let observation = crate::room_state::check(&watch.target, watch.vault.as_ref())
                        .unwrap_or_else(|_| RoomObservation::unknown("房间状态暂未确认"));
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    hints.finish_room_poll(started, &observation);
                    interval = if observation.state == RoomState::Unknown {
                        (interval * 2).min(ROOM_STATE_MAX_BACKOFF)
                    } else {
                        ROOM_STATE_POLL
                    };
                }
                let deadline = Instant::now() + interval;
                while Instant::now() < deadline {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    thread::sleep(
                        ROOM_STATE_STOP_CHECK
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
            }
        });
}

fn spawn_room_title_enrichment(
    session: SessionHints,
    watch: &RoomWatch,
    known: crate::platforms::StreamHints,
    stop: Arc<AtomicBool>,
    observer: PlaybackObserver,
) {
    if known.anchor.is_some() && known.room_title.is_some() {
        return;
    }
    let initial_media = session
        .0
        .media
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let target = watch.target.clone();
    let vault = watch.vault.clone();
    let _ = thread::Builder::new()
        .name("playback-room-title".into())
        .spawn(move || {
            if stop.load(Ordering::Acquire) {
                return;
            }
            let enriched = platforms::playback_title_hints(&target, vault.as_ref());
            if stop.load(Ordering::Acquire)
                || (enriched.anchor.is_none() && enriched.room_title.is_none())
            {
                return;
            }
            // A room watcher or playback event can publish a fresher title while
            // enrichment is in flight. Keep that value and fill the window base.
            let mut current = session.0.media.lock().unwrap_or_else(|e| e.into_inner());
            if *current == initial_media
                && let Some(room) = known.room_title.or(enriched.room_title)
            {
                let room = sanitize_title_text(&room);
                if !room.is_empty() && write_hint(&session.0.paths.media, &room).is_ok() {
                    *current = room;
                }
            }
            let anchor = known.anchor.or(enriched.anchor).unwrap_or_default();
            let anchor = sanitize_title_text(&anchor);
            let base = if anchor.is_empty() || *current == anchor {
                current.clone()
            } else {
                sanitize_title_text(&format!("{anchor} - {current}"))
            };
            if !base.is_empty() && write_hint(&session.0.paths.base, &base).is_ok() {
                drop(current);
                notify(&observer, PlaybackEvent::PlayerTitle { title: base });
            }
        });
}

struct TitleScripts {
    title: PathBuf,
    resync: Option<PathBuf>,
}

/// Locates the packaged Lua helpers next to the launcher executable.
fn title_scripts() -> Option<TitleScripts> {
    let executable = std::env::current_exe().ok()?;
    let directory = executable.parent()?;
    let title = directory.join(TITLE_SCRIPT_RELATIVE);
    if !title.is_file() {
        return None;
    }
    let resync = directory.join(RESYNC_SCRIPT_RELATIVE);
    Some(TitleScripts {
        title,
        resync: resync.is_file().then_some(resync),
    })
}

/// mpv options use commas as list separators and accept forward slashes on
/// Windows; reject anything that cannot be represented unambiguously.
fn mpv_option_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if text.contains(['\n', '\r']) {
        return None;
    }
    Some(text.replace('\\', "/"))
}

fn sanitize_title_text(title: &str) -> String {
    let single: String = title
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    single.trim().chars().take(TITLE_HINT_MAX_CHARS).collect()
}

/// Atomic-ish replacement for the tiny hint files the Lua script polls.
fn write_hint(path: &Path, text: &str) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, text.as_bytes())?;
    fs::rename(&temporary, path)
}

/// The original launcher's relay hint vocabulary: ONLINE / RECONNECTING /
/// OFFLINE / REPLAY-UNAVAILABLE|reason. Only positively known states are written.
fn relay_hint(telemetry: &RelayTelemetry) -> Option<&'static str> {
    match telemetry.waiting_state.as_deref() {
        Some("offline") => return Some("OFFLINE"),
        Some("verification") => return Some("VERIFICATION"),
        Some("replay_unavailable") => return Some("REPLAY-UNAVAILABLE|重播流不可用"),
        _ => {}
    }
    match telemetry.state.as_str() {
        "streaming" => Some("ONLINE"),
        "connecting" | "retrying" | "waiting" => Some("RECONNECTING"),
        _ => None,
    }
}

/// Keeps the Lua title script's hint files current without changing the event
/// stream the launcher UI already consumes.
fn observer_with_hints(
    observer: PlaybackObserver,
    hints: Option<SessionHints>,
) -> PlaybackObserver {
    let Some(hints) = hints else {
        return observer;
    };
    Arc::new(move |event: PlaybackEvent| {
        hints.observe(&event);
        observer(event);
    })
}

fn potplayer_base_title(
    fallback: &str,
    known: &platforms::StreamHints,
    extra: &platforms::StreamHints,
) -> String {
    let clean = |part: &Option<String>| {
        part.as_deref()
            .map(sanitize_title_text)
            .filter(|v| !v.is_empty())
    };
    let anchor = clean(&known.anchor).or_else(|| clean(&extra.anchor));
    let room = clean(&known.room_title).or_else(|| clean(&extra.room_title));
    match (anchor, room) {
        (Some(a), Some(b)) if a != b => format!("{a} - {b}"),
        (Some(one), _) | (_, Some(one)) if fallback.contains(" - ") && fallback.contains(&one) => {
            fallback.to_owned()
        }
        (Some(one), _) | (_, Some(one)) => one,
        _ => fallback.to_owned(),
    }
}

fn compose_potplayer_title(base: &str, bitrate_kbps: Option<u32>) -> String {
    match bitrate_kbps.filter(|bitrate| *bitrate > 0) {
        Some(bitrate) => format!("{base}  ·  {bitrate}kbps"),
        None => base.to_owned(),
    }
}

fn follow_live(preferences: &PlaybackPreferences) -> bool {
    preferences.buffer_mode == BufferMode::FollowLive
        && !preferences.mpv_extra_args.iter().any(|arg| {
            let name = arg.split('=').next().unwrap_or("");
            matches!(
                name,
                "--speed" | "--start" | "--pause" | "--no-audio-pitch-correction"
            ) || arg == "--audio-pitch-correction=no"
        })
}

fn launch_resolved_controlled<F, B>(
    target: &Target,
    player: Player,
    executable: PathBuf,
    #[cfg(windows)] probe: Option<crate::mpv_audio::EarlyProbe>,
    resolved: &ResolvedStream,
    initial_room: Option<RoomObservation>,
    room_watch: Option<RoomWatch>,
    stream_hints: &crate::platforms::StreamHints,
    start_relay: F,
    bind_player: B,
    preferences: &PlaybackPreferences,
    control: &PlaybackControl,
    observer: PlaybackObserver,
) -> Result<LaunchOutcome>
where
    F: FnOnce(&ResolvedStream, uuid::Uuid) -> Result<(Child, String)>,
    B: FnOnce(&str, u32) -> Result<()> + Send + 'static,
{
    control.check_start()?;
    let mut relay = None;
    let hint_session = uuid::Uuid::new_v4();
    let relayed = uses_relay(target, resolved, preferences);
    let mut playable = if relayed {
        notify(&observer, PlaybackEvent::WaitingRelay);
        let (child, mut url) = start_relay(resolved, hint_session)?;
        control.0.startup.mark("relay_ready");
        if player == Player::PotPlayer {
            url.push_str("&player=potplayer");
        }
        relay = Some(child);
        ResolvedStream {
            url,
            title: resolved.title.clone(),
            headers: Default::default(),
        }
    } else {
        resolved.clone()
    };
    if player == Player::PotPlayer {
        // Playback owns the only media request. Optional title decoration uses
        // metadata the platform resolver already returned.
        playable.title = compose_potplayer_title(&playable.title, stream_hints.bitrate_kbps);
    }
    let mut plan = match control
        .check_start()
        .and_then(|_| plan_with_preferences(player, executable, &playable, preferences))
    {
        Ok(plan) => plan,
        Err(error) => {
            if let Some(mut child) = relay.take() {
                terminate(&mut child);
            }
            return Err(error);
        }
    };
    #[cfg(all(windows, feature = "gui"))]
    if player == Player::Mpv {
        crate::mpv_audio::pin_room_output(
            &mut plan.arguments,
            preferences.room_audio_device.as_deref(),
            &preferences.mpv_extra_args,
            crate::audio_route::endpoint_active,
        );
    }
    // The original launcher's Lua helpers add the dynamic window title and the
    // refresh / jump-to-live keys. They are opt-in by package layout: without the
    // packaged assets the launcher keeps the plain static title.
    let title_hints = match (plan.player, title_scripts()) {
        (Player::Mpv, Some(scripts)) => {
            // The original splits the window title (anchor - room title) from the
            // bottom bar title (room title only). Resolve hints are authoritative;
            // the resolved full title is the fallback when a lookup failed.
            let fallback = title_hint_texts(target.platform, &playable.title);
            let base = match (
                stream_hints.anchor.as_deref(),
                stream_hints.room_title.as_deref(),
            ) {
                (Some(anchor), Some(room)) => format!("{anchor} - {room}"),
                (Some(part), None) | (None, Some(part)) => part.to_owned(),
                (None, None) => fallback.base,
            };
            let media = stream_hints.room_title.clone().unwrap_or(fallback.media);
            SessionHints::prepare_session(
                &std::env::temp_dir().join(TITLE_HINT_DIR),
                hint_session,
                HintSpec {
                    platform: target.platform,
                    room: &target.room,
                    base: &base,
                    media: &media,
                    relay: relayed,
                    wait_for_live: preferences.wait_for_live,
                    bitrate_kbps: stream_hints.bitrate_kbps,
                    room_observation: initial_room.as_ref(),
                },
            )
            .map(|hints| {
                hints.apply_to(&mut plan, &scripts.title, scripts.resync.as_deref());
                if relayed && scripts.resync.is_some() {
                    let mode = if follow_live(preferences) {
                        "follow"
                    } else {
                        "manual"
                    };
                    plan.arguments.insert(
                        0,
                        format!("--script-opts-append=live_resync_edge={mode}").into(),
                    );
                }
                let metrics = scripts.title.with_file_name("session-metrics.lua");
                if let Some(path) = mpv_option_path(&metrics) {
                    plan.arguments.insert(0, format!("--script={path}").into());
                    if crate::diag::is_initialized() {
                        plan.arguments
                            .insert(0, "--script-opts-append=live_title_timing=yes".into());
                    }
                    control
                        .0
                        .metrics
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .state_file = Some(hints.paths().state.clone());
                }
                if target.platform == Platform::Bili
                    && !relayed
                    && let Some(watch) = &room_watch
                    && let Ok(binary) = std::env::current_exe()
                {
                    let refresh = DirectRefresh {
                        target: target.clone(),
                        yt_dlp: watch.yt_dlp.clone(),
                        vault: watch.vault.as_ref().map(|v| v.root().to_owned()),
                    };
                    if let (Some(binary), Ok(input)) =
                        (binary.to_str(), serde_json::to_string(&refresh))
                    {
                        let before_media = plan
                            .arguments
                            .iter()
                            .position(|arg| arg == "--")
                            .unwrap_or(plan.arguments.len());
                        plan.arguments.splice(
                            before_media..before_media,
                            [
                                format!("--script-opts-append=live_resync_binary={binary}").into(),
                                format!("--script-opts-append=live_resync_request={input}").into(),
                            ],
                        );
                    }
                }
                hints
            })
        }
        _ => None,
    };
    let observer = observer_with_hints(observer, title_hints.clone());
    notify(&observer, PlaybackEvent::StartingPlayer);
    let player_child = match spawn_prepared(
        &plan,
        || control.check_start(),
        #[cfg(windows)]
        probe,
    ) {
        Ok(child) => child,
        Err(error) => {
            if let Some(mut child) = relay.take() {
                terminate(&mut child);
            }
            return Err(error);
        }
    };
    let player_pid = player_child.id();
    control.0.startup.mark("player_spawned");
    #[cfg(windows)]
    if player == Player::Mpv
        && !plan.arguments.iter().any(|arg| {
            arg.to_str()
                .is_some_and(|s| s.starts_with("--audio-device=wasapi/"))
        })
        && let Some(hints) = &title_hints
        && let Err(error) =
            crate::audio_route::start(&player_child, &hints.paths().state, control.clone())
    {
        crate::diag::log(
            "playback",
            crate::diag::Level::Warn,
            &format!("无法监测默认音频设备：{error}"),
        );
    }
    let children = Children {
        player: player_child,
        relay,
    };
    if let Err(error) = control.check_start() {
        children.abort_start(player, control);
        return Err(error);
    }
    if children.relay.is_some() {
        notify(&observer, PlaybackEvent::RegisteringPlayer);
        let relay_url = playable.url.clone();
        if let Err(error) =
            cancellable_request(control, move || bind_player(&relay_url, player_pid))
        {
            children.abort_start(player, control);
            return Err(error).context("无法绑定播放器生命周期，已停止本次播放");
        }
    }
    let cli_history = control.0.cli_history_root.as_ref().map(|root| CliHistory {
        root: root.clone(),
        target: target.clone(),
        title: sanitize_title_text(&resolved.title)
            .chars()
            .take(256)
            .collect(),
    });
    #[cfg(windows)]
    if player == Player::PotPlayer
        && let Err(error) = potplayer_reload::start(
            &children.player,
            (preferences.pot_resume && children.relay.is_some()).then_some(playable.url.as_str()),
            &control.0.startup,
            cli_history.as_ref(),
        )
    {
        crate::diag::log(
            "playback",
            crate::diag::Level::Warn,
            &format!("PotPlayer 刷新快捷键未启动：{error}"),
        );
    }
    let title = resolved.title.clone();
    let telemetry_url = children.relay.is_some().then(|| playable.url.clone());
    if let (Some(hints), Some(watch)) = (&title_hints, &room_watch)
        && (telemetry_url.is_some() || watch.monitor || cli_history.is_some())
        && let Err(error) = HintFollower::start(
            hints,
            watch,
            player_pid,
            telemetry_url.clone(),
            &control.0.startup,
            cli_history,
        )
    {
        crate::diag::log(
            "playback",
            crate::diag::Level::Warn,
            &format!("mpv hint follower failed to start: {error}"),
        );
    }
    // The children move into a supervisor thread. The shared slot keeps them
    // recoverable if that thread cannot be created.
    let slot = Arc::new(Mutex::new(Some(children)));
    let worker = Arc::clone(&slot);
    let (start_sender, start_receiver) = mpsc::sync_channel(1);
    let supervisor_control = control.clone();
    let supervisor_observer = observer.clone();
    let supervisor_hints = title_hints;
    let supervisor_title = title.clone();
    let player_kind = player;
    let known_titles = stream_hints.clone();
    let spawned = thread::Builder::new()
        .name("playback-supervisor".into())
        .spawn(move || {
            let Some(children) = worker
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
            else {
                return;
            };
            if start_receiver.recv() != Ok(true) {
                children.abort_start(player_kind, &supervisor_control);
                return;
            }
            let Children { player, relay } = children;
            // The helper takes over after this launcher's exit. Until then the
            // supervisor owns the single room watcher and its stop flag.
            let room_watch_stop = Arc::new(AtomicBool::new(false));
            if let (Some(hints), Some(watch)) = (supervisor_hints, room_watch) {
                spawn_room_title_enrichment(
                    hints.clone(),
                    &watch,
                    known_titles,
                    Arc::clone(&room_watch_stop),
                    supervisor_observer.clone(),
                );
                if watch.monitor {
                    spawn_room_state_watcher(hints, watch, Arc::clone(&room_watch_stop));
                }
            }
            supervise_controlled(
                player,
                player_kind,
                supervisor_title,
                relay,
                telemetry_url,
                supervisor_control,
                supervisor_observer,
                room_watch_stop,
            );
        });
    if let Err(error) = spawned {
        if let Some(children) = slot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            children.abort_start(player_kind, control);
        }
        bail!("无法启动播放监管线程，已终止本次播放：{error}");
    }
    if let Err(error) = control.commit_running() {
        let _ = start_sender.send(false);
        if let Ok(worker) = spawned {
            let _ = worker.join();
        }
        return Err(error);
    }
    notify(
        &observer,
        PlaybackEvent::PlayerStarted {
            title: title.clone(),
            player_pid,
        },
    );
    let _ = start_sender.send(true);
    Ok(LaunchOutcome { title, player_pid })
}

pub fn launch(target: &Target, player: Player, settings: &Settings) -> Result<LaunchOutcome> {
    launch_controlled(
        target,
        player,
        settings,
        None,
        &PlaybackControl::default(),
        Arc::new(|_| {}),
    )
}

/// Resolve through the explicit per-platform credential vault (imported cookies
/// apply only to their own platform) and launch exactly like the anonymous path.
pub fn launch_authenticated(
    target: &Target,
    player: Player,
    settings: &Settings,
    vault: &CookieVault,
) -> Result<LaunchOutcome> {
    launch_controlled(
        target,
        player,
        settings,
        Some(vault),
        &PlaybackControl::default(),
        Arc::new(|_| {}),
    )
}

/// Launch used by the session workbench. Cancellation is a startup operation;
/// stopping an existing session is a distinct explicit control request.
pub fn launch_controlled(
    target: &Target,
    player: Player,
    settings: &Settings,
    vault: Option<&CookieVault>,
    control: &PlaybackControl,
    observer: PlaybackObserver,
) -> Result<LaunchOutcome> {
    notify(&observer, PlaybackEvent::CheckingPlayer);
    control.0.startup.mark(match player {
        Player::Mpv => "launch_mpv",
        Player::PotPlayer => "launch_potplayer",
    });
    control.check_start()?;
    target.validate()?;
    let executable = find_player(player, settings)?;
    let styled = player == Player::PotPlayer && settings.playback.custom_potplayer_style;
    // Prepare local resources just once during the first lookup. If a room
    // is offline, release the file guard and reap both workers before waiting.
    // A subsequent successful retry follows the regular synchronous path.
    let first = Arc::new(Mutex::new(FirstLookup {
        style: styled
            .then(|| PendingStyle::start(&executable, prepare_styled_potplayer))
            .flatten(),
        #[cfg(windows)]
        audio: (player == Player::Mpv)
            .then(|| crate::mpv_audio::EarlyProbe::start(&executable, &settings.playback))
            .flatten(),
    }));
    let abandon = first.clone();
    let worker_target = target.clone();
    let worker_settings = settings.clone();
    let worker_vault = vault.cloned();
    let recovery_vault = vault.cloned();
    let recovery_control = control.clone();
    let lookup: StreamLookup = Arc::new(move || {
        let attempt = || match worker_vault.as_ref() {
            Some(vault) => {
                platforms::resolve_authenticated_with_hints(&worker_target, &worker_settings, vault)
            }
            None => platforms::resolve_with_hints(&worker_target, &worker_settings, None),
        };
        let cancel_control = recovery_control.clone();
        let cancelled =
            move || cancel_control.is_start_cancelled() || cancel_control.is_stop_requested();
        resolve_with_recovery(
            worker_target.platform,
            attempt,
            &cancelled,
            || match recovery_vault.as_ref() {
                Some(vault) => {
                    crate::douyin_guard::try_silent_refresh(vault, &worker_target.room, &cancelled)
                }
                None => Ok(false),
            },
            attempt,
        )
    });
    let worker_target = target.clone();
    let worker_vault = vault.cloned();
    let room: RoomLookup =
        Arc::new(move || crate::room_state::check(&worker_target, worker_vault.as_ref()));
    // Keep the last room observation made while waiting so the title script starts
    // from the authoritative room title/state instead of a generic label.
    let observed: Arc<Mutex<Option<RoomObservation>>> = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&observed);
    let forwarding = observer.clone();
    let auto_title = player == Player::PotPlayer
        && !settings
            .playback
            .potplayer_extra_args
            .iter()
            .any(|v| v.to_ascii_lowercase().starts_with("/title="));
    let pending = Arc::new(Mutex::new(None));
    let pending_worker = pending.clone();
    let title_target = target.clone();
    let title_vault = vault.cloned();
    let timing = control.clone();
    let capturing: PlaybackObserver = Arc::new(move |event: PlaybackEvent| {
        if matches!(event, PlaybackEvent::WaitingForLive { .. }) {
            drop(FirstLookup::take(&abandon));
        }
        if matches!(event, PlaybackEvent::Resolving) {
            timing.0.startup.attempt();
            if auto_title && title_target.platform != Platform::Huya {
                *pending_worker.lock().unwrap_or_else(|e| e.into_inner()) =
                    title_lookup::Pending::start(&title_target, title_vault.as_ref());
            }
        }
        if let PlaybackEvent::RoomObserved { state, title, note } = &event {
            *capture.lock().unwrap_or_else(|error| error.into_inner()) = Some(RoomObservation {
                state: *state,
                title: title.clone(),
                note: note.clone(),
            });
        }
        forwarding(event);
    });
    let (mut resolved, stream_hints) = resolve_until_ready(
        control,
        &capturing,
        settings.playback.wait_for_live,
        lookup,
        room,
        Duration::from_secs(20),
    )?;
    control.0.startup.mark("resolved");
    let local = FirstLookup::take(&first);
    let executable =
        if styled {
            select_potplayer_style(executable, control, &observer, |path, control| match &local
                .style
            {
                Some(pending) => pending.finish(control),
                None => prepare_styled_potplayer(path, control),
            })?
        } else {
            executable
        };
    let mut late_title = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
    if auto_title {
        let start = Instant::now();
        // Huya normally supplies both names in the signed candidate page.
        // Avoid loading an alias page twice for an unnecessary decoration.
        if target.platform == Platform::Huya
            && (stream_hints.anchor.is_none() || stream_hints.room_title.is_none())
        {
            late_title = title_lookup::Pending::start(target, vault);
        }
        let extra = title_lookup::Pending::finish(
            &mut late_title,
            &stream_hints,
            settings.playback.favorite_title.as_deref(),
            control,
        )?;
        control.check_start()?;
        resolved.title = potplayer_base_title(&resolved.title, &stream_hints, &extra);
        control
            .0
            .startup
            .measure("title_ready", start.elapsed().as_millis() as u64);
    }
    let initial_room = observed
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    // Use the same target and vault when probing the room after a stalled relay.
    let room_watch = Some(RoomWatch {
        target: target.clone(),
        vault: vault.cloned(),
        yt_dlp: settings.yt_dlp.clone(),
        monitor: settings.playback.monitor_room_state,
    });
    let credential_root = vault.map(|vault| vault.root().to_owned());
    let outcome = launch_resolved_controlled(
        target,
        player,
        executable,
        #[cfg(windows)]
        local.audio,
        &resolved,
        initial_room,
        room_watch,
        &stream_hints,
        move |initial, hint_session| {
            start_relay_controlled(
                target,
                player,
                settings,
                initial,
                credential_root.as_deref(),
                control,
                hint_session,
            )
        },
        crate::relay::register_player,
        &settings.playback,
        control,
        observer.clone(),
    )?;
    if let Some(late) = late_title {
        late.publish_late(stream_hints, resolved.title, control.clone(), observer);
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_explicit_stats_overrides_disable_the_bundled_script() {
        for flag in [
            "--load-stats-overlay=yes",
            "--no-load-stats-overlay",
            "--script=other folder/Stats.LUA",
            r"--scripts=custom\stats.lua;second.lua",
        ] {
            assert!(super::selects_stats(flag), "{flag}");
        }
        for flag in [
            "--title=stats.lua",
            "--script-opts=label=stats.lua",
            "--script=network-stats.lua",
            "--script=stats.lua/other.lua",
        ] {
            assert!(!super::selects_stats(flag), "{flag}");
        }
    }

    #[test]
    fn potplayer_quotes_values_without_turning_title_into_media_url() {
        assert_eq!(
            super::potplayer_windows_argument("/title=主播 & test").unwrap(),
            "/title=\"主播 & test\""
        );
        assert_eq!(
            super::potplayer_windows_argument("https://media.example.test/live.flv?t=synthetic")
                .unwrap(),
            "\"https://media.example.test/live.flv?t=synthetic\""
        );
        assert_eq!(
            super::potplayer_windows_argument("/title=含\"引号\"\\").unwrap(),
            "/title=\"含\\\"引号\\\"\\\\\""
        );
        assert_eq!(super::potplayer_windows_argument("/new").unwrap(), "/new");
        assert!(super::potplayer_windows_argument("/title=bad\nvalue").is_err());
        assert!(super::potplayer_windows_argument("/bad option=1").is_err());
    }
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Write as _;
    use std::time::Instant;

    const SYNTHETIC_CHILD_ENV: &str = "LIVE_HUB_SYNTHETIC_CHILD";
    const SYNTHETIC_LOCK_ENV: &str = "LIVE_HUB_SYNTHETIC_LOCK";

    #[test]
    fn player_style_prepares_concurrently_and_is_cancelled_with_its_request() {
        let (tx, rx) = mpsc::channel();
        let pending = PendingStyle::start(Path::new("player"), move |path, c| {
            tx.send(false).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !c.is_start_cancelled() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            tx.send(c.is_start_cancelled()).unwrap();
            Ok(path.to_owned())
        })
        .unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)), Ok(false));
        let control = PlaybackControl::default();
        control.cancel_start();
        assert!(
            pending
                .finish(&control)
                .unwrap_err()
                .is::<LaunchCancelled>()
        );
        let first = Mutex::new(FirstLookup {
            style: Some(pending),
            ..Default::default()
        });
        // Entering the live-room wait stage or abandoning an initial lookup
        // must cancel and reap local preparation before polling begins.
        drop(FirstLookup::take(&first));
        assert_eq!(rx.try_recv(), Ok(true));
        assert!(FirstLookup::take(&first).style.is_none());
        let pending =
            PendingStyle::start(Path::new("player"), |path, _| Ok(path.to_owned())).unwrap();
        assert_eq!(
            pending.finish(&PlaybackControl::default()).unwrap(),
            PathBuf::from("player")
        );
    }

    #[test]
    fn cli_history_waits_for_owned_media_and_never_survives_detach() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_owned();
        let path = root.join("state");
        let slot = root.join("state.metrics0");
        let stamp = jiff::Timestamp::now().as_second();
        let request = || CliHistory {
            root: root.clone(),
            target: Target::parse("bili:12345").unwrap(),
            title: "Synthetic".into(),
        };
        let read = || crate::core::Store::open(root.clone()).unwrap();
        let mut pending = Some(request());
        let emit = |phase, mode| {
            fs::write(&slot, format!("v3 {stamp} 44 - - - - {phase} - {mode} 2\n")).unwrap();
        };
        emit("waiting", "buffering");
        observe_cli_mpv(&mut pending, &path, 44);
        assert!(pending.is_some() && read().history().is_empty());
        emit("playing", "running");
        observe_cli_mpv(&mut pending, &path, 55);
        assert!(pending.is_some() && read().history().is_empty());
        emit("playing", "detached");
        observe_cli_mpv(&mut pending, &path, 44);
        assert!(pending.is_none());
        emit("playing", "running");
        observe_cli_mpv(&mut pending, &path, 44);
        assert!(read().history().is_empty());
        pending = Some(request());
        observe_cli_mpv(&mut pending, &path, 44);
        assert!(pending.is_none());
        assert_eq!(read().history().len(), 1);
    }

    #[test]
    fn potplayer_fills_missing_metadata_before_spawning() {
        let empty = platforms::StreamHints::default();
        let mut hints = platforms::StreamHints {
            anchor: Some("主播".into()),
            room_title: Some("标题".into()),
            ..Default::default()
        };
        let fallback = "B站 · 12345";
        assert_eq!(
            potplayer_base_title(fallback, &empty, &hints),
            "主播 - 标题"
        );
        assert_eq!(potplayer_base_title(fallback, &empty, &empty), fallback);
        hints.room_title = None;
        assert_eq!(
            potplayer_base_title("主播 - 标题", &hints, &empty),
            "主播 - 标题"
        );
        assert_eq!(potplayer_base_title(fallback, &hints, &empty), "主播");
        hints.room_title = Some(" 主播 ".into());
        assert_eq!(potplayer_base_title(fallback, &empty, &hints), "主播");
    }

    #[test]
    fn potplayer_title_uses_available_metadata_without_probing_media() {
        assert_eq!(
            compose_potplayer_title("主播 - 标题", Some(4000)),
            "主播 - 标题  ·  4000kbps"
        );
        assert_eq!(compose_potplayer_title("只有标题", None), "只有标题");
    }

    #[test]
    fn potplayer_style_failure_uses_the_original_executable_unless_cancelled() {
        let original = PathBuf::from("Original/PotPlayerMini64.exe");
        let prepared = PathBuf::from("Prepared/PotPlayerMini64.exe");
        let events = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&events);
        let observer: PlaybackObserver =
            Arc::new(move |event| received.lock().unwrap().push(event));
        let control = PlaybackControl::default();
        let selected = select_potplayer_style(original.clone(), &control, &observer, |path, _| {
            assert_eq!(path, original.as_path());
            bail!("synthetic style preparation failure")
        })
        .unwrap();
        assert_eq!(selected, original);
        assert_eq!(
            *events.lock().unwrap(),
            vec![PlaybackEvent::PotPlayerStyleFallback]
        );
        events.lock().unwrap().clear();
        let selected = select_potplayer_style(original.clone(), &control, &observer, |_, _| {
            Ok(prepared.clone())
        })
        .unwrap();
        assert_eq!(selected, prepared);
        let failure = select_potplayer_style(original, &control, &observer, |_, control| {
            assert!(control.cancel_start());
            bail!("synthetic cancellation during preparation")
        })
        .unwrap_err();
        assert!(failure.is::<LaunchCancelled>());
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn player_arguments_remain_separate_for_metacharacters() {
        let stream = ResolvedStream {
            url: "https://media.example.test/live.flv?a=1&b=2".into(),
            title: "主播 \"标题\" & 测试\n尾部".into(),
            headers: Default::default(),
        };
        let plan = plan(Player::Mpv, PathBuf::from("player path/mpv.exe"), &stream).unwrap();
        assert_eq!(plan.arguments.last().unwrap(), &OsString::from(&stream.url));
        assert!(
            plan.arguments
                .iter()
                .any(|x| x == "--title=主播 \"标题\" & 测试尾部")
        );
        assert_eq!(plan.arguments.iter().filter(|x| *x == "--").count(), 1);
    }

    #[test]
    fn media_cannot_be_an_option_or_local_file() {
        for url in [
            "--script=bad.lua",
            "file:///private/file",
            "https://user:secret@example.test/live.flv",
        ] {
            let stream = ResolvedStream {
                url: url.into(),
                title: String::new(),
                headers: Default::default(),
            };
            assert!(plan(Player::Mpv, "mpv.exe".into(), &stream).is_err());
        }
    }

    #[test]
    fn following_is_opt_in_and_never_overrides_manual_player_controls() {
        let mut prefs = PlaybackPreferences::default();
        assert!(!follow_live(&prefs));
        prefs.buffer_mode = BufferMode::Stable;
        assert!(!follow_live(&prefs));
        prefs.buffer_mode = BufferMode::FollowLive;
        assert!(follow_live(&prefs));
        for flag in [
            "--speed=1.25",
            "--pause",
            "--start=0",
            "--no-audio-pitch-correction",
            "--audio-pitch-correction=no",
        ] {
            prefs.mpv_extra_args = vec![flag.to_owned()];
            assert!(!follow_live(&prefs), "{flag}");
        }
    }

    #[test]
    fn relay_hint_identifier_never_accepts_a_path_or_another_session() {
        let uuid = uuid::Uuid::new_v4();
        let name = uuid.simple().to_string();
        let root = std::env::temp_dir().join(TITLE_HINT_DIR);
        let expected = HintPaths::for_session(&root, uuid, Platform::Bili, "123", true);
        assert_eq!(HintPaths::relay_mpv_state(&name).unwrap(), expected.state);
        for invalid in ["", "../state", "room.xml", &uuid.to_string()] {
            assert!(HintPaths::relay_mpv_state(invalid).is_none());
        }
        let other = uuid::Uuid::new_v4().simple().to_string();
        assert_ne!(
            HintPaths::relay_mpv_state(&name),
            HintPaths::relay_mpv_state(&other)
        );
    }

    #[test]
    fn relay_command_carries_target_quality_token_and_serialized_inputs() {
        let target = Target::new(Platform::Huya, "synthetic-room").unwrap();
        let initial = ResolvedStream {
            url: "https://media.example.test/live.flv".into(),
            headers: BTreeMap::new(),
            title: "Synthetic".into(),
        };
        let relay = relay_command(
            Path::new("relay.exe"),
            &target,
            "synthetic-token",
            &Settings::default(),
            &initial,
            None,
        )
        .unwrap();
        let arguments: Vec<String> = relay
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            arguments,
            [
                "relay",
                "huya:synthetic-room",
                "--quality",
                "best",
                "--token",
                "synthetic-token",
                "--watch-player"
            ]
        );
        let expected_stream = serde_json::to_string(&initial).unwrap();
        let environment: BTreeMap<_, _> = relay
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            environment["LIVE_HUB_INITIAL_STREAM"].as_deref(),
            Some(expected_stream.as_str())
        );
        assert_eq!(
            environment["LIVE_HUB_RELAY_SETTINGS"].as_deref(),
            Some(
                serde_json::to_string(&Settings::default())
                    .unwrap()
                    .as_str()
            ),
        );
    }

    /// Synthetic child process used by the offline startup/cleanup tests.
    /// It is spawned from this same test binary; see synthetic_child_command.
    #[test]
    #[ignore = "spawned as a synthetic relay process by the playback contract tests"]
    fn synthetic_child() {
        let Ok(mode) = std::env::var(SYNTHETIC_CHILD_ENV) else {
            return;
        };
        let lock = std::env::var_os(SYNTHETIC_LOCK_ENV).map(PathBuf::from);
        match mode.as_str() {
            // The libtest harness writes the test name without a trailing newline
            // before the test body runs; start the protocol line on its own line.
            "ready_lock" => {
                println!();
                println!("READY 45678");
                let _ = std::io::stdout().flush();
                block_forever(lock);
            }
            "no_ready_lock" => block_forever(lock),
            "detachable" => {
                let lock = lock.unwrap();
                let file = fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(&lock)
                    .unwrap();
                fs2::FileExt::lock_exclusive(&file).unwrap();
                let until = Instant::now() + Duration::from_secs(20);
                while !lock.with_extension("release").exists() && Instant::now() < until {
                    thread::sleep(Duration::from_millis(20));
                }
            }
            "exit_no_ready" => {}
            _ => {}
        }
    }

    fn block_forever(lock: Option<PathBuf>) {
        // Holding an exclusive file lock lets the parent test prove that the
        // process was terminated (the lock is released when the process dies).
        let _held = lock.and_then(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .open(path)
                .ok()
                .map(|file| {
                    let _ = fs2::FileExt::lock_exclusive(&file);
                    file
                })
        });
        loop {
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn synthetic_child_command(mode: &str, lock: &Path) -> Command {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "playback::tests::synthetic_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(SYNTHETIC_CHILD_ENV, mode)
            .env(SYNTHETIC_LOCK_ENV, lock)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        child
    }

    /// Waits until the synthetic child holds (locked = true) or released its
    /// exclusive lock (locked = false).
    fn wait_for_lock(path: &Path, locked: bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let free = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .open(path)
                .map(|file| fs2::FileExt::try_lock_exclusive(&file).is_ok())
                .unwrap_or(false);
            if free != locked {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn title_lua_helpers_get_utf8_hint_files_before_the_media_url() {
        let directory = tempfile::tempdir().unwrap();
        let hints = SessionHints::prepare_in(
            directory.path(),
            HintSpec {
                platform: Platform::Bili,
                room: "12345",
                base: "主播 \"标题\" & 测试\n尾部 - 直播间",
                media: "直播间",
                relay: true,
                wait_for_live: true,
                bitrate_kbps: Some(4000),
                room_observation: None,
            },
        )
        .unwrap();
        let scripts = TitleScripts {
            title: PathBuf::from("C:/package/assets/lua/live-title.lua"),
            resync: Some(PathBuf::from("C:/package/assets/lua/live-resync.lua")),
        };
        let mut plan = plan(Player::Mpv, PathBuf::from("mpv.exe"), &synthetic_stream()).unwrap();
        hints.apply_to(&mut plan, &scripts.title, scripts.resync.as_deref());
        let arguments: Vec<String> = plan
            .arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let script_at = arguments
            .iter()
            .position(|argument| argument == "--script=C:/package/assets/lua/live-title.lua")
            .expect("title script argument");
        let separator = arguments
            .iter()
            .position(|argument| argument == "--")
            .unwrap();
        assert!(
            script_at < separator,
            "scripts must stay before the media URL separator"
        );
        assert!(
            arguments
                .iter()
                .any(|argument| argument == "--script=C:/package/assets/lua/live-resync.lua")
        );
        for option in [
            "live_title_base_file=",
            "live_title_media_file=",
            "live_title_state_file=",
            "live_title_relay_file=",
            "live_title_bitrate_file=",
        ] {
            assert!(
                arguments
                    .iter()
                    .any(|argument| argument.starts_with(&format!("--script-opts-append={option}"))),
                "missing script-opt {option}"
            );
        }
        assert!(
            arguments
                .iter()
                .any(|argument| argument == "--script-opts-append=live_title_autoreplay=yes")
        );
        assert_eq!(
            arguments.last().unwrap(),
            "https://media.example.test/live.flv"
        );
        // The original launcher's file names, with base and media kept apart.
        assert!(hints.paths().base.ends_with("bili-12345.anchor.txt"));
        let base = fs::read_to_string(&hints.paths().base).unwrap();
        assert_eq!(base, "主播 \"标题\" & 测试 尾部 - 直播间");
        let media = fs::read_to_string(&hints.paths().media).unwrap();
        assert_eq!(media, "直播间");
        let bitrate = fs::read_to_string(&hints.paths().bitrate).unwrap();
        assert_eq!(bitrate, "4000");
        // Dropping the last handle removes the session directory.
        let session_directory = hints.paths().directory.clone();
        drop(hints);
        assert!(!session_directory.exists());
    }

    #[test]
    fn title_hint_text_stays_single_line_and_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let long = format!("{}\n{}", "标".repeat(2000), "题");
        let hints = SessionHints::prepare_in(
            directory.path(),
            HintSpec {
                platform: Platform::Huya,
                room: "synthetic-room",
                base: &long,
                media: &long,
                relay: false,
                wait_for_live: true,
                bitrate_kbps: None,
                room_observation: None,
            },
        )
        .unwrap();
        let text = fs::read_to_string(&hints.paths().base).unwrap();
        assert!(text.chars().count() <= TITLE_HINT_MAX_CHARS);
        assert!(!text.contains('\n') && !text.contains('\r'));
        // Without a relay the mpv command line must not receive relay hints.
        let options = hints.script_opts(Path::new("C:/package/assets/lua/live-title.lua"), None);
        assert!(
            !options
                .iter()
                .any(|argument| argument.to_string_lossy().contains("live_title_relay_file"))
        );
    }

    #[test]
    fn relay_state_hints_track_positive_relay_states() {
        let telemetry = |state: &str, waiting: Option<&str>| RelayTelemetry {
            state: state.to_owned(),
            waiting_state: waiting.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(relay_hint(&telemetry("streaming", None)), Some("ONLINE"));
        assert_eq!(
            relay_hint(&telemetry("connecting", None)),
            Some("RECONNECTING")
        );
        assert_eq!(
            relay_hint(&telemetry("retrying", None)),
            Some("RECONNECTING")
        );
        assert_eq!(
            relay_hint(&telemetry("waiting", Some("offline"))),
            Some("OFFLINE")
        );
        assert_eq!(
            relay_hint(&telemetry("waiting", Some("replay_unavailable"))),
            Some("REPLAY-UNAVAILABLE|重播流不可用")
        );
        assert_eq!(relay_hint(&telemetry("ended", None)), None);
        assert_eq!(relay_hint(&telemetry("player_disconnected", None)), None);
    }

    #[test]
    fn automatic_relay_state_hints_stay_inside_the_session_directory() {
        let directory = tempfile::tempdir().unwrap();
        let hints = SessionHints::prepare_in(
            directory.path(),
            HintSpec {
                platform: Platform::Douyu,
                room: "synthetic/room",
                base: "合成直播",
                media: "合成直播",
                relay: true,
                wait_for_live: true,
                bitrate_kbps: None,
                room_observation: None,
            },
        )
        .unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let observer: PlaybackObserver = Arc::new(move |event| {
            sink.lock().unwrap().push(event);
        });
        let observer = observer_with_hints(observer, Some(hints.clone()));
        let relay = hints.paths().relay.clone().unwrap();
        assert_eq!(fs::read_to_string(&relay).unwrap(), "");
        observer(PlaybackEvent::RelayStatistics {
            telemetry: RelayTelemetry {
                state: "streaming".into(),
                ..Default::default()
            },
        });
        assert_eq!(fs::read_to_string(&relay).unwrap(), "ONLINE");
        observer(PlaybackEvent::RelayExited { exit_code: Some(1) });
        assert_eq!(fs::read_to_string(&relay).unwrap(), "RECONNECTING");
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "the wrapped observer must still deliver every event"
        );
        let session_directory = hints.paths().directory.clone();
        drop(observer);
        drop(hints);
        assert!(!session_directory.exists());
    }

    #[test]
    fn disconnected_relay_clears_verification_hint_and_retries_failed_write() {
        let directory = tempfile::tempdir().unwrap();
        let mut spec = HintSpec::new(Platform::Douyin, "synthetic", "Synthetic", "Synthetic");
        spec.relay = true;
        let hints = SessionHints::prepare_in(directory.path(), spec).unwrap();
        let relay = hints.paths().relay.as_ref().unwrap();
        hints.observe_relay(
            &RelayTelemetry {
                state: "waiting".into(),
                waiting_state: Some("verification".into()),
                ..Default::default()
            },
            Instant::now(),
        );
        assert_eq!(fs::read_to_string(relay).unwrap(), "VERIFICATION");

        let disconnected = RelayTelemetry {
            state: "player_disconnected".into(),
            ..Default::default()
        };
        let blocked_temporary_path = relay.with_extension("tmp");
        fs::create_dir(&blocked_temporary_path).unwrap();
        hints.observe_relay(&disconnected, Instant::now());
        assert_eq!(fs::read_to_string(relay).unwrap(), "VERIFICATION");
        fs::remove_dir(&blocked_temporary_path).unwrap();
        hints.observe_relay(&disconnected, Instant::now());
        assert_eq!(fs::read_to_string(relay).unwrap(), "RECONNECTING");
    }

    #[test]
    fn delayed_room_poll_cannot_mark_a_resumed_stream_offline() {
        let directory = tempfile::tempdir().unwrap();
        let mut spec = HintSpec::new(Platform::Douyin, "synthetic", "Synthetic", "Current");
        spec.relay = true;
        let hints = SessionHints::prepare_in(directory.path(), spec).unwrap();
        let offline = RoomObservation {
            state: RoomState::Offline,
            title: Some("Old".into()),
            note: String::new(),
        };
        let start = Instant::now();
        hints.observe_relay(
            &RelayTelemetry {
                state: "waiting".into(),
                waiting_state: Some("offline".into()),
                ..Default::default()
            },
            start,
        );
        hints.observe_relay(
            &RelayTelemetry {
                state: "streaming".into(),
                active_streams: 1,
                forwarded_tags: 1,
                forwarded_bytes: 1024,
                ..Default::default()
            },
            start + Duration::from_secs(1),
        );
        hints.finish_room_poll(start, &offline);
        assert_eq!(fs::read_to_string(&hints.paths().state).unwrap(), "LIVE");
        assert_eq!(fs::read_to_string(&hints.paths().media).unwrap(), "Current");
        hints.finish_room_poll(start + ROOM_STATE_POLL * 2, &offline);
        assert_eq!(fs::read_to_string(&hints.paths().state).unwrap(), "OFFLINE");
        for (active_streams, forwarded_tags) in [(1, 1), (2, 2)] {
            hints.observe_relay(
                &RelayTelemetry {
                    state: "streaming".into(),
                    active_streams,
                    forwarded_tags,
                    forwarded_bytes: 2048,
                    ..Default::default()
                },
                start + ROOM_STATE_POLL * 3,
            );
            assert_eq!(fs::read_to_string(&hints.paths().state).unwrap(), "OFFLINE");
        }
    }

    #[test]
    fn explicitly_disabled_wait_stays_offline_after_confirmed_end() {
        let directory = tempfile::tempdir().unwrap();
        let mut spec = HintSpec::new(Platform::Douyin, "synthetic", "Synthetic", "Synthetic");
        spec.relay = true;
        spec.wait_for_live = false;
        let hints = SessionHints::prepare_in(directory.path(), spec).unwrap();
        hints.observe_relay(
            &RelayTelemetry {
                state: "ended".into(),
                waiting_state: Some("offline".into()),
                ..Default::default()
            },
            Instant::now(),
        );
        hints.relay_unavailable();
        assert_eq!(
            fs::read_to_string(hints.paths().relay.as_ref().unwrap()).unwrap(),
            "OFFLINE"
        );
        assert_eq!(fs::read_to_string(&hints.paths().state).unwrap(), "OFFLINE");
    }

    fn synthetic_stream() -> ResolvedStream {
        ResolvedStream {
            url: "https://media.example.test/live.flv".into(),
            headers: BTreeMap::new(),
            title: "Synthetic 直播间".into(),
        }
    }

    #[test]
    fn relay_ready_handshake_accepts_the_protocol_line() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join("ready.lock");
        let child = synthetic_child_command("ready_lock", &lock)
            .spawn()
            .unwrap();
        let (mut child, url) =
            await_relay_ready(child, "synthetic-token", Duration::from_secs(10)).unwrap();
        assert_eq!(url, "http://127.0.0.1:45678/live.flv?t=synthetic-token");
        terminate(&mut child);
        assert!(
            wait_for_lock(&lock, false, Duration::from_secs(5)),
            "terminated relay child kept running"
        );
    }

    #[test]
    fn relay_ready_handshake_reports_early_exit_and_kills_on_timeout() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join("missing-pipe.lock");
        let child = synthetic_child_command("detachable", &lock)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert!(wait_for_lock(&lock, true, Duration::from_secs(10)));
        assert!(await_relay_ready(child, "synthetic-token", Duration::from_secs(10)).is_err());
        assert!(wait_for_lock(&lock, false, Duration::from_secs(5)));

        // EOF before READY: actionable error naming the readiness handshake.
        let lock = directory.path().join("eof.lock");
        let child = synthetic_child_command("exit_no_ready", &lock)
            .spawn()
            .unwrap();
        let error =
            await_relay_ready(child, "synthetic-token", Duration::from_secs(10)).unwrap_err();
        assert!(format!("{error:#}").contains("就绪"), "{error:#}");

        // READY never arrives: the child is terminated and reaped, not leaked.
        let lock = directory.path().join("timeout.lock");
        let child = synthetic_child_command("no_ready_lock", &lock)
            .spawn()
            .unwrap();
        assert!(
            wait_for_lock(&lock, true, Duration::from_secs(10)),
            "synthetic relay did not start"
        );
        let started = Instant::now();
        let error =
            await_relay_ready(child, "synthetic-token", Duration::from_millis(300)).unwrap_err();
        assert!(format!("{error:#}").contains("超时"), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            wait_for_lock(&lock, false, Duration::from_secs(5)),
            "timed-out relay child was not terminated"
        );
    }

    #[test]
    fn cancellation_at_player_start_skips_spawn_and_reaps_the_relay() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join("cancel-player.lock");
        let relay = synthetic_child_command("ready_lock", &lock)
            .spawn()
            .unwrap();
        assert!(wait_for_lock(&lock, true, Duration::from_secs(10)));
        let control = PlaybackControl::default();
        let cancel = control.clone();
        let error = launch_resolved_controlled(
            &Target::new(Platform::Douyu, "synthetic-room").unwrap(),
            Player::PotPlayer,
            directory.path().join("播放器 路径/PotPlayerMini64.exe"),
            #[cfg(windows)]
            None,
            &synthetic_stream(),
            None,
            None,
            &Default::default(),
            |_, _| Ok((relay, "http://127.0.0.1:45678/live.flv?t=synthetic".into())),
            |_, _| panic!("a cancelled player must not register"),
            &PlaybackPreferences::default(),
            &control,
            Arc::new(move |event| {
                if event == PlaybackEvent::StartingPlayer {
                    cancel.cancel_start();
                }
            }),
        )
        .unwrap_err();
        // An attempted spawn would report a missing executable instead.
        assert!(error.is::<LaunchCancelled>(), "{error:#}");
        assert!(wait_for_lock(&lock, false, Duration::from_secs(5)));
    }

    #[test]
    fn cancellation_while_preparing_arguments_is_checked_before_spawn() {
        let directory = tempfile::tempdir().unwrap();
        let ready = std::cell::Cell::new(false);
        let plan = PlaybackPlan {
            player: Player::Mpv,
            executable: directory.path().join("播放器 路径/mpv.exe"),
            arguments: vec!["--ao=null".into()],
        };
        let result = spawn_plan_checked(&plan, || {
            if ready.replace(true) {
                return Err(LaunchCancelled.into());
            }
            Ok(())
        });
        assert!(result.unwrap_err().is::<LaunchCancelled>());
    }

    #[test]
    fn launch_terminates_the_relay_when_the_player_cannot_start() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join("player-failure.lock");
        let relay = synthetic_child_command("ready_lock", &lock)
            .spawn()
            .unwrap();
        assert!(wait_for_lock(&lock, true, Duration::from_secs(10)));
        let target = Target::new(Platform::Douyu, "synthetic-room").unwrap();
        let missing = directory.path().join("missing").join("mpv.exe");
        let error = launch_resolved(
            &target,
            Player::Mpv,
            missing,
            &synthetic_stream(),
            |_| {
                Ok((
                    relay,
                    "http://127.0.0.1:45678/live.flv?t=synthetic".to_owned(),
                ))
            },
            |_, _| Ok(()),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("无法启动播放器"), "{error:#}");
        assert!(
            wait_for_lock(&lock, false, Duration::from_secs(5)),
            "relay was left running after the player failed to start"
        );
    }

    #[test]
    fn supervisor_terminates_the_relay_after_the_player_exits() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join("supervisor.lock");
        let relay = synthetic_child_command("ready_lock", &lock)
            .spawn()
            .unwrap();
        assert!(wait_for_lock(&lock, true, Duration::from_secs(10)));
        let target = Target::new(Platform::Douyu, "synthetic-room").unwrap();
        // The synthetic player is this test binary: libtest rejects the mpv
        // arguments and exits immediately, which is exactly what is needed.
        let outcome = launch_resolved(
            &target,
            Player::Mpv,
            std::env::current_exe().unwrap(),
            &synthetic_stream(),
            |_| {
                Ok((
                    relay,
                    "http://127.0.0.1:45678/live.flv?t=synthetic".to_owned(),
                ))
            },
            |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(outcome.title, "Synthetic 直播间");
        assert!(outcome.player_pid > 0);
        assert!(
            wait_for_lock(&lock, false, Duration::from_secs(10)),
            "relay child outlived the player it served"
        );
    }

    #[test]
    fn failed_independent_registration_cleans_up_the_owned_relay() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join("registration-failure.lock");
        let relay = synthetic_child_command("ready_lock", &lock)
            .spawn()
            .unwrap();
        assert!(wait_for_lock(&lock, true, Duration::from_secs(10)));
        let target = Target::new(Platform::Douyu, "synthetic-room").unwrap();
        let error = launch_resolved(
            &target,
            Player::Mpv,
            std::env::current_exe().unwrap(),
            &synthetic_stream(),
            |_| {
                Ok((
                    relay,
                    "http://127.0.0.1:45678/live.flv?t=synthetic".to_owned(),
                ))
            },
            |_, pid| {
                assert!(pid > 0);
                bail!("synthetic registration rejection")
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("绑定播放器生命周期"));
        assert!(
            wait_for_lock(&lock, false, Duration::from_secs(5)),
            "failed registration left its relay running"
        );
    }

    #[test]
    fn bili_explicit_direct_mode_uses_the_stream_without_starting_a_relay() {
        let target = Target::new(Platform::Bili, "123456").unwrap();
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&started);
        let outcome = launch_resolved(
            &target,
            Player::Mpv,
            std::env::current_exe().unwrap(),
            &synthetic_stream(),
            move |_| {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                bail!("Bili playback must not start a relay")
            },
            |_, _| Ok(()),
        )
        .unwrap();
        assert!(!started.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(outcome.title, "Synthetic 直播间");
    }

    #[test]
    fn cancelling_a_slow_platform_operation_returns_before_it_finishes() {
        let control = PlaybackControl::default();
        let cancel = control.clone();
        let (completed_sender, completed_receiver) = mpsc::sync_channel(1);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(25));
            assert!(cancel.cancel_start());
        });
        let start = Instant::now();
        let result = cancellable_request(&control, move || -> Result<()> {
            thread::sleep(Duration::from_millis(350));
            let _ = completed_sender.send(());
            Ok(())
        });
        assert!(
            result
                .unwrap_err()
                .downcast_ref::<LaunchCancelled>()
                .is_some()
        );
        assert!(start.elapsed() < Duration::from_millis(250));
        assert!(
            completed_receiver
                .recv_timeout(Duration::from_secs(2))
                .is_ok()
        );
    }

    #[test]
    fn cancellation_cannot_cross_the_atomic_playing_boundary() {
        let cancelled = PlaybackControl::default();
        assert!(cancelled.cancel_start());
        assert!(cancelled.commit_running().is_err());
        let playing = PlaybackControl::default();
        playing.commit_running().unwrap();
        assert!(!playing.cancel_start());
        assert!(playing.is_running());
        assert!(!playing.is_stop_requested());
        playing.stop();
        assert!(playing.is_stop_requested());
    }

    #[test]
    fn ready_wait_cancellation_kills_and_reaps_only_the_owned_relay() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join("cancel-ready.lock");
        let child = synthetic_child_command("no_ready_lock", &lock)
            .spawn()
            .unwrap();
        assert!(wait_for_lock(&lock, true, Duration::from_secs(10)));
        let control = PlaybackControl::default();
        let cancel = control.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            cancel.cancel_start();
        });
        let start = Instant::now();
        let error =
            await_relay_ready_controlled(child, "synthetic", Duration::from_secs(10), &control)
                .unwrap_err();
        assert!(error.downcast_ref::<LaunchCancelled>().is_some());
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(wait_for_lock(&lock, false, Duration::from_secs(2)));
    }

    #[test]
    fn early_launch_cleanup_preserves_only_a_verified_media_switch() {
        for (cancel, matches_pid) in [(true, true), (false, true), (true, false)] {
            let directory = tempfile::tempdir().unwrap();
            let player_lock = directory.path().join("pending-player.lock");
            let relay_lock = directory.path().join("pending-relay.lock");
            let player = synthetic_child_command("detachable", &player_lock)
                .spawn()
                .unwrap();
            let relay = synthetic_child_command("detachable", &relay_lock)
                .spawn()
                .unwrap();
            assert!(wait_for_lock(&player_lock, true, Duration::from_secs(8)));
            assert!(wait_for_lock(&relay_lock, true, Duration::from_secs(8)));
            let control = PlaybackControl::default();
            control.0.metrics.lock().unwrap().state_file = Some(directory.path().join("session"));
            let pid = if matches_pid { player.id() } else { relay.id() };
            let now = jiff::Timestamp::now().as_second();
            fs::write(
                directory.path().join("session.metrics0"),
                format!("v3 {now} {pid} - - - - waiting - detached 2\n"),
            )
            .unwrap();
            if cancel {
                assert!(control.cancel_start());
            }
            Children {
                player,
                relay: Some(relay),
            }
            .abort_start(Player::Mpv, &control);
            assert_eq!(control.is_start_cancelled(), cancel);
            assert_eq!(control.has_finished(), !cancel);
            assert!(wait_for_lock(&relay_lock, false, Duration::from_secs(2)));
            assert!(wait_for_lock(
                &player_lock,
                matches_pid,
                Duration::from_secs(2)
            ));
            if matches_pid {
                fs::write(player_lock.with_extension("release"), "").unwrap();
                assert!(wait_for_lock(&player_lock, false, Duration::from_secs(2)));
            }
        }
    }

    #[test]
    fn detached_media_survives_even_a_queued_stop_and_releases_the_relay() {
        let directory = tempfile::tempdir().unwrap();
        let player_lock = directory.path().join("media.lock");
        let relay_lock = directory.path().join("relay.lock");
        let player = synthetic_child_command("detachable", &player_lock)
            .spawn()
            .unwrap();
        let relay = synthetic_child_command("detachable", &relay_lock)
            .spawn()
            .unwrap();
        assert!(wait_for_lock(&player_lock, true, Duration::from_secs(8)));
        assert!(wait_for_lock(&relay_lock, true, Duration::from_secs(8)));
        let player_pid = player.id();
        let now = jiff::Timestamp::now().as_second();
        let control = PlaybackControl::default();
        let room_stop = Arc::new(AtomicBool::new(false));
        control.0.metrics.lock().unwrap().state_file = Some(directory.path().join("session"));
        fs::write(
            directory.path().join("session.metrics0"),
            format!("v3 {now} {player_pid} - - - - waiting - detached 2\n"),
        )
        .unwrap();
        control.commit_running().unwrap();
        control.stop();
        let (tx, rx) = mpsc::channel();
        let owner = control.clone();
        let state = room_stop.clone();
        let worker = thread::spawn(move || {
            supervise_controlled(
                player,
                Player::Mpv,
                "synthetic".into(),
                Some(relay),
                None,
                owner,
                Arc::new(move |event| {
                    let _ = tx.send(event);
                }),
                state,
            );
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            PlaybackEvent::Detached { player_pid }
        );
        assert!(control.has_finished() && room_stop.load(Ordering::Acquire));
        assert!(wait_for_lock(&relay_lock, false, Duration::from_secs(2)));
        assert!(wait_for_lock(&player_lock, true, Duration::from_secs(2)));
        fs::write(player_lock.with_extension("release"), "").unwrap();
        assert!(wait_for_lock(&player_lock, false, Duration::from_secs(2)));
        worker.join().unwrap();
    }

    #[test]
    fn supervisor_reports_relay_failure_then_stops_the_owned_player() {
        let directory = tempfile::tempdir().unwrap();
        let lock = directory.path().join("stoppable-player.lock");
        let player = synthetic_child_command("ready_lock", &lock)
            .spawn()
            .unwrap();
        assert!(wait_for_lock(&lock, true, Duration::from_secs(10)));
        let relay = synthetic_child_command("exit_no_ready", &directory.path().join("unused.lock"))
            .spawn()
            .unwrap();
        let control = PlaybackControl::default();
        control.commit_running().unwrap();
        let worker_control = control.clone();
        let (sender, receiver) = mpsc::channel();
        let observer: PlaybackObserver = Arc::new(move |event| {
            let _ = sender.send(event);
        });
        let room_watch_stop = Arc::new(AtomicBool::new(false));
        let worker = thread::spawn(move || {
            supervise_controlled(
                player,
                Player::Mpv,
                "synthetic".into(),
                Some(relay),
                None,
                worker_control,
                observer,
                room_watch_stop,
            )
        });
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(10)).unwrap(),
            PlaybackEvent::RelayExited { .. }
        ));
        assert!(
            wait_for_lock(&lock, true, Duration::from_secs(1)),
            "relay failure should preserve the player window"
        );
        control.stop();
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
            PlaybackEvent::Stopped
        );
        worker.join().unwrap();
        assert!(wait_for_lock(&lock, false, Duration::from_secs(2)));
    }

    #[test]
    fn economical_render_is_opt_in_and_does_not_change_saved_settings() {
        let stream = synthetic_stream();
        let prefs = PlaybackPreferences {
            economical_render: true,
            enhancement: Enhancement::High,
            mpv_extra_args: vec!["--scale=spline36".into()],
            ..Default::default()
        };
        let plan = plan_with_preferences(Player::Mpv, "synthetic".into(), &stream, &prefs).unwrap();
        let args = plan.arguments;
        assert!(args.iter().any(|x| x == "--hwdec=auto-safe"));
        assert!(args.iter().any(|x| x == "--dscale=bilinear"));
        assert!(!args.iter().any(|x| x == "--profile=high-quality"));
        assert_eq!(args[args.len() - 3], "--scale=spline36");
        let saved: PlaybackPreferences =
            serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert!(!saved.economical_render);
        assert_eq!(saved.enhancement, Enhancement::High);
        let pot =
            plan_with_preferences(Player::PotPlayer, "synthetic".into(), &stream, &prefs).unwrap();
        assert!(!pot.arguments.iter().any(|x| x == "--dscale=bilinear"));
    }

    #[test]
    fn preferences_change_buffer_and_enhancement_without_changing_media_argument() {
        let stream = synthetic_stream();
        let preferences = PlaybackPreferences {
            buffer_mode: BufferMode::Stable,
            enhancement: Enhancement::High,
            ..Default::default()
        };
        let plan = plan_with_preferences(
            Player::Mpv,
            "synthetic-mpv.exe".into(),
            &stream,
            &preferences,
        )
        .unwrap();
        assert!(
            plan.arguments
                .iter()
                .any(|argument| argument == "--cache-secs=15")
        );
        assert!(
            plan.arguments
                .iter()
                .any(|argument| argument == "--demuxer-readahead-secs=10")
        );
        assert!(
            plan.arguments
                .iter()
                .any(|argument| argument == "--vo=gpu-next,gpu")
        );
        assert!(
            plan.arguments
                .iter()
                .any(|argument| argument == "--profile=high-quality")
        );
        assert_eq!(plan.arguments.last().unwrap(), &OsString::from(stream.url));
    }

    #[test]
    #[cfg(windows)]
    fn mpv_plan_defaults_openal_without_forcing_a_new_sync_strategy() {
        let stream = synthetic_stream();
        let plan = plan(Player::Mpv, "synthetic-mpv.exe".into(), &stream).unwrap();
        let arguments: Vec<String> = plan
            .arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert!(arguments.contains(&"--autosync=30".to_owned()));
        // 1.0.6 deliberately did not force these; mpv already defaults to
        // video-sync=audio and the compatibility profile drops late frames via
        // its own vo policy. Only the audio output is added by this fix.
        assert!(
            !arguments
                .iter()
                .any(|argument| argument.starts_with("--video-sync=")
                    || argument.starts_with("--framedrop="))
        );
        assert_eq!(
            arguments
                .iter()
                .filter(|argument| *argument == "--ao=openal")
                .count(),
            1
        );
        assert!(arguments.contains(&"--stop-playback-on-init-failure=yes".to_owned()));
        let separator = arguments
            .iter()
            .position(|argument| argument == "--")
            .unwrap();
        let output = arguments
            .iter()
            .position(|argument| argument == "--ao=openal")
            .unwrap();
        assert!(output < separator);
        assert_eq!(arguments.last().unwrap(), &stream.url);
    }

    #[test]
    fn an_explicit_offline_room_reopens_without_a_second_user_start() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let calls = attempts.clone();
        let lookup: StreamLookup = Arc::new(move || {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(platforms::AdapterError::Offline.into())
            } else {
                Ok((synthetic_stream(), platforms::StreamHints::default()))
            }
        });
        let room: RoomLookup = Arc::new(|| {
            Ok(crate::room_state::RoomObservation {
                state: crate::room_state::RoomState::Offline,
                title: None,
                note: "synthetic offline".into(),
            })
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        let observer_events = events.clone();
        let observer: PlaybackObserver =
            Arc::new(move |event| observer_events.lock().unwrap().push(event));
        let stream = resolve_until_ready(
            &PlaybackControl::default(),
            &observer,
            true,
            lookup,
            room,
            Duration::from_millis(1),
        )
        .unwrap();
        assert_eq!(stream.0.title, "Synthetic 直播间");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|event| matches!(event, PlaybackEvent::WaitingForLive { .. }))
        );
    }

    #[test]
    fn replay_unknown_or_failed_state_queries_do_not_become_offline_waiting() {
        for state in [
            crate::room_state::RoomState::Replay,
            crate::room_state::RoomState::Unknown,
            crate::room_state::RoomState::Live,
        ] {
            let events = Arc::new(Mutex::new(Vec::new()));
            let copied = events.clone();
            let observer: PlaybackObserver =
                Arc::new(move |event| copied.lock().unwrap().push(event));
            let lookup: StreamLookup = Arc::new(|| Err(platforms::AdapterError::Offline.into()));
            let room: RoomLookup = Arc::new(move || {
                Ok(crate::room_state::RoomObservation {
                    state,
                    title: None,
                    note: "synthetic".into(),
                })
            });
            assert!(
                resolve_until_ready(
                    &PlaybackControl::default(),
                    &observer,
                    true,
                    lookup,
                    room,
                    Duration::from_millis(1)
                )
                .is_err()
            );
            let observed = events.lock().unwrap();
            assert!(observed.iter().any(
                |event| matches!(event,PlaybackEvent::RoomObserved{state:seen,..} if *seen==state)
            ));
            assert!(
                !observed
                    .iter()
                    .any(|event| matches!(event, PlaybackEvent::WaitingForLive { .. }))
            );
        }
        let lookup: StreamLookup = Arc::new(|| Err(platforms::AdapterError::Offline.into()));
        let room: RoomLookup =
            Arc::new(|| Err(platforms::AdapterError::VerificationRequired.into()));
        let observer: PlaybackObserver = Arc::new(|_| {});
        let error = resolve_until_ready(
            &PlaybackControl::default(),
            &observer,
            true,
            lookup,
            room,
            Duration::from_millis(1),
        )
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<platforms::AdapterError>(),
            Some(&platforms::AdapterError::VerificationRequired)
        );
    }

    #[test]
    fn ambiguous_media_errors_require_independent_offline_confirmation() {
        for state in [
            RoomState::Offline,
            RoomState::Unknown,
            RoomState::Live,
            RoomState::Replay,
        ] {
            let lookup: StreamLookup = Arc::new(|| anyhow::bail!("synthetic empty media list"));
            let room: RoomLookup = Arc::new(move || {
                Ok(RoomObservation {
                    state,
                    title: None,
                    note: String::new(),
                })
            });
            let observer: PlaybackObserver = Arc::new(|_| {});
            let error = resolve_until_ready(
                &PlaybackControl::default(),
                &observer,
                false,
                lookup,
                room,
                Duration::ZERO,
            )
            .unwrap_err();
            assert_eq!(
                error.downcast_ref::<platforms::AdapterError>()
                    == Some(&platforms::AdapterError::Offline),
                state == RoomState::Offline
            );
        }
    }

    #[test]
    fn offline_wait_is_cancellable_and_disabled_wait_does_not_probe_room() {
        let lookup: StreamLookup = Arc::new(|| Err(platforms::AdapterError::Offline.into()));
        let room_calls = Arc::new(AtomicUsize::new(0));
        let calls = room_calls.clone();
        let room: RoomLookup = Arc::new(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(crate::room_state::RoomObservation {
                state: crate::room_state::RoomState::Offline,
                title: None,
                note: "synthetic".into(),
            })
        });
        let observer: PlaybackObserver = Arc::new(|_| {});
        assert!(
            resolve_until_ready(
                &PlaybackControl::default(),
                &observer,
                false,
                lookup.clone(),
                room.clone(),
                Duration::from_secs(60)
            )
            .is_err()
        );
        assert_eq!(room_calls.load(Ordering::SeqCst), 0);
        let control = PlaybackControl::default();
        let cancel = control.clone();
        let start = Instant::now();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(35));
            cancel.cancel_start();
        });
        let error = resolve_until_ready(
            &control,
            &observer,
            true,
            lookup,
            room,
            Duration::from_secs(60),
        )
        .unwrap_err();
        assert!(error.downcast_ref::<LaunchCancelled>().is_some());
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(room_calls.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::platforms::AdapterError;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn verification_error() -> anyhow::Error {
        AdapterError::VerificationRequired.into()
    }

    #[test]
    fn douyin_verification_refresh_retries_the_current_room_exactly_once() {
        let refresh = AtomicUsize::new(0);
        let retry = AtomicUsize::new(0);
        let value = resolve_with_recovery(
            Platform::Douyin,
            || Err(verification_error()),
            &|| false,
            || {
                refresh.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            },
            || {
                retry.fetch_add(1, Ordering::SeqCst);
                Ok(7u32)
            },
        )
        .unwrap();
        assert_eq!(value, 7);
        assert_eq!(refresh.load(Ordering::SeqCst), 1);
        assert_eq!(retry.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn other_errors_and_platforms_never_trigger_recovery() {
        let refresh = AtomicUsize::new(0);
        let error = resolve_with_recovery(
            Platform::Douyin,
            || Err(AdapterError::Offline.into()),
            &|| false,
            || {
                refresh.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            },
            || Ok(1u32),
        )
        .unwrap_err();
        assert!(error.downcast_ref::<AdapterError>() == Some(&AdapterError::Offline));
        assert_eq!(refresh.load(Ordering::SeqCst), 0);

        let error = resolve_with_recovery::<u32>(
            Platform::Bili,
            || Err(verification_error()),
            &|| false,
            || {
                refresh.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            },
            || Ok(1),
        )
        .unwrap_err();
        assert!(crate::platforms::is_verification_required(&error));
        assert_eq!(refresh.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_failed_refresh_reports_guidance_without_retrying() {
        let retry = AtomicUsize::new(0);
        let error = resolve_with_recovery::<u32>(
            Platform::Douyin,
            || Err(verification_error()),
            &|| false,
            || Ok(false),
            || {
                retry.fetch_add(1, Ordering::SeqCst);
                Ok(1)
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("抖音网页验证"), "{error}");
        assert_eq!(retry.load(Ordering::SeqCst), 0);

        let error = resolve_with_recovery::<u32>(
            Platform::Douyin,
            || Err(verification_error()),
            &|| false,
            || bail!("synthetic refresh failure"),
            || {
                retry.fetch_add(1, Ordering::SeqCst);
                Ok(1)
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("自动刷新未成功"), "{error}");
        assert_eq!(retry.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn cancellation_never_opens_a_second_attempt() {
        let refresh = AtomicUsize::new(0);
        let error = resolve_with_recovery::<u32>(
            Platform::Douyin,
            || Err(verification_error()),
            &|| true,
            || {
                refresh.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            },
            || Ok(1),
        )
        .unwrap_err();
        assert!(error.downcast_ref::<LaunchCancelled>().is_some());
        assert_eq!(refresh.load(Ordering::SeqCst), 0);

        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let retry = AtomicUsize::new(0);
        let error = resolve_with_recovery::<u32>(
            Platform::Douyin,
            || Err(verification_error()),
            &|| cancelled.load(Ordering::SeqCst),
            || {
                refresh.fetch_add(1, Ordering::SeqCst);
                cancelled.store(true, Ordering::SeqCst);
                Ok(true)
            },
            || {
                retry.fetch_add(1, Ordering::SeqCst);
                Ok(1)
            },
        )
        .unwrap_err();
        assert!(error.downcast_ref::<LaunchCancelled>().is_some());
        assert_eq!(retry.load(Ordering::SeqCst), 0);
        assert_eq!(refresh.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_second_verification_after_refresh_keeps_the_guidance_message() {
        let error = resolve_with_recovery::<u32>(
            Platform::Douyin,
            || Err(verification_error()),
            &|| false,
            || Ok(true),
            || Err(verification_error()),
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("静默刷新后抖音仍要求网页验证"),
            "{error}"
        );
    }
}

#[cfg(all(test, feature = "gui"))]
#[test]
fn incident_arms_only_after_a_successful_local_write() {
    let control = PlaybackControl::default();
    let root = tempfile::tempdir().unwrap();
    let blocked = root.path().join("blocked");
    std::fs::write(&blocked, b"file").unwrap();
    assert!(!control.record_incident(&blocked, "probe"));
    let post = || {
        control
            .0
            .trail
            .lock()
            .unwrap()
            .record(Instant::now(), None, None)
    };
    assert!(post().is_none());
    assert!(control.record_incident(root.path(), "probe"));
    let first = post().unwrap();
    let log = std::fs::read_to_string(crate::diag::log_path(root.path(), "avsync")).unwrap();
    let prefix = first.split_whitespace().next().unwrap();
    assert!(prefix.starts_with("incident=") && log.contains(prefix));
    assert!(control.record_incident(root.path(), "second"));
    assert!(!post().unwrap().starts_with(prefix));
}
