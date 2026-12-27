//! An in-memory workbench for independently owned playback sessions.
//!
//! Persistence, GUI widgets and platform cookies are not owned here. Every
//! cancellation/stop request addresses one UUID and only that launch's children.
use crate::auth::CookieVault;
use crate::core::{Player, Settings, Target};
use crate::playback::{
    self, LaunchCancelled, LaunchOutcome, PlaybackControl, PlaybackEvent, PlaybackObserver,
    RelayTelemetry,
};
use crate::playback_health::{Alert, Monitor, View};
use anyhow::{Context, Result, anyhow, bail, ensure};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver, SyncSender, TrySendError},
};
use std::thread;
use std::time::{Duration, Instant};

pub const MAX_ACTIVE_SESSIONS: usize = 16;
pub const MAX_TRACKED_SESSIONS: usize = 128;
const MONITOR_INTERVAL: Duration = Duration::from_secs(20);
/// Upper bound for waiting on the owned player/relay handles to terminate
/// during one explicit resync. Stop itself is a cooperative kill of processes
/// this manager owns, so this is a bounded wait, not a poll for a PID.
const RESYNC_STOP_TIMEOUT: Duration = Duration::from_secs(15);
const RESYNC_STOP_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Queued,
    CheckingPlayer,
    Resolving,
    WaitingForLive,
    WaitingRelay,
    StartingPlayer,
    RegisteringPlayer,
    AwaitingMedia,
    Playing,
    WaitingBroadcast,
    WaitingVerification,
    Interrupted,
    Detached,
    Stopping,
    Failed,
    Cancelled,
    Ended,
    Stopped,
}

impl SessionPhase {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Queued => "排队中",
            Self::CheckingPlayer => "检查播放器",
            Self::Resolving => "解析取流",
            Self::WaitingForLive => "等待开播",
            Self::WaitingRelay => "等待中转",
            Self::StartingPlayer => "启动播放器",
            Self::RegisteringPlayer => "绑定播放进程",
            Self::AwaitingMedia => "播放器已启动",
            Self::Playing => "播放中",
            Self::Interrupted => "中转已中断",
            Self::Detached => "已切换媒体",
            Self::WaitingBroadcast => "等待重开",
            Self::WaitingVerification => "等待网页验证",
            Self::Stopping => "正在停止",
            Self::Failed => "启动失败",
            Self::Cancelled => "已取消",
            Self::Ended => "已结束",
            Self::Stopped => "已停止",
        }
    }
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Cancelled | Self::Ended | Self::Stopped | Self::Detached
        )
    }
    pub const fn can_cancel(self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::CheckingPlayer
                | Self::Resolving
                | Self::WaitingForLive
                | Self::WaitingRelay
                | Self::StartingPlayer
                | Self::RegisteringPlayer
        )
    }
    pub const fn can_stop(self) -> bool {
        matches!(
            self,
            Self::AwaitingMedia
                | Self::Playing
                | Self::WaitingBroadcast
                | Self::WaitingVerification
                | Self::Interrupted
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRoomState {
    Live,
    Offline,
    Replay,
    Unknown,
}

impl SessionRoomState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Live => "直播中",
            Self::Offline => "已下播",
            Self::Replay => "重播中",
            Self::Unknown => "状态未知",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub id: String,
    pub target: Target,
    pub player: Player,
    pub title: String,
    pub player_pid: Option<u32>,
    pub phase: SessionPhase,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub potplayer_style_fell_back: bool,
    pub started_at: Timestamp,
    pub updated_at: Timestamp,
    pub ended_at: Option<Timestamp>,
    pub room_state: SessionRoomState,
    pub room_note: String,
    pub room_observed_at: Option<Timestamp>,
    #[serde(default)]
    pub relay: Option<RelayTelemetry>,
}

struct Entry {
    snapshot: SessionSnapshot,
    control: PlaybackControl,
    settings: Settings,
    vault: Option<CookieVault>,
    health: Monitor,
    has_played: bool,
    needs_verification: bool,
    resync_pending: bool,
    resync_attempts: u32,
}
struct State {
    entries: BTreeMap<String, Entry>,
    subscribers: Vec<SyncSender<SessionSnapshot>>,
}
struct Inner {
    state: Mutex<State>,
    launcher: Arc<dyn SessionLauncher>,
}

/// Injectable launch contract, also used by embedders and offline regression
/// tests. Production uses the same `playback::launch_controlled` as the CLI.
pub trait SessionLauncher: Send + Sync {
    fn launch(
        &self,
        target: &Target,
        player: Player,
        settings: &Settings,
        vault: Option<&CookieVault>,
        control: &PlaybackControl,
        observer: PlaybackObserver,
    ) -> Result<LaunchOutcome>;
}

struct NativeLauncher;
impl SessionLauncher for NativeLauncher {
    fn launch(
        &self,
        target: &Target,
        player: Player,
        settings: &Settings,
        vault: Option<&CookieVault>,
        control: &PlaybackControl,
        observer: PlaybackObserver,
    ) -> Result<LaunchOutcome> {
        playback::launch_controlled(target, player, settings, vault, control, observer)
    }
}

#[derive(Clone)]
pub struct SessionManager {
    inner: Arc<Inner>,
}
impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self::with_launcher(Arc::new(NativeLauncher))
    }
    pub fn with_launcher(launcher: Arc<dyn SessionLauncher>) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    entries: BTreeMap::new(),
                    subscribers: Vec::new(),
                }),
                launcher,
            }),
        }
    }

    /// Loss-tolerant notifications are hints; `snapshots` remains the source of
    /// truth if a subscriber falls behind. This never blocks a playback worker.
    pub fn subscribe(&self) -> Receiver<SessionSnapshot> {
        let (sender, receiver) = mpsc::sync_channel(128);
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.subscribers.len() >= 16 {
            state.subscribers.remove(0);
        }
        state.subscribers.push(sender);
        receiver
    }

    pub fn snapshots(&self) -> Vec<SessionSnapshot> {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut result: Vec<_> = state
            .entries
            .values()
            .map(|entry| entry.snapshot.clone())
            .collect();
        result.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        result
    }

    pub fn snapshot(&self, id: &str) -> Option<SessionSnapshot> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .entries
            .get(id)
            .map(|entry| entry.snapshot.clone())
    }

    pub fn player_metrics(&self, id: &str, force: bool) -> String {
        let (control, pid, player) = {
            let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = state.entries.get(id) else {
                return "会话已结束".into();
            };
            if entry.snapshot.phase.is_terminal() {
                return "会话已结束".into();
            }
            // The health worker already sampled the window. Never issue a
            // second synchronous Win32 query from the session page for it.
            if entry.snapshot.player == Player::PotPlayer
                && entry.snapshot.phase == SessionPhase::Playing
                && entry.snapshot.relay.is_some()
            {
                let view = entry.health.view(Instant::now());
                return match view.flow {
                    Some(r) if r.player.position.is_some() => {
                        let label = if r.player.mode == crate::playback_health::Mode::Paused {
                            "暂停"
                        } else {
                            "播放中"
                        };
                        format!(
                            "PotPlayer {label} · 播放位置 {:.1} s",
                            r.player.position.unwrap_or_default() as f64 / 1000.0
                        )
                    }
                    _ => "PotPlayer · 等待有效采样".to_owned(),
                };
            }
            (
                entry.control.clone(),
                entry.snapshot.player_pid,
                entry.snapshot.player,
            )
        };
        pid.map(|p| control.player_metrics(p, force, player))
            .unwrap_or_else(|| "等待播放器采样".into())
    }

    /// Only the overlay for this exact active mpv instance may use its hints.
    pub fn overlay_state_path(&self, id: &str, player_pid: u32) -> Option<std::path::PathBuf> {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = state.entries.get(id)?;
        let snapshot = &entry.snapshot;
        if snapshot.player != Player::Mpv
            || snapshot.player_pid != Some(player_pid)
            || !snapshot.phase.can_stop()
            || !entry.control.is_running()
            || entry.control.is_stop_requested()
        {
            return None;
        }
        entry.control.mpv_state_path()
    }

    /// Only a fresh, launcher-owned mpv session can receive this request.
    /// The player checks its PID, playlist generation and seekable range again.
    pub fn jump_live(&self, id: &str) -> Result<()> {
        let (control, pid) = {
            let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let entry = state.entries.get(id).context("未找到这场直播")?;
            let s = &entry.snapshot;
            ensure!(
                s.phase == SessionPhase::Playing
                    && s.player == Player::Mpv
                    && s.relay
                        .as_ref()
                        .is_some_and(|r| r.active_streams == 1 && r.state == "streaming"),
                "仅支持正在中转播放的 mpv 会话"
            );
            (
                entry.control.clone(),
                s.player_pid.context("播放器正在准备")?,
            )
        };
        control.jump_live(pid)
    }

    #[cfg(feature = "gui")]
    pub(crate) fn incident_control(&self, id: &str) -> Option<PlaybackControl> {
        let control = {
            let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let entry = state.entries.get(id)?;
            if !entry.snapshot.phase.can_stop() || entry.snapshot.player_pid.is_none() {
                return None;
            }
            entry.control.clone()
        };
        Some(control)
    }

    pub fn health(&self, id: &str) -> Option<View> {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = state.entries.get(id)?;
        (entry.snapshot.phase == SessionPhase::Playing).then(|| entry.health.view(Instant::now()))
    }

    pub fn dismiss_health(&self, id: &str, alert: Alert) {
        let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.get_mut(id)
            && entry.health.view(Instant::now()).alert == Some(alert)
        {
            entry.health.dismiss();
        }
    }

    pub fn launch_settings(&self, id: &str) -> Option<Settings> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .get(id)
            .map(|entry| entry.settings.clone())
    }

    /// Return immediately after scheduling a bounded asynchronous launch.
    pub fn start(
        &self,
        target: Target,
        player: Player,
        settings: Settings,
        vault: Option<CookieVault>,
    ) -> Result<String> {
        self.start_owned(target, player, settings, vault, None)
    }

    fn start_owned(
        &self,
        target: Target,
        player: Player,
        settings: Settings,
        vault: Option<CookieVault>,
        recovery: Option<Instant>,
    ) -> Result<String> {
        target.validate()?;
        settings.validate()?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let control = PlaybackControl::default();
        {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            ensure!(
                state
                    .entries
                    .values()
                    .filter(|entry| !entry.snapshot.phase.is_terminal())
                    .count()
                    < MAX_ACTIVE_SESSIONS,
                "正在运行或启动的会话过多，请先取消或停止部分会话"
            );
            while state.entries.len() >= MAX_TRACKED_SESSIONS {
                let oldest = state
                    .entries
                    .values()
                    .filter(|entry| entry.snapshot.phase.is_terminal() && !entry.resync_pending)
                    .min_by_key(|entry| entry.snapshot.started_at)
                    .map(|entry| entry.snapshot.id.clone());
                if let Some(oldest) = oldest {
                    state.entries.remove(&oldest);
                } else {
                    bail!("会话列表已满");
                }
            }
            let now = Timestamp::now();
            let snapshot = SessionSnapshot {
                id: id.clone(),
                target: target.clone(),
                player,
                title: format!("{} · {}", target.platform.label(), target.room),
                player_pid: None,
                phase: SessionPhase::Queued,
                error: None,
                potplayer_style_fell_back: false,
                started_at: now,
                updated_at: now,
                ended_at: None,
                room_state: SessionRoomState::Unknown,
                room_note: String::new(),
                room_observed_at: None,
                relay: None,
            };
            state.entries.insert(
                id.clone(),
                Entry {
                    snapshot: snapshot.clone(),
                    control: control.clone(),
                    settings: settings.clone(),
                    vault: vault.clone(),
                    health: recovery.map(Monitor::replacement).unwrap_or_default(),
                    has_played: false,
                    needs_verification: false,
                    resync_pending: false,
                    resync_attempts: 0,
                },
            );
            broadcast(&mut state, &snapshot);
        }
        let manager = self.clone();
        let worker_id = id.clone();
        let observer_manager = self.clone();
        let observer_id = id.clone();
        let observer: PlaybackObserver =
            Arc::new(move |event| observer_manager.on_playback(&observer_id, event));
        let worker = thread::Builder::new()
            .name("playback-session".into())
            .spawn(move || {
                let launched = manager.inner.launcher.launch(
                    &target,
                    player,
                    &settings,
                    vault.as_ref(),
                    &control,
                    observer,
                );
                match launched {
                    Ok(_) => {
                        if settings.playback.monitor_room_state {
                            manager.monitor_room(&worker_id, target, vault);
                        }
                    }
                    Err(error) => {
                        manager.launch_failed(&worker_id, error, control.is_start_cancelled())
                    }
                }
            });
        if let Err(error) = worker {
            self.launch_failed(&id, error.into(), false);
            return Err(anyhow!("无法启动会话线程"));
        }
        Ok(id)
    }

    pub fn cancel_start(&self, id: &str) -> Result<()> {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entry = state
            .entries
            .get_mut(id)
            .ok_or_else(|| anyhow!("找不到这个观看会话"))?;
        ensure!(
            entry.snapshot.phase.can_cancel(),
            "会话已开始播放或结束；播放中请使用停止"
        );
        ensure!(
            entry.control.cancel_start(),
            "会话刚刚开始播放，请刷新后使用停止"
        );
        entry.snapshot.phase = SessionPhase::Cancelled;
        entry.snapshot.updated_at = Timestamp::now();
        entry.snapshot.ended_at = Some(entry.snapshot.updated_at);
        let snapshot = entry.snapshot.clone();
        broadcast(&mut state, &snapshot);
        Ok(())
    }

    pub fn stop(&self, id: &str) -> Result<()> {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entry = state
            .entries
            .get_mut(id)
            .ok_or_else(|| anyhow!("找不到这个观看会话"))?;
        ensure!(
            entry.snapshot.phase.can_stop(),
            "会话当前未在播放；启动中请使用取消"
        );
        entry.control.stop();
        entry.snapshot.phase = SessionPhase::Stopping;
        entry.snapshot.updated_at = Timestamp::now();
        let snapshot = entry.snapshot.clone();
        broadcast(&mut state, &snapshot);
        Ok(())
    }

    /// One explicit recovery operation. Wait for this manager's owned player
    /// and relay handles to terminate before opening an unchanged new session.
    /// No PID lookup, global player message or periodic reset is used.
    ///
    /// The wait is bounded (RESYNC_STOP_TIMEOUT). On timeout the old row keeps
    /// its real Stopping phase and records a diagnosable error; a later retry is
    /// only possible after that stop actually completes, so no duplicate player
    /// can be spawned while the old one may still be alive.
    pub fn resync(&self, id: &str) -> Result<()> {
        self.resync_checked(id, None, false)
    }

    #[cfg(feature = "gui")]
    pub(crate) fn douyin_verification_needed(&self, id: &str) -> bool {
        let state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.get(id).is_some_and(|entry| {
            entry.snapshot.target.platform == crate::core::Platform::Douyin
                && !entry.resync_pending
                && (entry.snapshot.phase == SessionPhase::WaitingVerification
                    || (entry.snapshot.phase == SessionPhase::Failed && entry.needs_verification))
        })
    }

    #[cfg(feature = "gui")]
    pub(crate) fn resync_after_verification(&self, id: &str) -> Result<()> {
        self.resync_checked(id, None, true)
    }

    /// A painted prompt can outlive the evidence, the media, or the session.
    /// Recheck its exact incident under the same lock that claims the stop.
    pub fn recover(&self, id: &str, alert: Alert) -> Result<()> {
        self.resync_checked(id, Some(alert), false)
    }

    fn resync_checked(&self, id: &str, alert: Option<Alert>, verification: bool) -> Result<()> {
        let requested = Instant::now();
        let (target, player, settings, vault, control, attempt) = {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let entry = state
                .entries
                .get_mut(id)
                .ok_or_else(|| anyhow!("找不到这个观看会话"))?;
            ensure!(entry.snapshot.phase.can_stop(), "该会话当前不能重新同步");
            ensure!(!entry.resync_pending, "该会话已经在重新同步");
            if verification {
                ensure!(
                    entry.snapshot.phase == SessionPhase::WaitingVerification
                        && entry.snapshot.target.platform == crate::core::Platform::Douyin,
                    "播放状态已经变化，保留当前会话"
                );
            }
            if let Some(alert) = alert {
                ensure!(
                    entry.snapshot.phase == SessionPhase::Playing
                        && entry.health.view(Instant::now()).alert == Some(alert),
                    "播放状态已变化，未重开会话"
                );
            }
            entry.resync_pending = true;
            entry.resync_attempts = entry.resync_attempts.saturating_add(1);
            let attempt = entry.resync_attempts;
            let spec = (
                entry.snapshot.target.clone(),
                entry.snapshot.player,
                entry.settings.clone(),
                entry.vault.clone(),
                entry.control.clone(),
                attempt,
            );
            entry.control.stop();
            entry.snapshot.phase = SessionPhase::Stopping;
            entry.snapshot.room_note =
                "正在停止本会话，随后保留原选项重新打开以恢复同步；会短暂停顿".into();
            entry.snapshot.updated_at = Timestamp::now();
            let snapshot = entry.snapshot.clone();
            broadcast(&mut state, &snapshot);
            spec
        };
        let manager = self.clone();
        let old_id = id.to_owned();
        let spawned = thread::Builder::new()
            .name("session-explicit-resync".into())
            .spawn(move || {
                let deadline = Instant::now() + RESYNC_STOP_TIMEOUT;
                let stop_complete = || control.has_finished()
                    && manager.snapshot(&old_id).is_none_or(|row| row.phase.is_terminal());
                while !stop_complete() && Instant::now() < deadline {
                    thread::sleep(RESYNC_STOP_POLL);
                }
                let stopped = stop_complete();
                let result = if manager.snapshot(&old_id).is_some_and(|s| s.phase == SessionPhase::Detached) {
                    Err(anyhow!("播放器已切换媒体，已取消重新同步"))
                } else if stopped {
                    manager.start_owned(target, player, settings, vault, Some(requested))
                } else {
                    Err(anyhow!(
                        "旧播放器尚未确认退出（等待 {} 秒），本次未打开重复会话；停止完成后可重新打开",
                        RESYNC_STOP_TIMEOUT.as_secs()
                    ))
                };
                let mut state = manager
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let Some(entry) = state.entries.get_mut(&old_id) else {
                    return;
                };
                entry.resync_pending = false;
                match result {
                    Ok(_) => {
                        // The old row is left terminal (the stop event sets Stopped);
                        // point the operator at the replacement session without
                        // hiding the fact that content was interrupted.
                        entry.snapshot.error = None;
                        entry.snapshot.room_note = format!(
                            "已安排新的观看会话（第 {attempt} 次重新同步），原会话已停止；启动结果请查看新会话"
                        );
                        entry.snapshot.updated_at = Timestamp::now();
                        let snapshot = entry.snapshot.clone();
                        broadcast(&mut state, &snapshot);
                    }
                    Err(error) => {
                        entry.snapshot.error =
                            Some(bounded_text(&format!("重新同步未完成：{error}"), 512));
                        entry.snapshot.updated_at = Timestamp::now();
                        let snapshot = entry.snapshot.clone();
                        broadcast(&mut state, &snapshot);
                    }
                }
            });
        if spawned.is_err() {
            let mut state = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = state.entries.get_mut(id) {
                entry.resync_pending = false;
                entry.snapshot.error =
                    Some("无法安排重新同步，请等待旧会话停止后手动重新打开".into());
                entry.snapshot.room_note = "本次未能安排重新同步；旧会话仍按停止请求退出".into();
                entry.snapshot.updated_at = Timestamp::now();
                let snapshot = entry.snapshot.clone();
                broadcast(&mut state, &snapshot);
            }
            bail!("无法安排重新同步，请等待旧会话停止后手动重新打开");
        }
        Ok(())
    }

    /// Never removes or stops a live session; it only clears finished rows.
    pub fn clear_finished(&self) -> usize {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let before = state.entries.len();
        state
            .entries
            .retain(|_, entry| !entry.snapshot.phase.is_terminal() || entry.resync_pending);
        before - state.entries.len()
    }

    pub fn update_room_status(
        &self,
        id: &str,
        room_state: SessionRoomState,
        title: Option<String>,
        note: String,
    ) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(entry) = state.entries.get_mut(id) else {
            return;
        };
        if entry.snapshot.phase.is_terminal() || entry.snapshot.phase == SessionPhase::Stopping {
            return;
        }
        if room_state == SessionRoomState::Offline {
            entry.health.invalidate();
        }
        entry.snapshot.room_state = room_state;
        entry.snapshot.room_note = bounded_text(&note, 256);
        if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
            entry.snapshot.title = bounded_text(&title, 512);
        }
        entry.snapshot.room_observed_at = Some(Timestamp::now());
        entry.snapshot.updated_at = Timestamp::now();
        let snapshot = entry.snapshot.clone();
        broadcast(&mut state, &snapshot);
    }

    fn on_playback(&self, id: &str, event: PlaybackEvent) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(entry) = state.entries.get_mut(id) else {
            return;
        };
        if entry.snapshot.phase.is_terminal() {
            return;
        }
        // A statistics request or room check can finish after Stop was pressed.
        // Only the owner completion event may leave Stopping; stale telemetry
        // must not re-enable Stop/Resync or replace the pending-operation note.
        if entry.snapshot.phase == SessionPhase::Stopping
            && !matches!(
                &event,
                PlaybackEvent::Stopped
                    | PlaybackEvent::Ended { .. }
                    | PlaybackEvent::Detached { .. }
            )
        {
            return;
        }
        match event {
            PlaybackEvent::CheckingPlayer => entry.snapshot.phase = SessionPhase::CheckingPlayer,
            PlaybackEvent::PotPlayerStyleFallback => {
                entry.snapshot.potplayer_style_fell_back = true
            }
            PlaybackEvent::Resolving => entry.snapshot.phase = SessionPhase::Resolving,
            PlaybackEvent::RoomObserved {
                state: observed,
                title,
                note,
            } => {
                entry.snapshot.room_state = match observed {
                    crate::room_state::RoomState::Live => SessionRoomState::Live,
                    crate::room_state::RoomState::Offline => SessionRoomState::Offline,
                    crate::room_state::RoomState::Replay => SessionRoomState::Replay,
                    crate::room_state::RoomState::Unknown => SessionRoomState::Unknown,
                };
                if entry.snapshot.room_state == SessionRoomState::Offline {
                    entry.health.invalidate();
                }
                entry.snapshot.room_note = bounded_text(&note, 256);
                entry.snapshot.room_observed_at = Some(Timestamp::now());
                if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
                    entry.snapshot.title = bounded_text(&title, 512);
                }
            }
            PlaybackEvent::WaitingForLive { note } => {
                entry.snapshot.phase = SessionPhase::WaitingForLive;
                entry.snapshot.room_state = SessionRoomState::Offline;
                entry.snapshot.room_note = bounded_text(&note, 256);
            }
            PlaybackEvent::WaitingRelay => entry.snapshot.phase = SessionPhase::WaitingRelay,
            PlaybackEvent::StartingPlayer => entry.snapshot.phase = SessionPhase::StartingPlayer,
            PlaybackEvent::RegisteringPlayer => {
                entry.snapshot.phase = SessionPhase::RegisteringPlayer
            }
            PlaybackEvent::PlayerStarted { title, player_pid } => {
                if player_pid == 0 || entry.snapshot.player_pid.is_some() {
                    return;
                }
                entry.snapshot.phase = SessionPhase::AwaitingMedia;
                entry.snapshot.player_pid = Some(player_pid);
                entry.snapshot.title = bounded_text(&title, 512);
            }
            PlaybackEvent::Detached { player_pid } => {
                if entry.snapshot.player != Player::Mpv
                    || entry.snapshot.player_pid != Some(player_pid)
                {
                    return;
                }
                entry.snapshot.phase = SessionPhase::Detached;
                entry.snapshot.error = None;
                entry.snapshot.relay = None;
                entry.snapshot.room_state = SessionRoomState::Unknown;
                entry.snapshot.room_note = "播放器已切换媒体，原直播会话结束".into();
            }
            PlaybackEvent::PlayerTitle { title } => {
                entry.snapshot.title = bounded_text(&title, 512);
            }
            PlaybackEvent::Playing { title, player_pid } => {
                // A retry creates a separate session. A stale confirmation
                // cannot rebind this one, mark it played or write history.
                if player_pid == 0
                    || entry
                        .snapshot
                        .player_pid
                        .is_some_and(|pid| pid != player_pid)
                {
                    return;
                }
                entry.has_played = true;
                if entry.snapshot.phase != SessionPhase::Interrupted {
                    entry.snapshot.phase = SessionPhase::Playing;
                }
                if entry.snapshot.player_pid.replace(player_pid).is_none() {
                    entry.snapshot.title = bounded_text(&title, 512);
                }
            }
            PlaybackEvent::HealthSample { player_pid, sample } => {
                if entry.snapshot.phase != SessionPhase::Playing
                    || entry.snapshot.room_state == SessionRoomState::Offline
                    || entry.snapshot.player_pid != Some(player_pid)
                {
                    entry.health.invalidate();
                    return;
                }
                let report = entry
                    .health
                    .observe(entry.snapshot.player, Instant::now(), sample);
                drop(state);
                if let Some(line) = report {
                    crate::diag::log(
                        "playback-health",
                        crate::diag::Level::Info,
                        &format!("session={id} {line}"),
                    );
                }
                return;
            }
            PlaybackEvent::RelayStatistics { telemetry } => {
                if telemetry.state == "waiting" {
                    if entry.snapshot.player_pid.is_some()
                        && matches!(
                            entry.snapshot.phase,
                            SessionPhase::AwaitingMedia
                                | SessionPhase::Playing
                                | SessionPhase::WaitingBroadcast
                                | SessionPhase::WaitingVerification
                        )
                    {
                        entry.snapshot.phase =
                            if telemetry.waiting_state.as_deref() == Some("verification") {
                                SessionPhase::WaitingVerification
                            } else {
                                SessionPhase::WaitingBroadcast
                            };
                    }
                    match telemetry.waiting_state.as_deref() {
                        Some("verification") => {
                            entry.snapshot.room_state = SessionRoomState::Unknown;
                            entry.snapshot.room_note =
                                "请到账号页完成抖音网页验证，中转会继续重试".into();
                        }
                        Some("offline") => {
                            entry.snapshot.room_state = SessionRoomState::Offline;
                            entry.snapshot.room_note = "已下播，中转保留连接等待重开".into();
                        }
                        Some("replay_unavailable") => {
                            entry.snapshot.room_state = SessionRoomState::Replay;
                            entry.snapshot.room_note =
                                "平台正在重播，等待可用重播流或重新开播".into();
                        }
                        _ => (),
                    }
                    entry.snapshot.room_observed_at = Some(Timestamp::now());
                } else if telemetry.state == "streaming" {
                    let active_phase = if entry.has_played {
                        SessionPhase::Playing
                    } else {
                        SessionPhase::AwaitingMedia
                    };
                    if matches!(
                        entry.snapshot.phase,
                        SessionPhase::WaitingBroadcast | SessionPhase::WaitingVerification
                    ) {
                        entry.snapshot.phase = active_phase;
                        entry.snapshot.room_state = SessionRoomState::Unknown;
                        entry.snapshot.room_note = "媒体已恢复，等待确认直播或重播状态".into();
                    }
                    // Media recovered: clear a transient relay/policy error that
                    // this same session raised, but never hide a different one.
                    let recoverable = entry.snapshot.error.as_deref().is_some_and(|error| {
                        error.starts_with("中转连接") || error.starts_with("媒体地址被中继策略拒绝")
                    });
                    if entry.snapshot.phase == SessionPhase::Interrupted && recoverable {
                        entry.snapshot.phase = active_phase;
                        entry.snapshot.error = None;
                    }
                } else if telemetry.state == "exhausted"
                    && entry.snapshot.player_pid.is_some()
                    && matches!(
                        entry.snapshot.phase,
                        SessionPhase::AwaitingMedia | SessionPhase::Playing
                    )
                {
                    entry.snapshot.phase = SessionPhase::Interrupted;
                    entry.snapshot.error =
                        Some("中转连接的连续失败预算已耗尽，等待播放器重连或手动重试".into());
                } else if telemetry.state == "policy_rejected"
                    && entry.snapshot.player_pid.is_some()
                    && matches!(
                        entry.snapshot.phase,
                        SessionPhase::AwaitingMedia
                            | SessionPhase::Playing
                            | SessionPhase::WaitingBroadcast
                            | SessionPhase::WaitingVerification
                            | SessionPhase::Interrupted
                    )
                {
                    // The relay now records the redacted rule/stage/host/status of
                    // the refused media hop; surface it instead of the old opaque
                    // "upstream redirect is not an approved public CDN" line.
                    let detail = telemetry
                        .last_policy_reject
                        .as_ref()
                        .map(|reject| {
                            let host = reject.host.as_deref().unwrap_or("未知主机");
                            let status = reject
                                .status
                                .map(|status| format!(" HTTP {status}"))
                                .unwrap_or_default();
                            format!("{} / {} / host={host}{status}", reject.rule, reject.stage)
                        })
                        .unwrap_or_else(|| "原因未知".into());
                    entry.snapshot.phase = SessionPhase::Interrupted;
                    entry.snapshot.error = Some(bounded_text(
                        &format!(
                            "媒体地址被中继策略拒绝（{detail}）；可稍后重试或使用一次重新同步"
                        ),
                        512,
                    ));
                }
                entry.snapshot.relay = Some(telemetry);
            }
            PlaybackEvent::RelayExited { exit_code } => {
                entry.snapshot.phase = SessionPhase::Interrupted;
                entry.snapshot.error = Some(format!(
                    "中转进程已退出（{}），播放器窗口保留，可停止后重试",
                    exit_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "状态未知".into())
                ));
            }
            PlaybackEvent::Ended { exit_code } => {
                entry.snapshot.phase = SessionPhase::Ended;
                if let Some(code) = exit_code.filter(|code| *code != 0) {
                    if entry.has_played {
                        entry.snapshot.error = Some(format!("播放器已退出，退出码 {code}"));
                    } else {
                        entry.snapshot.phase = SessionPhase::Failed;
                        entry.snapshot.error =
                            Some(format!("播放器在确认播放前退出，退出码 {code}"));
                    }
                }
            }
            PlaybackEvent::Stopped => entry.snapshot.phase = SessionPhase::Stopped,
        }
        if entry.snapshot.phase != SessionPhase::Playing {
            entry.health.invalidate();
        }
        entry.snapshot.updated_at = Timestamp::now();
        if entry.snapshot.phase.is_terminal() {
            entry.snapshot.ended_at = Some(entry.snapshot.updated_at);
        }
        let snapshot = entry.snapshot.clone();
        broadcast(&mut state, &snapshot);
    }

    fn launch_failed(&self, id: &str, error: anyhow::Error, cancelled: bool) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(entry) = state.entries.get_mut(id) else {
            return;
        };
        if entry.snapshot.phase.is_terminal() {
            return;
        }
        if cancelled || error.downcast_ref::<LaunchCancelled>().is_some() {
            entry.snapshot.phase = SessionPhase::Cancelled;
        } else {
            entry.snapshot.phase = SessionPhase::Failed;
            entry.needs_verification = crate::platforms::is_verification_required(&error);
            entry.snapshot.error = Some(bounded_text(&format!("{error:#}"), 512));
        }
        entry.snapshot.updated_at = Timestamp::now();
        entry.snapshot.ended_at = Some(entry.snapshot.updated_at);
        let snapshot = entry.snapshot.clone();
        broadcast(&mut state, &snapshot);
    }

    fn monitor_room(&self, id: &str, target: Target, vault: Option<CookieVault>) {
        let mut next = Instant::now() + MONITOR_INTERVAL;
        loop {
            let Some(snapshot) = self.snapshot(id) else {
                return;
            };
            if snapshot.phase.is_terminal() || snapshot.phase == SessionPhase::Stopping {
                return;
            }
            if Instant::now() < next {
                thread::sleep(Duration::from_millis(100));
                continue;
            }
            match crate::room_state::check(&target, vault.as_ref()) {
                Ok(observation) => {
                    let state = match observation.state {
                        crate::room_state::RoomState::Live => SessionRoomState::Live,
                        crate::room_state::RoomState::Offline => SessionRoomState::Offline,
                        crate::room_state::RoomState::Replay => SessionRoomState::Replay,
                        crate::room_state::RoomState::Unknown => SessionRoomState::Unknown,
                    };
                    self.update_room_status(id, state, observation.title, observation.note);
                }
                Err(_) => self.update_room_status(
                    id,
                    SessionRoomState::Unknown,
                    None,
                    "平台状态暂时无法确认；当前播放不受影响".into(),
                ),
            }
            next = Instant::now() + MONITOR_INTERVAL;
        }
    }
}

fn bounded_text(text: &str, max: usize) -> String {
    text.chars()
        .filter(|character| !character.is_control() || *character == '\n')
        .take(max)
        .collect()
}
fn broadcast(state: &mut State, snapshot: &SessionSnapshot) {
    state
        .subscribers
        .retain(|sender| match sender.try_send(snapshot.clone()) {
            Ok(()) | Err(TrySendError::Full(_)) => true,
            Err(TrySendError::Disconnected(_)) => false,
        });
}

#[cfg(test)]
pub(crate) mod recovery_tests {
    use super::*;
    use crate::playback_health::{Mode, Reading, Sample};
    use crate::relay::RelayConnectionState;
    struct Synthetic;
    impl SessionLauncher for Synthetic {
        fn launch(
            &self,
            _: &Target,
            _: Player,
            _: &Settings,
            _: Option<&CookieVault>,
            control: &PlaybackControl,
            observer: PlaybackObserver,
        ) -> Result<LaunchOutcome> {
            observer(PlaybackEvent::Playing {
                title: "fixture".into(),
                player_pid: 71,
            });
            let owner = control.clone();
            thread::spawn(move || {
                while !owner.is_stop_requested() {
                    thread::sleep(Duration::from_millis(2));
                }
                owner.finish();
                observer(PlaybackEvent::Stopped);
            });
            Ok(LaunchOutcome {
                title: "fixture".into(),
                player_pid: 71,
            })
        }
    }

    fn seed(m: &SessionManager, id: &str) -> Alert {
        let mut state = m.inner.state.lock().unwrap();
        let entry = state.entries.get_mut(id).unwrap();
        let end = Instant::now();
        for s in (0..=30).step_by(2) {
            let reading = Reading {
                connection: 5,
                state: if s == 6 {
                    RelayConnectionState::Retrying
                } else {
                    RelayConnectionState::Streaming
                },
                reason: None,
                video: s * 25,
                bytes: s * 1024,
                video_age_ms: Some(if s == 6 { 5000 } else { 0 }),
                write_age_ms: Some(0),
                writing_ms: None,
                max_write_ms: 2,
                timeouts: 0,
                player: Sample {
                    position: Some(s.min(8) * 1000),
                    mode: if s >= 8 { Mode::Paused } else { Mode::Running },
                    ..Default::default()
                },
            };
            entry.health.observe(
                entry.snapshot.player,
                end - Duration::from_secs(30 - s),
                Some(reading),
            );
        }
        entry.health.view(end).alert.unwrap()
    }

    fn wait_for(mut ok: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    #[cfg(feature = "gui")]
    fn delayed_playing_event_cannot_claim_another_player() {
        let (m, id, _) = alert_fixture();
        let before = m.snapshot(&id).unwrap();
        for event in [
            PlaybackEvent::PlayerStarted {
                title: "late".into(),
                player_pid: 72,
            },
            PlaybackEvent::Playing {
                title: "late".into(),
                player_pid: 72,
            },
        ] {
            m.on_playback(&id, event);
            let row = m.snapshot(&id).unwrap();
            assert_eq!(row.player_pid, before.player_pid);
            assert_eq!(row.title, before.title);
            assert_eq!(row.phase, SessionPhase::Playing);
            assert!(m.health(&id).unwrap().alert.is_some());
        }
        m.stop(&id).unwrap();
        wait_for(|| m.snapshot(&id).unwrap().phase.is_terminal());
    }

    #[test]
    #[cfg(feature = "gui")]
    fn headless_fixture_is_usable() {
        let (m, id, _) = alert_fixture();
        assert!(m.health(&id).unwrap().alert.is_some());
        m.stop(&id).unwrap();
        wait_for(|| m.snapshot(&id).unwrap().phase.is_terminal());
    }

    #[cfg(feature = "gui")]
    pub(crate) fn alert_fixture() -> (SessionManager, String, Alert) {
        let m = SessionManager::with_launcher(Arc::new(Synthetic));
        let mut settings = Settings::default();
        settings.playback.monitor_room_state = false;
        settings.overlay.enabled = false;
        let id = m
            .start(
                Target::parse("huya:synthetic").unwrap(),
                Player::PotPlayer,
                settings,
                None,
            )
            .unwrap();
        wait_for(|| m.snapshot(&id).unwrap().phase == SessionPhase::Playing);
        m.on_playback(
            &id,
            PlaybackEvent::RelayStatistics {
                telemetry: RelayTelemetry {
                    state: "streaming".into(),
                    ..Default::default()
                },
            },
        );
        let alert = seed(&m, &id);
        (m, id, alert)
    }

    #[test]
    fn recovery_claims_only_a_live_incident_and_preserves_options() {
        let m = SessionManager::with_launcher(Arc::new(Synthetic));
        let mut settings = Settings::default();
        settings.playback.monitor_room_state = false;
        settings.playback.buffer_mode = crate::core::BufferMode::Stable;
        let start = |room: &str| {
            m.start(
                Target::parse(room).unwrap(),
                Player::PotPlayer,
                settings.clone(),
                None,
            )
            .unwrap()
        };
        let a = start("huya:synthetic");
        let b = start("huya:other");
        wait_for(|| {
            m.snapshots()
                .iter()
                .all(|s| s.phase == SessionPhase::Playing)
        });
        let first = seed(&m, &a);
        let second = seed(&m, &b);
        assert!(m.recover(&b, first).is_err());
        m.dismiss_health(&b, second);
        assert!(m.recover(&b, second).is_err());
        assert!(m.recover(&a, first).is_ok());
        assert!(m.recover(&a, first).is_err());
        wait_for(|| {
            m.snapshots()
                .iter()
                .any(|s| s.id != a && s.id != b && s.phase == SessionPhase::Playing)
        });
        assert_eq!(m.snapshots().len(), 3);
        let new = m
            .snapshots()
            .into_iter()
            .find(|s| s.id != a && s.id != b)
            .unwrap();
        assert_eq!(new.player, Player::PotPlayer);
        assert_eq!(new.target, m.snapshot(&a).unwrap().target);
        assert_eq!(
            m.launch_settings(&new.id).unwrap().playback.buffer_mode,
            settings.playback.buffer_mode
        );
        assert_eq!(m.snapshot(&b).unwrap().phase, SessionPhase::Playing);
        m.stop(&new.id).unwrap();
        m.stop(&b).unwrap();
        wait_for(|| m.snapshots().iter().all(|s| s.phase.is_terminal()));
    }

    #[test]
    fn old_pid_missing_sample_or_wait_for_live_revokes_button() {
        for event in [
            PlaybackEvent::HealthSample {
                player_pid: 70,
                sample: None,
            },
            PlaybackEvent::HealthSample {
                player_pid: 71,
                sample: None,
            },
            PlaybackEvent::RelayStatistics {
                telemetry: RelayTelemetry {
                    state: "waiting".into(),
                    waiting_state: Some("verification".into()),
                    ..Default::default()
                },
            },
        ] {
            let m = SessionManager::with_launcher(Arc::new(Synthetic));
            let mut settings = Settings::default();
            settings.playback.monitor_room_state = false;
            let id = m
                .start(
                    Target::parse("huya:synthetic").unwrap(),
                    Player::PotPlayer,
                    settings,
                    None,
                )
                .unwrap();
            wait_for(|| m.snapshot(&id).unwrap().phase == SessionPhase::Playing);
            let alert = seed(&m, &id);
            m.on_playback(&id, event);
            assert!(m.recover(&id, alert).is_err());
            m.stop(&id).unwrap();
            wait_for(|| m.snapshot(&id).unwrap().phase.is_terminal());
        }
    }
}
