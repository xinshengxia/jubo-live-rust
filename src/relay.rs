//! Loopback-only HTTP/FLV relay with bounded connections and reconnect framing.

use crate::core::ResolvedStream;
use crate::diag;
use crate::flv::{self, ReconnectTimeline};
use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

mod keyframe;
mod prefetch;
pub use prefetch::PrefetchMode;

pub trait StreamResolver: Send + Sync {
    /// Implementations must bound their own network operations.
    fn resolve(&self) -> Result<ResolvedStream>;

    fn resolve_cancellable(&self, cancelled: &AtomicBool) -> Result<ResolvedStream> {
        anyhow::ensure!(
            !cancelled.load(Ordering::Acquire),
            "upstream resolution cancelled"
        );
        self.resolve()
    }

    /// Drop a cached address that just failed to deliver playable media.
    fn discard_failed_stream(&self, _stream: &ResolvedStream) {}
}

impl<F> StreamResolver for F
where
    F: Fn() -> Result<ResolvedStream> + Send + Sync,
{
    fn resolve(&self) -> Result<ResolvedStream> {
        self()
    }
}

#[derive(Clone, Debug)]
pub struct RelayConfig {
    pub bind: SocketAddr,
    pub token: String,
    pub max_connections: usize,
    pub idle_timeout: Duration,
    pub request_timeout: Duration,
    pub upstream_timeout: Duration,
    pub write_timeout: Duration,
    pub retry_delay: Duration,
    /// Maximum consecutive unproductive reconnects, not a lifetime limit.
    /// Zero explicitly disables reconnection after the first upstream attempt.
    pub max_reconnects: usize,
    /// Test harnesses only. The CLI must never expose this switch.
    pub allow_loopback_fixture: bool,
    /// Launcher-owned relays require a player registration before this deadline.
    /// The registered process handle lives in the relay, independently of the GUI.
    pub require_player_registration: bool,
    pub player_registration_timeout: Duration,
    /// Explicit opt-in from a launcher with a freshly resolved initial stream.
    pub prefetch: Option<PrefetchMode>,
    /// Component log directory for the bounded, redacted relay diagnostics.
    /// Tests pass an explicit tempdir; the launcher initialises the global diag
    /// directory in the relay child process, so None then falls back to diag::log.
    pub log_dir: Option<PathBuf>,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            token: String::new(),
            max_connections: 8,
            idle_timeout: Duration::from_secs(180),
            request_timeout: Duration::from_secs(5),
            upstream_timeout: Duration::from_secs(5),
            // The legacy launcher used a 15 s send timeout. A live player
            // (PotPlayer) can stop reading for a few seconds while it rebuilds
            // its own cache; a shorter timeout turned that pause into a closed
            // connection, a fresh upstream request and a visible re-buffer.
            write_timeout: Duration::from_secs(15),
            retry_delay: Duration::from_secs(1),
            max_reconnects: 500,
            allow_loopback_fixture: false,
            require_player_registration: false,
            player_registration_timeout: Duration::from_secs(15),
            prefetch: None,
            log_dir: None,
        }
    }
}

/// Component name used by the bounded diagnostic log for relay events.
const RELAY_LOG_COMPONENT: &str = "relay";

/// Writes one relay diagnostic line: explicit directory when given (tests,
/// launcher child), otherwise the process-global diag directory when initialised.
fn relay_log(log_dir: Option<&Path>, level: diag::Level, message: &str) {
    match log_dir {
        Some(directory) => {
            let _ = diag::append(directory, RELAY_LOG_COMPONENT, level, message);
        }
        None => diag::log(RELAY_LOG_COMPONENT, level, message),
    }
}

pub struct RelayServer {
    listener: TcpListener,
    config: RelayConfig,
    resolver: Arc<dyn StreamResolver>,
    player_lifetime: Arc<PlayerLifetime>,
    statistics: Arc<Mutex<RelayStatistics>>,
}

/// These recovery thresholds count only complete, forwarded audio/video media
/// tags. FLV/script headers, duplicate overlap and a successful HTTP status alone
/// cannot clear the consecutive-failure budget.
pub const STABLE_MEDIA_TAGS: u64 = 24;
pub const STABLE_MEDIA_BYTES: u64 = 8 * 1024;
pub const STABLE_MEDIA_SPAN_MS: u32 = 1_000;
const MIN_RETRY_DELAY: Duration = Duration::from_millis(5);
/// A CDN segment that ended after forwarding stable media is a normal boundary
/// (huya rotates short responses). Reconnect promptly instead of leaving the
/// player without media for the whole failure backoff; duplicate overlap is
/// trimmed by the reconnect timeline either way.
const MEDIA_SEGMENT_RETRY_DELAY: Duration = Duration::from_millis(150);
const MEDIA_PROGRESS_TIMEOUT: Duration = Duration::from_secs(12);
const RECENT_CONNECTIONS: usize = 8;
/// Upstream response bytes are copied through this buffer once. Without it the
/// blocking reqwest Response reader was entered once per 1-11 byte header read,
/// which dominated per-tag cost on Windows loopback (see notes/perf-optimizations.md).
const UPSTREAM_READ_BUFFER: usize = 64 * 1024;
/// A closed player is detected by the next media write immediately; this poll is
/// only a backstop for a stalled upstream, so it need not run per forwarded tag.
const PLAYER_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Framing buffers at or below this size are recycled across tags. A rare larger
/// tag is released instead of pinning its allocation for the connection lifetime.
const TAG_RECYCLE_LIMIT: usize = 1024 * 1024;
/// Forwarded tags are coalesced into this many bytes before one player write.
/// Flush before the next incomplete tag would require another upstream read.
const WRITE_BATCH_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayConnectionState {
    Connecting,
    Streaming,
    Retrying,
    Waiting,
    Ended,
    Exhausted,
    PolicyRejected,
    PlayerDisconnected,
    WriteFailed,
}

impl RelayConnectionState {
    fn label(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Streaming => "streaming",
            Self::Retrying => "retrying",
            Self::Waiting => "waiting",
            Self::Ended => "ended",
            Self::Exhausted => "exhausted",
            Self::PolicyRejected => "policy_rejected",
            Self::PlayerDisconnected => "player_disconnected",
            Self::WriteFailed => "write_failed",
        }
    }

    fn active(self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::Streaming | Self::Retrying | Self::Waiting
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayFailure {
    ResolveFailed,
    ConnectFailed,
    InvalidFlv,
    ReadFailed,
    MediaNotAdvancing,
    UpstreamEof,
    RetryBudgetExhausted,
    UpstreamPolicyRejected,
    PlayerDisconnected,
    PlayerWriteFailed,
}

impl RelayFailure {
    pub fn label(self) -> &'static str {
        match self {
            Self::ResolveFailed => "resolve_failed",
            Self::ConnectFailed => "connect_failed",
            Self::InvalidFlv => "invalid_flv",
            Self::ReadFailed => "read_failed",
            Self::MediaNotAdvancing => "media_not_advancing",
            Self::UpstreamEof => "upstream_eof",
            Self::RetryBudgetExhausted => "retry_budget_exhausted",
            Self::UpstreamPolicyRejected => "upstream_policy_rejected",
            Self::PlayerDisconnected => "player_disconnected",
            Self::PlayerWriteFailed => "player_write_failed",
        }
    }
}

/// Why one upstream media URL was refused. Bounded and redacted: a rule id, the
/// pipeline stage, the sanitized hostname and the HTTP status only. Never the
/// signed URL, its query parameters, request headers or a Cookie.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRejectDiagnostics {
    pub rule: String,
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

/// Monotonic timestamps stay inside the relay. Only elapsed milliseconds and
/// counters cross the status socket; sampling never waits for a blocked writer.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FlowTiming {
    pub video_tags: u64,
    /// Latest accepted AVC presentation timestamp on the outgoing FLV clock.
    pub video_pts_ms: Option<u32>,
    pub video_epoch: u64,
    pub first_keyframe_ms: Option<u64>,
    pub first_media_write_ms: Option<u64>,
    pub video_age_ms: Option<u64>,
    pub write_age_ms: Option<u64>,
    pub writing_ms: Option<u64>,
    pub last_write_ms: Option<u64>,
    pub max_write_ms: u64,
    pub write_timeouts: u64,
    #[serde(skip)]
    video_at: Option<Instant>,
    #[serde(skip)]
    written_at: Option<Instant>,
    #[serde(skip)]
    writing_at: Option<Instant>,
    // Kept per response so a short concurrent probe cannot replace the
    // active player's resolution or bitrate in the public snapshot.
    #[serde(skip)]
    segment_info: Option<Box<RelayStreamInfo>>,
}

impl FlowTiming {
    fn sample(&mut self, now: Instant) {
        let age = |t| now.saturating_duration_since(t).as_millis() as u64;
        self.video_age_ms = self.video_at.map(age);
        self.write_age_ms = self.written_at.map(age);
        self.writing_ms = self.writing_at.map(age);
    }

    fn end_write(&mut self, now: Instant, success: bool) {
        if let Some(start) = self.writing_at.take() {
            let ms = now.saturating_duration_since(start).as_millis() as u64;
            self.last_write_ms = Some(ms);
            self.max_write_ms = self.max_write_ms.max(ms);
        }
        if success {
            self.written_at = Some(now);
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelayConnectionStatistics {
    #[serde(default)]
    pub flow: FlowTiming,
    pub id: u64,
    pub state: RelayConnectionState,
    pub upstream_attempts: u64,
    pub reconnects: u64,
    pub consecutive_failures: u64,
    pub stable_segments: u64,
    pub forwarded_tags: u64,
    pub forwarded_bytes: u64,
    pub last_error: Option<RelayFailure>,
    pub waiting_state: Option<String>,
    /// In-response timeline discontinuities rebased so the player clock stays
    /// continuous (the CDN dropped queued media without reconnecting).
    #[serde(default)]
    pub timeline_jumps: u64,
    /// Clock generations (epoch transitions) observed on this connection,
    /// including the reconnect resets that are not counted as in-response jumps.
    #[serde(default)]
    pub timeline_epochs: u64,
    /// Tags dropped because they belonged to a previous media clock generation.
    #[serde(default)]
    pub timeline_discarded_tags: u64,
    /// Current common affine clock correction in milliseconds (output - input).
    #[serde(default)]
    pub clock_shift_ms: i64,
    /// Latest forwarded video-minus-audio timestamp delta in the input clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub av_delta_in_ms: Option<i64>,
    /// Latest forwarded video-minus-audio timestamp delta in the output clock.
    /// A difference from av_delta_in_ms would mean the two tracks were rebased
    /// independently; the shared-epoch design keeps them equal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub av_delta_out_ms: Option<i64>,
    /// The FLV 32-bit output clock can no longer represent this timeline; the
    /// session must be reopened instead of saturating timestamps.
    #[serde(default)]
    pub timeline_exhausted: bool,
    /// Upstream policy rejections seen on this connection.
    #[serde(default)]
    pub policy_rejections: u64,
    /// Most recent rejection reason (already redacted, see PolicyRejectDiagnostics).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_policy_reject: Option<PolicyRejectDiagnostics>,
}

/// A resolver has positively identified a room state rather than a network
/// failure. The player connection stays open while the resolver is polled again
/// after `retry_after` (clamped to 1..=60 s). Recognized waiting states are
/// `offline`, `replay_unavailable` and `verification` (a Douyin verification
/// page after one failed silent refresh): none of them consumes the consecutive
/// failure budget or triggers a second room probe.
#[derive(Debug)]
pub struct ResolveWaiting {
    pub state: String,
    pub retry_after: Duration,
}

impl std::fmt::Display for ResolveWaiting {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("room is waiting for an available broadcast")
    }
}
impl std::error::Error for ResolveWaiting {}

/// A confirmed unavailable broadcast with "wait for live" disabled.
#[derive(Debug)]
pub struct ResolveUnavailable(pub(crate) &'static str);
impl std::fmt::Display for ResolveUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for ResolveUnavailable {}

/// FLV onMetaData summary of the forwarded stream. The legacy launcher probed
/// the upstream file for the same values before starting mpv; the relay already
/// reads every tag, so the launch-time title hints need no extra connection.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RelayStreamInfo {
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub fps: f64,
    /// Video bitrate in kbps from `videodatarate` (0 when the stream omits it,
    /// which is normal for Douyu).
    #[serde(default)]
    pub video_kbps: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
}

/// Aggregate counters and at most eight active/eight recent connection records.
/// Deliberately excludes media URLs, request headers, room IDs and session tokens.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RelayStatistics {
    pub media_get_requests: u64,
    pub rejected_requests: u64,
    pub active_streams: usize,
    pub total_streams: u64,
    pub upstream_attempts: u64,
    pub reconnects: u64,
    pub failures: u64,
    pub stable_segments: u64,
    pub forwarded_tags: u64,
    pub forwarded_bytes: u64,
    pub budget_exhaustions: u64,
    /// In-response timeline discontinuities rebased across every connection.
    #[serde(default)]
    pub timeline_jumps: u64,
    /// Clock generations across every connection of this relay process.
    #[serde(default)]
    pub timeline_epochs: u64,
    /// Tags discarded from a previous media clock generation, process-wide.
    #[serde(default)]
    pub timeline_discarded_tags: u64,
    /// Media URL policy rejections across every connection of this relay process.
    #[serde(default)]
    pub policy_rejections: u64,
    /// Last rejection reason, kept after the connection record is evicted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_policy_reject: Option<PolicyRejectDiagnostics>,
    /// Bounded onMetaData summary of the stream currently being forwarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_info: Option<RelayStreamInfo>,
    pub connections: Vec<RelayConnectionStatistics>,
}

fn snapshot_with_timing(store: &Mutex<RelayStatistics>) -> RelayStatistics {
    let mut snapshot = store.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let now = Instant::now();
    for connection in &mut snapshot.connections {
        connection.flow.sample(now);
    }
    if let Some(active) = snapshot
        .connections
        .iter()
        .rev()
        .find(|record| record.state == RelayConnectionState::Streaming)
    {
        snapshot.stream_info = active.flow.segment_info.as_deref().cloned();
    } else if snapshot.connections.iter().any(|c| c.state.active()) {
        // Preserve the last summary for completed sessions, but never report
        // a previous response or an expired probe as the next active stream.
        snapshot.stream_info = None;
    }
    snapshot
}

struct StreamStatistics {
    chunked: bool,
    opened: Instant,
    trace: Option<Arc<crate::startup::Trace>>,
    store: Arc<Mutex<RelayStatistics>>,
    id: u64,
    log_dir: Option<PathBuf>,
}

impl StreamStatistics {
    fn begin(store: Arc<Mutex<RelayStatistics>>, log_dir: Option<PathBuf>) -> Self {
        let id;
        {
            let mut stats = store.lock().unwrap_or_else(|error| error.into_inner());
            // Only completed records are evicted; the eight live data workers
            // retain their records even if player probe connections churn.
            while stats
                .connections
                .iter()
                .filter(|record| !record.state.active())
                .count()
                >= RECENT_CONNECTIONS
            {
                let Some(index) = stats
                    .connections
                    .iter()
                    .position(|record| !record.state.active())
                else {
                    break;
                };
                stats.connections.remove(index);
            }
            stats.total_streams = stats.total_streams.saturating_add(1);
            stats.active_streams += 1;
            id = stats.total_streams;
            stats.connections.push(RelayConnectionStatistics {
                flow: FlowTiming::default(),
                id,
                state: RelayConnectionState::Connecting,
                upstream_attempts: 0,
                reconnects: 0,
                consecutive_failures: 0,
                stable_segments: 0,
                forwarded_tags: 0,
                forwarded_bytes: 0,
                last_error: None,
                waiting_state: None,
                timeline_jumps: 0,
                timeline_epochs: 0,
                timeline_discarded_tags: 0,
                clock_shift_ms: 0,
                av_delta_in_ms: None,
                av_delta_out_ms: None,
                timeline_exhausted: false,
                policy_rejections: 0,
                last_policy_reject: None,
            });
        }
        let statistics = Self {
            store,
            id,
            log_dir,
            chunked: false,
            opened: Instant::now(),
            trace: None,
        };
        statistics.log(diag::Level::Info, format!("connection #{id} opened"));
        statistics
    }

    fn log(&self, level: diag::Level, message: impl AsRef<str>) {
        relay_log(self.log_dir.as_deref(), level, message.as_ref());
    }

    fn update(&self, change: impl FnOnce(&mut RelayStatistics, &mut RelayConnectionStatistics)) {
        let mut stats = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let Some(index) = stats
            .connections
            .iter()
            .position(|record| record.id == self.id)
        else {
            return;
        };
        // Take the bounded record out briefly to borrow aggregate and per-stream
        // counters without unsafe aliases. Order is restored before unlocking.
        let mut record = stats.connections.remove(index);
        change(&mut stats, &mut record);
        stats.connections.insert(index, record);
    }

    fn attempt(&self, reconnect: bool) {
        self.update(|stats, record| {
            stats.upstream_attempts = stats.upstream_attempts.saturating_add(1);
            record.upstream_attempts = record.upstream_attempts.saturating_add(1);
            if reconnect {
                stats.reconnects = stats.reconnects.saturating_add(1);
                record.reconnects = record.reconnects.saturating_add(1);
            }
            record.state = RelayConnectionState::Connecting;
            record.waiting_state = None;
            record.flow.video_pts_ms = None;
            record.flow.segment_info = None;
            record.av_delta_in_ms = None;
            record.av_delta_out_ms = None;
        });
        if reconnect {
            self.log(
                diag::Level::Info,
                format!("connection #{} reconnect attempt", self.id),
            );
        }
    }

    fn video_arrived(&self, now: Instant, pts: Option<u32>, epoch: u64, keyframe: bool) {
        let mut first = None;
        self.update(|_, r| {
            r.flow.video_at = Some(now);
            r.flow.video_tags = r.flow.video_tags.saturating_add(1);
            r.flow.video_pts_ms = match (r.flow.video_pts_ms, pts) {
                (Some(last), Some(current)) if r.flow.video_epoch == epoch => {
                    Some(last.max(current))
                }
                _ => pts,
            };
            r.flow.video_epoch = epoch;
            if keyframe && r.flow.first_keyframe_ms.is_none() {
                first = Some(now.saturating_duration_since(self.opened).as_millis() as u64);
                r.flow.first_keyframe_ms = first;
            }
        });
        if let (Some(trace), Some(ms)) = (&self.trace, first) {
            trace.measure("first_avc_keyframe", ms);
        }
    }

    fn write_to_player(&self, writer: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
        self.update(|_, r| r.flow.writing_at = Some(Instant::now()));
        // Do not hold the statistics lock across this potentially blocking call.
        let result = if self.chunked {
            // HTTP framing is outside the FLV accounting. Never send a zero
            // chunk at an upstream segment boundary: the response continues.
            write!(writer, "{:x}\r\n", bytes.len())
                .and_then(|_| writer.write_all(bytes))
                .and_then(|_| writer.write_all(b"\r\n"))
        } else {
            writer.write_all(bytes)
        };
        if let Err(error) = result {
            let kind = error.kind();
            self.update(|_, r| {
                r.flow.end_write(Instant::now(), false);
                if matches!(kind, io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
                    r.flow.write_timeouts = r.flow.write_timeouts.saturating_add(1);
                }
            });
            self.log(
                diag::Level::Warn,
                format!("connection #{} downstream write: {kind:?}", self.id),
            );
            return Err(error);
        }
        Ok(())
    }

    fn forwarded(&self, bytes: usize, media: bool) {
        self.forwarded_batch(bytes, u64::from(media));
    }

    fn forwarded_batch(&self, bytes: usize, media_tags: u64) {
        let mut first = None;
        self.update(|stats, record| {
            record.flow.end_write(Instant::now(), true);
            stats.forwarded_bytes = stats.forwarded_bytes.saturating_add(bytes as u64);
            record.forwarded_bytes = record.forwarded_bytes.saturating_add(bytes as u64);
            if media_tags > 0 {
                if record.flow.first_media_write_ms.is_none() {
                    first = Some(self.opened.elapsed().as_millis() as u64);
                    record.flow.first_media_write_ms = first;
                }
                stats.forwarded_tags = stats.forwarded_tags.saturating_add(media_tags);
                record.forwarded_tags = record.forwarded_tags.saturating_add(media_tags);
                if record.state != RelayConnectionState::Streaming {
                    stats.stream_info = record.flow.segment_info.as_deref().cloned();
                }
                record.state = RelayConnectionState::Streaming;
            }
        });
        if let (Some(trace), Some(ms)) = (&self.trace, first) {
            trace.measure("first_media_write", ms);
        }
    }

    fn stable(&self) {
        self.update(|stats, record| {
            stats.stable_segments = stats.stable_segments.saturating_add(1);
            record.stable_segments = record.stable_segments.saturating_add(1);
            record.consecutive_failures = 0;
            record.last_error = None;
        });
    }

    fn interrupted(&self, failure: RelayFailure, failures: usize, productive: bool) {
        self.update(|stats, record| {
            if !productive {
                stats.failures = stats.failures.saturating_add(1);
            }
            record.consecutive_failures = failures as u64;
            record.last_error = Some(failure);
            record.state = RelayConnectionState::Retrying;
        });
        if productive {
            self.log(
                diag::Level::Info,
                format!(
                    "connection #{} media segment ended, reconnecting (consecutive={failures})",
                    self.id
                ),
            );
        } else {
            self.log(
                diag::Level::Warn,
                format!(
                    "connection #{} upstream segment failed: {} (consecutive={failures})",
                    self.id,
                    failure.label()
                ),
            );
        }
    }

    fn finish(&self, state: RelayConnectionState, failure: Option<RelayFailure>) {
        self.update(|stats, record| {
            if state == RelayConnectionState::Exhausted {
                stats.budget_exhaustions = stats.budget_exhaustions.saturating_add(1);
            }
            record.state = state;
            record.waiting_state = None;
            if failure.is_some() {
                record.last_error = failure;
            }
        });
        let (level, message) = match state {
            RelayConnectionState::PlayerDisconnected => (
                diag::Level::Info,
                "player disconnected, connection closed".to_owned(),
            ),
            RelayConnectionState::WriteFailed => (
                diag::Level::Warn,
                "player write failed, connection closed".to_owned(),
            ),
            RelayConnectionState::PolicyRejected => (
                diag::Level::Warn,
                format!(
                    "upstream policy rejected ({})",
                    failure.map_or("unknown", RelayFailure::label)
                ),
            ),
            RelayConnectionState::Exhausted => (
                diag::Level::Error,
                "reconnect budget exhausted, connection closed".to_owned(),
            ),
            RelayConnectionState::Ended => (diag::Level::Info, "connection ended".to_owned()),
            _ => (
                diag::Level::Info,
                format!("connection #{} state {}", self.id, state.label()),
            ),
        };
        self.log(level, format!("connection #{}: {message}", self.id));
    }

    fn waiting(&self, state: &str) {
        self.update(|_, record| {
            record.state = RelayConnectionState::Waiting;
            record.waiting_state = Some(state.to_owned());
            record.last_error = None;
        });
        match state {
            "offline" => self.log(
                diag::Level::Info,
                "room offline; waiting for the next broadcast (player connection kept)",
            ),
            "replay_unavailable" => self.log(
                diag::Level::Warn,
                "replay feed unavailable; waiting before retrying (player connection kept)",
            ),
            "verification" => self.log(
                diag::Level::Warn,
                "douyin verification required; waiting before retrying the room page (player connection kept)",
            ),
            _ => {}
        }
    }

    /// Commit the summary only once media from this response reaches a player.
    fn stream_info(&self, info: RelayStreamInfo) {
        self.update(|stats, record| {
            if record.state == RelayConnectionState::Streaming {
                stats.stream_info = Some(info.clone());
            }
            record.flow.segment_info = Some(Box::new(info));
        });
    }

    /// One in-response media timeline discontinuity was rebased so the player
    /// clock stays continuous. The skipped content is gone (the CDN dropped it);
    /// the player must not rebuild its demuxer cache over the raw jump.
    fn timeline_jump(&self, raw_jump_ms: i64) {
        self.update(|stats, record| {
            stats.timeline_jumps = stats.timeline_jumps.saturating_add(1);
            record.timeline_jumps = record.timeline_jumps.saturating_add(1);
        });
        self.log(
            diag::Level::Warn,
            format!(
                "connection #{} media timeline jump {raw_jump_ms:+}ms rebased to keep the player clock continuous",
                self.id
            ),
        );
    }

    /// A policy rejection: persist the redacted rule/stage/host/status so the GUI
    /// telemetry and the bounded log can identify the refused CDN next time.
    fn policy_rejected(&self, policy: &UpstreamPolicy) {
        let diagnostics = PolicyRejectDiagnostics {
            rule: policy.rule().to_owned(),
            stage: policy.stage().to_owned(),
            host: policy.host().map(str::to_owned),
            status: policy.status(),
        };
        self.update(|stats, record| {
            stats.policy_rejections = stats.policy_rejections.saturating_add(1);
            record.policy_rejections = record.policy_rejections.saturating_add(1);
            stats.last_policy_reject = Some(diagnostics.clone());
            record.last_policy_reject = Some(diagnostics.clone());
        });
        self.log(
            diag::Level::Warn,
            format!(
                "connection #{}: upstream policy rejected ({})",
                self.id,
                policy.diagnostics()
            ),
        );
    }

    /// Cumulative count of tags discarded from a previous media clock generation.
    fn timeline_tail_discarded(&self, total: u64) {
        let delta = total.saturating_sub(self.last_discarded());
        if delta == 0 {
            return;
        }
        self.update(|stats, record| {
            stats.timeline_discarded_tags = stats.timeline_discarded_tags.saturating_add(delta);
            record.timeline_discarded_tags = record.timeline_discarded_tags.saturating_add(delta);
        });
        self.log(
            diag::Level::Info,
            format!(
                "connection #{}: discarded {delta} stale tag(s) from a previous media clock generation",
                self.id
            ),
        );
    }

    /// Current count already published for this connection.
    fn last_discarded(&self) -> u64 {
        let stats = self.store.lock().unwrap_or_else(|error| error.into_inner());
        stats
            .connections
            .iter()
            .find(|record| record.id == self.id)
            .map(|record| record.timeline_discarded_tags)
            .unwrap_or(0)
    }

    /// Cumulative clock generations (epoch transitions) for this connection.
    fn timeline_generations(&self, total: u64) {
        let delta = {
            let stats = self.store.lock().unwrap_or_else(|error| error.into_inner());
            let published = stats
                .connections
                .iter()
                .find(|record| record.id == self.id)
                .map(|record| record.timeline_epochs)
                .unwrap_or(0);
            total.saturating_sub(published)
        };
        if delta == 0 {
            return;
        }
        self.update(|stats, record| {
            stats.timeline_epochs = stats.timeline_epochs.saturating_add(delta);
            record.timeline_epochs = record.timeline_epochs.saturating_add(delta);
        });
    }

    /// Latest clock correction and A/V interleave deltas in both clocks.
    fn clock_state(&self, shift_ms: i64, av_in: Option<i64>, av_out: Option<i64>) {
        self.update(|_, record| {
            record.clock_shift_ms = shift_ms;
            record.av_delta_in_ms = av_in;
            record.av_delta_out_ms = av_out;
        });
    }

    /// The 32-bit FLV output clock can no longer represent the timeline.
    fn timeline_exhausted(&self) {
        self.update(|_, record| record.timeline_exhausted = true);
    }
}

impl Drop for StreamStatistics {
    fn drop(&mut self) {
        let mut closed_active = false;
        self.update(|stats, record| {
            stats.active_streams = stats.active_streams.saturating_sub(1);
            if record.state.active() {
                record.state = RelayConnectionState::Ended;
                record.waiting_state = None;
                closed_active = true;
            }
        });
        if closed_active {
            self.log(diag::Level::Info, format!("connection #{} closed", self.id));
        }
    }
}

/// Video-minus-audio timestamp difference for the latest forwarded tags of one
/// clock. None until both tracks have produced a media tag.
fn av_delta_ms(timestamps: [Option<u32>; 2]) -> Option<i64> {
    match (timestamps[0], timestamps[1]) {
        (Some(audio), Some(video)) => Some(i64::from(video) - i64::from(audio)),
        _ => None,
    }
}

/// Charge time spent reading the upstream only. A player rebuilding its
/// buffer can temporarily block both tracks on a downstream write.
#[derive(Default)]
struct TrackWatchdog {
    elapsed: Duration,
    last_advance: [Option<Duration>; 2],
    declared_single: Option<usize>,
}

impl TrackWatchdog {
    fn start(flags: u8, high_water: [Option<u32>; 2]) -> Self {
        let mut watch = Self {
            declared_single: match flags {
                4 => Some(0),
                1 => Some(1),
                _ => None,
            },
            ..Self::default()
        };
        // On a reconnect keep guarding previously seen tracks that the new
        // stream still declares, with a fresh grace period for interleaving.
        for (slot, bit) in [4, 1].into_iter().enumerate() {
            if flags & bit != 0 && high_water[slot].is_some() {
                watch.advance(slot);
            }
        }
        watch
    }

    fn read_for(&mut self, duration: Duration) {
        self.elapsed += duration;
    }

    fn advance(&mut self, slot: usize) {
        self.last_advance[slot] = Some(self.elapsed);
    }

    fn observe_media(&mut self, slot: usize, timestamp: u32, high_water: &mut [Option<u32>; 2]) {
        if high_water[slot].is_some_and(|previous| timestamp <= previous) {
            return;
        }
        // A header followed by EOF cannot establish a new track layout.
        // Commit a single-track transition only on matching media progress.
        // A contradicting first packet also cancels the tentative removal.
        if self.declared_single.take() == Some(slot) {
            high_water[1 - slot] = None;
        }
        self.advance(slot);
        high_water[slot] = Some(timestamp);
    }

    fn stalled(&self) -> bool {
        // FLV flags can advertise a missing track on a single-track stream.
        // Once a track has actually started, its peer cannot renew its lease.
        let oldest = self.last_advance.iter().flatten().min().copied();
        self.elapsed - oldest.unwrap_or_default() >= MEDIA_PROGRESS_TIMEOUT
    }
}

#[derive(Default)]
struct MediaProgress {
    tags: u64,
    bytes: u64,
    first: [Option<u32>; 2],
    last: [Option<u32>; 2],
    stable: bool,
}

impl MediaProgress {
    /// Returns true only on the first transition to a productive segment.
    fn observe(&mut self, tag: &flv::FlvTag) -> bool {
        if self.stable || tag.is_codec_header() || tag.payload().is_empty() {
            return false;
        }
        let slot = match tag.kind() {
            8 => 0,
            9 => 1,
            _ => return false,
        };
        self.tags = self.tags.saturating_add(1);
        self.bytes = self.bytes.saturating_add(tag.payload().len() as u64);
        let timestamp = tag.timestamp();
        self.first[slot].get_or_insert(timestamp);
        self.last[slot] = Some(self.last[slot].unwrap_or(timestamp).max(timestamp));
        let advancing = (0..2).any(|track| {
            self.first[track]
                .zip(self.last[track])
                .is_some_and(|(first, last)| last.saturating_sub(first) >= STABLE_MEDIA_SPAN_MS)
        });
        self.stable =
            self.tags >= STABLE_MEDIA_TAGS && self.bytes >= STABLE_MEDIA_BYTES && advancing;
        self.stable
    }
}

struct PlayerLifetime {
    required: bool,
    registration_deadline: Instant,
    process: Mutex<Option<WatchedProcess>>,
}

impl PlayerLifetime {
    fn register(&self, pid: u32) -> Result<()> {
        if !self.required {
            bail!("player registration is not enabled");
        }
        let mut process = self
            .process
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(current) = process.as_ref() {
            if current.pid == pid {
                return Ok(());
            }
            bail!("relay is already bound to another player");
        }
        let watched = WatchedProcess::open(pid)?;
        if !watched.is_running() {
            bail!("player has already exited");
        }
        *process = Some(watched);
        Ok(())
    }

    fn should_exit(&self) -> bool {
        let process = self
            .process
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match process.as_ref() {
            Some(process) => !process.is_running(),
            None => self.required && Instant::now() >= self.registration_deadline,
        }
    }

    fn mpv_detached(&self, state: &Path) -> bool {
        let pid = self
            .process
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|process| process.pid);
        pid.is_some_and(|pid| crate::player_metrics::mpv_detached(state, pid))
    }

    fn registered(&self) -> bool {
        self.process
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }
}

/// An open Windows process handle identifies this process even if its numeric
/// PID is later reused. No termination or foreground-window rights are granted.
pub(crate) struct WatchedProcess {
    pid: u32,
    #[cfg(windows)]
    handle: usize,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
    fn WaitForSingleObject(handle: *mut std::ffi::c_void, milliseconds: u32) -> u32;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
}

impl WatchedProcess {
    pub(crate) fn open(pid: u32) -> Result<Self> {
        if pid == 0 {
            bail!("player PID must be positive");
        }
        #[cfg(windows)]
        {
            // SYNCHRONIZE only. The spawning launcher still owns Child while
            // registration is acknowledged, so Windows cannot recycle this PID.
            let handle = unsafe { OpenProcess(0x0010_0000, 0, pid) };
            if handle.is_null() {
                return Err(io::Error::last_os_error()).context("cannot watch player process");
            }
            Ok(Self {
                pid,
                handle: handle as usize,
            })
        }
        #[cfg(not(windows))]
        bail!("independent player supervision currently requires Windows")
    }

    pub(crate) fn is_running(&self) -> bool {
        #[cfg(windows)]
        {
            unsafe { WaitForSingleObject(self.handle as *mut std::ffi::c_void, 0) == 258 }
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

impl Drop for WatchedProcess {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            CloseHandle(self.handle as *mut std::ffi::c_void);
        }
    }
}

impl RelayServer {
    /// Binding separately makes the zero-port handshake testable without a race.
    pub fn bind(config: RelayConfig, resolver: Arc<dyn StreamResolver>) -> Result<Self> {
        if !config.bind.ip().is_loopback() {
            bail!("relay must bind a loopback address");
        }
        if config.token.is_empty()
            || config.token.len() > 128
            || !config
                .token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            bail!("relay requires a nonempty URL-safe session token (maximum 128 bytes)");
        }
        if !(1..=8).contains(&config.max_connections) {
            bail!("relay connection budget must be between 1 and 8");
        }
        if config.idle_timeout.is_zero()
            || config.request_timeout.is_zero()
            || config.upstream_timeout.is_zero()
            || config.write_timeout.is_zero()
            || config.player_registration_timeout.is_zero()
        {
            bail!("relay timeouts must be positive");
        }
        let listener = TcpListener::bind(config.bind).context("bind relay")?;
        listener.set_nonblocking(true)?;
        let player_lifetime = Arc::new(PlayerLifetime {
            required: config.require_player_registration,
            registration_deadline: Instant::now() + config.player_registration_timeout,
            process: Mutex::new(None),
        });
        Ok(Self {
            listener,
            config,
            resolver,
            player_lifetime,
            statistics: Arc::new(Mutex::new(RelayStatistics::default())),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub fn statistics(&self) -> RelayStatistics {
        snapshot_with_timing(&self.statistics)
    }

    pub fn run(self) -> Result<()> {
        // The relay outlives a CLI/GUI launcher. A still-running player can
        // leave the live stream for a local file without exiting its process.
        let mpv_state = if self.config.require_player_registration
            && matches!(
                self.config.prefetch,
                Some(PrefetchMode::Mpv | PrefetchMode::FollowLive)
            ) {
            std::env::var(crate::playback::RELAY_MPV_SESSION)
                .ok()
                .and_then(|name| crate::playback::HintPaths::relay_mpv_state(&name))
        } else {
            None
        };
        let mut next_media_check = Instant::now();
        let warmup = prefetch::Warmup::start(&self.config, self.resolver.clone());
        let mut expired = false;
        let active = Arc::new(AtomicUsize::new(0));
        let resolver_workers = Arc::new(AtomicUsize::new(0));
        let confirmed_offline = Arc::new(AtomicBool::new(false));
        let last_client = Arc::new(Mutex::new(Instant::now()));
        loop {
            if !expired {
                expired = warmup.expire();
            }
            let detached = mpv_state.as_deref().is_some_and(|state| {
                if Instant::now() < next_media_check {
                    return false;
                }
                next_media_check = Instant::now() + Duration::from_secs(1);
                self.player_lifetime.mpv_detached(state)
            });
            if detached || self.player_lifetime.should_exit() {
                relay_log(
                    self.config.log_dir.as_deref(),
                    diag::Level::Info,
                    "player exited or left the stream; relay stopping",
                );
                return Ok(());
            }
            match self.listener.accept() {
                Ok((mut stream, peer)) => {
                    // The listener is non-blocking so the loop can enforce its idle
                    // deadline. Windows inherits that mode into accepted sockets
                    // (unlike Unix accept), while every relay path below assumes
                    // blocking I/O bounded by socket timeouts. Without this reset an
                    // idle player socket fails its first read immediately and the
                    // connection budget is released before the player is rejected.
                    stream
                        .set_nonblocking(false)
                        .context("configure relay connection")?;
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    if active.load(Ordering::Acquire) >= self.config.max_connections {
                        reject_unread(&mut stream, "503 Service Unavailable");
                        continue;
                    }
                    active.fetch_add(1, Ordering::AcqRel);
                    *last_client.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                    let guard = ActiveConnection {
                        active: Arc::clone(&active),
                        last_client: Arc::clone(&last_client),
                    };
                    let config = self.config.clone();
                    let resolver = Arc::clone(&self.resolver);
                    let resolver_workers = Arc::clone(&resolver_workers);
                    let player_lifetime = Arc::clone(&self.player_lifetime);
                    let statistics = Arc::clone(&self.statistics);
                    let confirmed_offline = Arc::clone(&confirmed_offline);
                    let warmup = warmup.clone();
                    thread::Builder::new()
                        .name("flv-relay-client".into())
                        .spawn(move || {
                            let _guard = guard;
                            // User/platform URLs or headers must not appear in errors.
                            if let Err(error) = pump(
                                &mut stream,
                                &config,
                                &resolver,
                                &player_lifetime,
                                statistics,
                                &confirmed_offline,
                                &resolver_workers,
                                &warmup,
                            ) {
                                relay_log(
                                    config.log_dir.as_deref(),
                                    diag::Level::Warn,
                                    &format!(
                                        "relay client stopped: {}",
                                        safe_error_summary(&error)
                                    ),
                                );
                            }
                        })
                        .context("start relay worker")?;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    // Check the idle deadline only after the listener has no pending
                    // connection. If the accept loop was descheduled past the deadline
                    // while a player connected, that player is served instead of being
                    // dropped by an otherwise needless shutdown. This keeps the
                    // connection-budget contract deterministic under heavy load.
                    if !self.player_lifetime.registered()
                        && active.load(Ordering::Acquire) == 0
                        && last_client
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .elapsed()
                            >= self.config.idle_timeout
                    {
                        relay_log(
                            self.config.log_dir.as_deref(),
                            diag::Level::Info,
                            "idle deadline reached; relay stopping",
                        );
                        return Ok(());
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("accept relay connection"),
            }
        }
    }
}

struct ActiveConnection {
    active: Arc<AtomicUsize>,
    last_client: Arc<Mutex<Instant>>,
}
impl Drop for ActiveConnection {
    fn drop(&mut self) {
        *self.last_client.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The only stdout protocol line; it is emitted before any upstream resolution.
pub fn serve(config: RelayConfig, resolver: Arc<dyn StreamResolver>) -> Result<()> {
    let server = RelayServer::bind(config, resolver)?;
    let log_dir = server.config.log_dir.clone();
    {
        let stdout = io::stdout();
        let mut stdout = stdout.lock();
        writeln!(stdout, "READY {}", server.local_addr()?.port())?;
        stdout.flush()?;
    }
    relay_log(
        log_dir.as_deref(),
        diag::Level::Info,
        &format!(
            "relay listening on loopback port {}",
            server.local_addr()?.port()
        ),
    );
    let result = server.run();
    match &result {
        Ok(()) => relay_log(log_dir.as_deref(), diag::Level::Info, "relay stopped"),
        Err(error) => relay_log(
            log_dir.as_deref(),
            diag::Level::Error,
            &format!("relay stopped with error: {}", safe_error_summary(error)),
        ),
    }
    result
}

/// Redacted summary of a relay failure. A policy rejection keeps its rule id,
/// stage and sanitized host so the bounded log can name what was refused without
/// ever storing the signed media URL, its query, or a Cookie.
fn safe_error_summary(error: &anyhow::Error) -> String {
    if let Some(policy) = error.downcast_ref::<UpstreamPolicy>() {
        format!("{} ({})", policy.detail, policy.diagnostics())
    } else if error.downcast_ref::<io::Error>().is_some() {
        "I/O error".to_owned()
    } else {
        "upstream unavailable".to_owned()
    }
}

/// One structured upstream-media policy rejection.
///
/// The bounded relay log used to collapse every redirect-target validation
/// failure into one string, which made the recorded real rejections impossible
/// to diagnose. This keeps a static rule/stage id plus the sanitized hostname and
/// HTTP status only: the signed URL, its query parameters and any Cookie never
/// enter the error value, the log or the telemetry snapshot.
#[derive(Debug)]
pub(crate) struct UpstreamPolicy {
    rule: &'static str,
    stage: &'static str,
    detail: String,
    host: Option<String>,
    status: Option<u16>,
}

impl UpstreamPolicy {
    fn new(rule: &'static str, stage: &'static str, detail: impl Into<String>) -> Self {
        Self {
            rule,
            stage,
            detail: detail.into(),
            host: None,
            status: None,
        }
    }
    fn with_host(mut self, host: Option<String>) -> Self {
        self.host = safe_upstream_host(host);
        self
    }
    fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }
    fn rule(&self) -> &'static str {
        self.rule
    }
    fn stage(&self) -> &'static str {
        self.stage
    }
    fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }
    fn status(&self) -> Option<u16> {
        self.status
    }
    /// One log-safe line: rule, stage, host (no query) and status only.
    fn diagnostics(&self) -> String {
        let host = self.host.as_deref().unwrap_or("unknown");
        match self.status {
            Some(status) => format!(
                "rule={} stage={} host={host} status={status}",
                self.rule, self.stage
            ),
            None => format!("rule={} stage={} host={host}", self.rule, self.stage),
        }
    }
}
impl std::fmt::Display for UpstreamPolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}
impl std::error::Error for UpstreamPolicy {}

/// Keep only a DNS-ish host label. A redirect Location is peer-controlled, so
/// the value is filtered and lowercased before it can reach a log line.
fn safe_upstream_host(host: Option<String>) -> Option<String> {
    host.filter(|host| {
        !host.is_empty()
            && host.len() <= 253
            && host.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b':' | b'[' | b']')
            })
    })
    .map(|host| host.to_ascii_lowercase())
}

fn policy_host(url: &url::Url) -> Option<String> {
    url.host_str().map(str::to_owned)
}

pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let b = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_multicast()
                && !ip.is_unspecified()
                && !ip.is_broadcast()
                && !ip.is_documentation()
                && b[0] != 0
                && b[0] < 224
                && !(b[0] == 100 && (64..128).contains(&b[1]))
                && !(b[0] == 192 && b[1] == 0)
                && !(b[0] == 198 && (b[1] == 18 || b[1] == 19))
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            // Global-unicast range only; exclude documentation and embedded IPv4.
            s[0] & 0xe000 == 0x2000
                && !(s[0] == 0x2001 && s[1] == 0x0db8)
                && !(s[0] == 0x2001 && s[1] == 2)
                && ip.to_ipv4_mapped().is_none()
        }
    }
}

/// Local TUN proxies (e.g. Clash fake-IP mode) hand out 198.18.0.0/15 answers
/// for every hostname. The TLS peer identity still has to match the CDN host, so
/// dialling a proxy-mapped address does not bypass the upstream CDN allowlist.
fn is_proxy_fake_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            octets[0] == 198 && (octets[1] & 0xfe) == 18
        }
        IpAddr::V6(_) => false,
    }
}

/// Restrict the resolved media request to the forwarding whitelist. Credential
/// headers (Cookie, Authorization, ...) are not merely dropped: anything outside
/// this whitelist rejects the media request before any connection is opened, so a
/// media request can never carry user credentials.
fn forwarding_headers(headers: &std::collections::BTreeMap<String, String>) -> Result<HeaderMap> {
    let mut output = HeaderMap::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if !matches!(lower.as_str(), "user-agent" | "referer" | "origin") {
            return Err(UpstreamPolicy::new(
                "header-not-forwarded",
                "request",
                "upstream headers outside User-Agent/Referer/Origin are unsupported",
            )
            .into());
        }
        let name = HeaderName::from_bytes(lower.as_bytes()).map_err(|_| {
            UpstreamPolicy::new("header-invalid", "request", "invalid upstream header")
        })?;
        let value = HeaderValue::from_str(value).map_err(|_| {
            UpstreamPolicy::new("header-invalid", "request", "invalid upstream header")
        })?;
        output.insert(name, value);
    }
    Ok(output)
}

/// Media-DNS seam for the per-hop public-address check. Production resolves with
/// the operating system resolver; synthetic tests inject a resolver so an unknown
/// public CDN family or a private/loopback/metadata answer can be exercised without
/// any real lookup. The trait returns raw answers: the relay applies the
/// public/TUN fake-IP policy itself before pinning.
pub(crate) trait MediaDnsResolver: Send + Sync {
    /// Resolve `host` to candidate addresses for `port`. Implementations must
    /// bound their own blocking time; the caller additionally enforces its own
    /// deadline and the shared in-flight lookup budget.
    fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>>;
}

/// Production media-DNS resolver backed by the operating system resolver.
pub(crate) struct SystemMediaDns;

impl MediaDnsResolver for SystemMediaDns {
    fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>> {
        (host, port)
            .to_socket_addrs()
            .map(|answers| answers.take(MAX_DNS_ANSWERS).collect())
            .map_err(|_| anyhow::anyhow!("upstream DNS lookup failed"))
    }
}

const MAX_MEDIA_REDIRECTS: usize = 5;
const MAX_DNS_LOOKUPS: usize = 8;
/// Upper bound on the raw answer set handed to the public-address filter.
const MAX_DNS_ANSWERS: usize = 64;
/// At most this many public addresses are pinned for one hop. A hostile answer set
/// must not be able to grow the connect target list without bound.
const MAX_PINNED_ADDRESSES: usize = 16;
static DNS_LOOKUPS_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

struct DnsLookupSlot;
impl Drop for DnsLookupSlot {
    fn drop(&mut self) {
        DNS_LOOKUPS_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Resolve one media hop and pin its permitted addresses. Every answer is filtered
/// to public or TUN fake-IP addresses; an answer set with no permitted address is a
/// structured policy rejection. The lookup runs on a bounded worker thread so a
/// stalled resolver cannot block the relay, and at most `MAX_DNS_LOOKUPS` lookups
/// may be in flight across the relay process.
fn public_media_addresses(
    host: &str,
    port: u16,
    timeout: Duration,
    resolver: Arc<dyn MediaDnsResolver>,
) -> Result<Vec<SocketAddr>> {
    let mut count = DNS_LOOKUPS_IN_FLIGHT.load(Ordering::Acquire);
    loop {
        if count >= MAX_DNS_LOOKUPS {
            bail!("upstream DNS resolver is busy");
        }
        match DNS_LOOKUPS_IN_FLIGHT.compare_exchange_weak(
            count,
            count + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(current) => count = current,
        }
    }
    let slot = DnsLookupSlot;
    let name = host.to_owned();
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("relay-upstream-dns".into())
        .spawn(move || {
            let _slot = slot;
            let result = resolver.resolve(&name, port).map(|answers| {
                answers
                    .into_iter()
                    .filter(|address| is_public(address.ip()) || is_proxy_fake_ip(address.ip()))
                    .take(MAX_PINNED_ADDRESSES)
                    .collect::<Vec<_>>()
            });
            let _ = sender.send(result);
        })
        .map_err(|_| anyhow::anyhow!("upstream DNS resolver could not start"))?;
    let addresses = receiver
        .recv_timeout(timeout)
        .map_err(|_| anyhow::anyhow!("upstream DNS lookup timed out"))?
        .map_err(|_| anyhow::anyhow!("upstream DNS lookup failed"))?;
    if addresses.is_empty() {
        return Err(UpstreamPolicy::new(
            "dns-no-public-address",
            "dns",
            "upstream DNS contains no permitted public address",
        )
        .with_host(Some(host.to_owned()))
        .into());
    }
    Ok(addresses)
}

/// Validate one redirect hop without contacting it. Only http(s) is allowed and an
/// https hop may not downgrade to http: the connection would silently become
/// plaintext. http→https and same-scheme hops keep working because a CDN is not
/// assumed to expose an equivalent https endpoint for every http URL. The target is
/// syntax-validated here; its public DNS answers are checked and pinned by the
/// caller before any connection is opened.
fn redirect_target(current: &url::Url, location: &str, status: Option<u16>) -> Result<url::Url> {
    let reject = |rule: &'static str, detail: &'static str, host: Option<String>| {
        let mut policy = UpstreamPolicy::new(rule, "redirect", detail).with_host(host);
        if let Some(status) = status {
            policy = policy.with_status(status);
        }
        policy
    };
    if location.is_empty() || location.len() > 4096 {
        return Err(reject(
            "redirect-location-invalid",
            "invalid upstream redirect target",
            policy_host(current),
        )
        .into());
    }
    let target = current.join(location).map_err(|_| {
        reject(
            "redirect-location-invalid",
            "invalid upstream redirect target",
            policy_host(current),
        )
    })?;
    if current.scheme() == "https" && target.scheme() == "http" {
        return Err(reject(
            "redirect-downgrade",
            "upstream redirect downgrades https to plaintext http",
            policy_host(&target),
        )
        .into());
    }
    if !matches!(target.scheme(), "http" | "https") {
        return Err(reject(
            "redirect-scheme",
            "upstream redirect uses an unsupported scheme",
            policy_host(&target),
        )
        .into());
    }
    // Syntax and literal-address policy only. Media host family membership is not
    // a requirement (a fixed family list is what refused still-playable rooms);
    // the per-hop DNS pinning in `open_upstream_with` is the public boundary.
    crate::platforms::validate_media_address_syntax(target.as_str()).map_err(|rejection| {
        // Keep the media-policy rule id and message from the shared validator so
        // the log names the exact refused target instead of one generic string.
        let mut policy = UpstreamPolicy::new(rejection.rule, "redirect", rejection.message)
            .with_host(rejection.host);
        if let Some(status) = status {
            policy = policy.with_status(status);
        }
        anyhow::Error::from(policy)
    })
}

fn next_redirect(
    current: &url::Url,
    location: &str,
    visited: &mut std::collections::HashSet<String>,
    followed: usize,
    status: Option<u16>,
) -> Result<url::Url> {
    if followed >= MAX_MEDIA_REDIRECTS {
        let mut policy = UpstreamPolicy::new(
            "redirect-limit",
            "redirect",
            "upstream redirect limit exceeded",
        )
        .with_host(policy_host(current));
        if let Some(status) = status {
            policy = policy.with_status(status);
        }
        return Err(policy.into());
    }
    let next = redirect_target(current, location, status)?;
    if !visited.insert(next.as_str().to_owned()) {
        let mut policy = UpstreamPolicy::new(
            "redirect-loop",
            "redirect",
            "upstream redirect loop rejected",
        )
        .with_host(policy_host(&next));
        if let Some(status) = status {
            policy = policy.with_status(status);
        }
        return Err(policy.into());
    }
    Ok(next)
}

/// The initial media request after policy validation but before DNS or any
/// connection: the URL keeps its original scheme and the header map is already
/// restricted to the media whitelist.
#[derive(Debug)]
struct InitialMediaRequest {
    url: url::Url,
    headers: HeaderMap,
}

/// Validate the initial media address without contacting it. An unknown public CDN
/// host is accepted: the static CDN family list is a fast path, not the boundary.
/// The scheme is preserved (an http endpoint is not assumed to have an equivalent
/// https service), and credentials/fragments/local names/literal private addresses
/// are refused by the shared syntax policy. The per-hop DNS pinning below is the
/// public-network boundary.
fn initial_media_request(
    resolved: &ResolvedStream,
    config: &RelayConfig,
) -> Result<(InitialMediaRequest, bool)> {
    // The development escape hatch accepts literal loopback addresses only, so
    // enabling fixture mode never turns off validation for other addresses.
    let parsed = url::Url::parse(&resolved.url).map_err(|_| {
        UpstreamPolicy::new(
            "media-url-invalid",
            "initial",
            "invalid upstream media address",
        )
    })?;
    let fixture = config.allow_loopback_fixture
        && match parsed.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
    let url = if fixture {
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.fragment().is_some()
        {
            return Err(UpstreamPolicy::new(
                "fixture-address-invalid",
                "initial",
                "invalid loopback fixture address",
            )
            .into());
        }
        parsed
    } else {
        // Keep the shared validator's rule id and host so a rejection names the
        // exact refused target instead of a generic "not an approved public CDN".
        crate::platforms::validate_media_address_syntax(&resolved.url).map_err(|rejection| {
            UpstreamPolicy::new(rejection.rule, "initial", rejection.message)
                .with_host(rejection.host)
        })?
    };
    let headers = forwarding_headers(&resolved.headers)?;
    Ok((InitialMediaRequest { url, headers }, fixture))
}

/// Per-hop media request headers. User-Agent is always forwarded. Origin is never
/// forwarded: it names the page origin the player came from and has no meaning for
/// a CDN request. Referer is kept only when the hop targets the initial media host
/// or a documented CDN family; a cross-host redirect otherwise receives no Referer,
/// so a page/session origin cannot leak to an unrelated host. Cookie and
/// Authorization can never appear here because `forwarding_headers` already refused
/// them before any DNS or connection work.
fn media_request_headers(
    headers: &HeaderMap,
    initial_host: Option<&str>,
    target_host: &str,
) -> HeaderMap {
    let mut output = HeaderMap::new();
    for (name, value) in headers {
        match name.as_str() {
            "origin" => {}
            "referer" => {
                let same_initial_host =
                    initial_host.is_some_and(|host| host.eq_ignore_ascii_case(target_host));
                if same_initial_host || crate::platforms::media_host_is_known_family(target_host) {
                    output.insert(name.clone(), value.clone());
                }
            }
            _ => {
                output.insert(name.clone(), value.clone());
            }
        }
    }
    output
}

fn open_upstream(resolved: &ResolvedStream, config: &RelayConfig) -> Result<Response> {
    open_upstream_with(resolved, config, Arc::new(SystemMediaDns))
}

/// `open_upstream` with an injected DNS resolver so synthetic tests can exercise an
/// unknown public CDN family, a private/loopback/metadata answer and the pinned
/// address list without any real lookup. Every hop still passes the syntax policy,
/// the public-address filter and `resolve_to_addrs` pinning.
fn open_upstream_with(
    resolved: &ResolvedStream,
    config: &RelayConfig,
    dns: Arc<dyn MediaDnsResolver>,
) -> Result<Response> {
    let (mut request, fixture) = initial_media_request(resolved, config)?;
    let initial_host = request.url.host_str().map(str::to_owned);
    let mut visited = std::collections::HashSet::new();
    visited.insert(request.url.as_str().to_owned());
    for hop in 0..=MAX_MEDIA_REDIRECTS {
        let stage = if hop == 0 { "initial" } else { "redirect" };
        let host = request.url.host_str().map(str::to_owned).ok_or_else(|| {
            UpstreamPolicy::new("media-host-missing", stage, "upstream address lacks host")
        })?;
        let port = request.url.port_or_known_default().ok_or_else(|| {
            UpstreamPolicy::new("media-port-missing", stage, "upstream address lacks port")
        })?;
        let addresses: Vec<SocketAddr> = if fixture {
            let ip = match request.url.host().unwrap() {
                url::Host::Ipv4(ip) => IpAddr::V4(ip),
                url::Host::Ipv6(ip) => IpAddr::V6(ip),
                _ => unreachable!(),
            };
            vec![SocketAddr::new(ip, port)]
        } else {
            // Each hop resolves independently, is filtered to public/TUN fake-IP
            // answers and is pinned exactly; a redirect cannot evade the policy by
            // changing hosts.
            public_media_addresses(&host, port, config.upstream_timeout, Arc::clone(&dns))?
        };
        let headers = media_request_headers(&request.headers, initial_host.as_deref(), &host);
        // A fresh client per hop prevents pooled connections or a second DNS
        // lookup from evading the validated address set. Blocking response reads
        // each have their own timeout, permitting long-lived healthy streams.
        let client = Client::builder()
            .no_proxy()
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .connect_timeout(config.upstream_timeout)
            .timeout(config.upstream_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &addresses)
            .build()
            .map_err(|_| anyhow::anyhow!("upstream HTTP client initialization failed"))?;
        let response = client
            .get(request.url.clone())
            .headers(headers)
            .send()
            .map_err(|_| anyhow::anyhow!("upstream request failed"))?;
        let status = response.status().as_u16();
        if !response.status().is_redirection() {
            return response
                .error_for_status()
                .map_err(|_| anyhow::anyhow!("upstream HTTP status rejected"));
        }
        if fixture {
            return Err(UpstreamPolicy::new(
                "fixture-redirect",
                "redirect",
                "loopback fixtures cannot follow upstream redirects",
            )
            .with_host(safe_upstream_host(Some(host)))
            .with_status(status)
            .into());
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| {
                UpstreamPolicy::new(
                    "redirect-location-missing",
                    "redirect",
                    "upstream redirect lacks a valid location",
                )
                .with_host(safe_upstream_host(Some(host.clone())))
                .with_status(status)
            })?;
        request.url = next_redirect(&request.url, location, &mut visited, hop, Some(status))?;
    }
    unreachable!("bounded redirect loop always returns")
}

/// Open one validated upstream media response for the diagnostic streaminfo
/// command. Uses the same media syntax policy, redirect policy and pinned per-hop
/// DNS lookup as the relay; no listener, token or player connection is involved.
pub fn open_media_stream(resolved: &ResolvedStream) -> Result<Response> {
    open_upstream(resolved, &RelayConfig::default())
}

/// Open and check initial FLV media before accepting a CDN candidate.
pub fn probe_media_stream(resolved: &ResolvedStream) -> Result<()> {
    probe_media_stream_with_timeout(resolved, Duration::from_secs(4))
}

#[derive(Debug)]
enum MediaProbeError {
    Timeout,
    Busy,
    Header,
    Data,
    Empty,
}

impl std::fmt::Display for MediaProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Timeout => "媒体线路探测超时",
            Self::Busy => "媒体线路探测繁忙",
            Self::Header => "未读到有效 FLV 文件头",
            Self::Data => "初始 FLV 数据异常",
            Self::Empty => "未返回初始音视频数据",
        })
    }
}

impl std::error::Error for MediaProbeError {}

pub(crate) fn probe_media_stream_with_timeout(
    resolved: &ResolvedStream,
    timeout: Duration,
) -> Result<()> {
    static PROBE_WORKERS: AtomicUsize = AtomicUsize::new(0);
    struct ProbePermit;
    impl Drop for ProbePermit {
        fn drop(&mut self) {
            PROBE_WORKERS.fetch_sub(1, Ordering::Release);
        }
    }

    let timeout = timeout.min(Duration::from_secs(4));
    anyhow::ensure!(!timeout.is_zero(), MediaProbeError::Timeout);
    let deadline = Instant::now() + timeout;
    PROBE_WORKERS
        .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            (count < 4).then_some(count + 1)
        })
        .map_err(|_| MediaProbeError::Busy)?;
    let permit = ProbePermit;
    let resolved = resolved.clone();
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("media-probe".into())
        .spawn(move || {
            let _permit = permit;
            let config = RelayConfig {
                upstream_timeout: timeout,
                ..RelayConfig::default()
            };
            let result = open_upstream(&resolved, &config)
                .and_then(|response| check_probe_flv(response, deadline));
            let _ = sender.send(result);
        })?;
    receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| MediaProbeError::Timeout)?
}

fn check_probe_flv(reader: impl Read, deadline: Instant) -> Result<()> {
    let mut reader = BufReader::new(reader.take(4 * 1024 * 1024));
    flv::read_header(&mut reader).map_err(|_| MediaProbeError::Header)?;
    for _ in 0..128 {
        anyhow::ensure!(Instant::now() < deadline, MediaProbeError::Timeout);
        let Some(tag) = flv::read_tag(&mut reader).map_err(|_| MediaProbeError::Data)? else {
            break;
        };
        if matches!(tag.kind(), 8 | 9) && !tag.payload().is_empty() && !tag.is_codec_header() {
            return Ok(());
        }
    }
    Err(MediaProbeError::Empty.into())
}

#[test]
fn media_probe_rejects_status_only_and_requires_initial_flv_media() {
    let deadline = Instant::now() + Duration::from_secs(10);
    assert!(check_probe_flv(&b""[..], deadline).is_err());
    assert!(check_probe_flv(&b"<html>fixture</html>"[..], deadline).is_err());
    let mut flv_data = b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00".to_vec();
    assert!(check_probe_flv(flv_data.as_slice(), deadline).is_err());
    let init = flv::FlvTag::new(9, 0, &[0x17, 0, 0, 0, 0, 1]).unwrap();
    flv_data.extend_from_slice(init.as_bytes());
    assert!(check_probe_flv(flv_data.as_slice(), deadline).is_err());
    let keyframe = flv::FlvTag::new(9, 1, &[0x17, 1, 0, 0, 0, 1]).unwrap();
    flv_data.extend_from_slice(keyframe.as_bytes());
    assert!(check_probe_flv(flv_data.as_slice(), deadline).is_ok());
}

/// Short redacted label for a media-probe failure, safe for platform logs: a
/// policy rejection names its rule/stage, anything else stays a generic category.
pub(crate) fn upstream_failure_label(error: &anyhow::Error) -> String {
    if let Some(policy) = error.downcast_ref::<UpstreamPolicy>() {
        format!("策略拒绝({} {})", policy.stage, policy.rule)
    } else if let Some(probe) = error.downcast_ref::<MediaProbeError>() {
        probe.to_string()
    } else {
        let text = format!("{error:#}");
        if text.contains("HTTP status rejected") {
            "HTTP状态异常".to_owned()
        } else if text.contains("DNS") {
            "DNS不可用".to_owned()
        } else {
            "未响应".to_owned()
        }
    }
}

fn reject(stream: &mut TcpStream, status: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    )?;
    stream.flush()
}

/// Send a terminal rejection to a connection that has not been read, then close
/// it without a TCP reset overtaking the status line.
///
/// Windows sends RST instead of FIN when a socket is closed while its receive
/// buffer still holds unread peer data. The connection-budget rejection happens
/// before the request line is read, so a plain close can make the player observe
/// "connection reset" instead of the 503 that explains the refusal. Half-closing
/// the write side after the response and draining the already-arrived request
/// bytes keeps the status observable; the drain is bounded by a short timeout.
fn reject_unread(stream: &mut TcpStream, status: &str) {
    let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
    if reject(stream, status).is_err() {
        return;
    }
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut sink = [0_u8; 512];
    let _ = stream.read(&mut sink);
}

fn read_request(stream: &mut TcpStream, deadline: Duration) -> io::Result<String> {
    let start = Instant::now();
    let mut bytes = Vec::with_capacity(1024);
    loop {
        let remaining = deadline
            .checked_sub(start.elapsed())
            .ok_or_else(|| io::Error::new(ErrorKind::TimedOut, "request deadline"))?;
        stream.set_read_timeout(Some(remaining))?;
        let mut chunk = [0; 512];
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "request incomplete",
            ));
        }
        if bytes.len() + count > 8192 {
            return Err(io::Error::new(ErrorKind::InvalidData, "request too large"));
        }
        bytes.extend_from_slice(&chunk[..count]);
        if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
            return String::from_utf8(bytes)
                .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid HTTP request"));
        }
    }
}

fn request_query<'a>(request: &'a str, method: &str, path: &str) -> Option<&'a str> {
    let mut parts = request.lines().next().unwrap_or("").split_whitespace();
    if parts.next() != Some(method) {
        return None;
    }
    let target = parts.next()?;
    if !matches!(parts.next(), Some("HTTP/1.0" | "HTTP/1.1")) || parts.next().is_some() {
        return None;
    }
    let (actual_path, query) = target.split_once('?')?;
    (actual_path == path).then_some(query)
}

fn token_matches(query: &str, expected: &str) -> bool {
    let mut tokens = url::form_urlencoded::parse(query.as_bytes()).filter(|(key, _)| key == "t");
    let Some((_, token)) = tokens.next() else {
        return false;
    };
    if tokens.next().is_some() || token.len() != expected.len() {
        return false;
    }
    token
        .bytes()
        .zip(expected.bytes())
        .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

fn authorized(request: &str, expected: &str) -> bool {
    request_query(request, "GET", "/live.flv").is_some_and(|query| token_matches(query, expected))
}

/// Bind the player's lifetime to its own relay. This round trip completes before
/// launch returns; it sends only the PID and existing session token over loopback.
pub fn register_player(relay_url: &str, player_pid: u32) -> Result<()> {
    if player_pid == 0 {
        bail!("播放器进程号无效");
    }
    let url = url::Url::parse(relay_url).context("中转地址无效")?;
    if url.scheme() != "http"
        || url.path() != "/live.flv"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        bail!("生命周期绑定只能连接本机中转");
    }
    let ip = match url.host() {
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip),
        _ => bail!("生命周期绑定需要本机回环地址"),
    };
    if !ip.is_loopback() {
        bail!("生命周期绑定需要本机回环地址");
    }
    let port = url.port().context("中转端口缺失")?;
    let tokens: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| key == "t")
        .map(|(_, value)| value.into_owned())
        .collect();
    if tokens.len() != 1
        || tokens[0].is_empty()
        || tokens[0].len() > 128
        || !tokens[0]
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        bail!("中转会话令牌无效");
    }
    let timeout = Duration::from_secs(5);
    let mut stream = TcpStream::connect_timeout(&SocketAddr::new(ip, port), timeout)
        .context("无法连接中转生命周期通道")?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "POST /__livehub/watch?t={}&pid={player_pid} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        tokens[0]
    )?;
    let mut status = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(stream).take(1024), &mut status)?;
    if status.trim() != "HTTP/1.1 204 No Content" {
        bail!("中转未能绑定播放器生命周期");
    }
    Ok(())
}

/// Read a bounded, token-authenticated statistics snapshot from this relay only.
/// This never follows redirects, uses a proxy, or exposes the session token in
/// an error. Busy relays may reject the short-lived control request with 503.
pub fn query_statistics(relay_url: &str) -> Result<RelayStatistics> {
    let url =
        url::Url::parse(relay_url).map_err(|_| anyhow::anyhow!("invalid local relay address"))?;
    if url.scheme() != "http"
        || url.path() != "/live.flv"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        bail!("statistics require a local relay address");
    }
    let ip = match url.host() {
        Some(url::Host::Ipv4(ip)) => IpAddr::V4(ip),
        Some(url::Host::Ipv6(ip)) => IpAddr::V6(ip),
        _ => bail!("statistics require a loopback IP address"),
    };
    if !ip.is_loopback() {
        bail!("statistics require a loopback IP address");
    }
    let port = url.port().context("local relay port is missing")?;
    let tokens: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| key == "t")
        .map(|(_, value)| value.into_owned())
        .collect();
    if tokens.len() != 1
        || tokens[0].is_empty()
        || tokens[0].len() > 128
        || !tokens[0]
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        bail!("invalid relay statistics token");
    }
    let timeout = Duration::from_secs(3);
    let mut stream = TcpStream::connect_timeout(&SocketAddr::new(ip, port), timeout)
        .context("local relay statistics unavailable")?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "GET /__livehub/status?t={} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        tokens[0]
    )?;
    let mut bytes = Vec::new();
    stream.take(65_537).read_to_end(&mut bytes)?;
    if bytes.len() > 65_536 {
        bail!("relay statistics response exceeds limit");
    }
    let boundary = bytes
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .context("invalid relay statistics response")?;
    let header =
        std::str::from_utf8(&bytes[..boundary]).context("invalid relay statistics header")?;
    if !header.starts_with("HTTP/1.1 200 OK\r\n") {
        bail!("relay statistics unavailable or not authorized");
    }
    serde_json::from_slice(&bytes[boundary + 4..]).context("invalid relay statistics payload")
}

/// Write one coalesced batch to the player and account it atomically.
fn flush_player(
    stream: &mut impl Write,
    statistics: &StreamStatistics,
    write_buffer: &mut Vec<u8>,
    pending_media_tags: &mut u64,
    pending_stable: &mut bool,
) -> io::Result<()> {
    if write_buffer.is_empty() {
        return Ok(());
    }
    statistics.write_to_player(stream, write_buffer)?;
    statistics.forwarded_batch(write_buffer.len(), *pending_media_tags);
    if std::mem::take(pending_stable) {
        statistics.stable();
    }
    write_buffer.clear();
    *pending_media_tags = 0;
    Ok(())
}

fn client_gone(stream: &TcpStream) -> bool {
    // peek does not consume player bytes. This is checked before every resolve
    // and every complete tag; a stalled upstream is bounded by upstream_timeout.
    //
    // Poll with a non-blocking peek instead of a short blocking read timeout:
    // Windows rounds socket timeouts up to the system timer granularity (about
    // 15.6 ms), so a 1 ms blocking peek before every relayed tag both waited a
    // full timer tick and capped forwarding at roughly 15 tags/second. A live
    // FLV stream needs well over 50 tags/second (video and audio interleaved),
    // so that polling style made the relay fall permanently behind. The mode
    // flip is cheap (FIONBIO) and scoped to this one connection thread.
    let _ = stream.set_nonblocking(true);
    let mut byte = [0];
    let gone = match stream.peek(&mut byte) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
            ) =>
        {
            false
        }
        Err(_) => true,
    };
    let _ = stream.set_nonblocking(false);
    gone
}

fn wait_retry(stream: &TcpStream, delay: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < delay {
        if client_gone(stream) {
            return false;
        }
        thread::sleep(
            delay
                .saturating_sub(start.elapsed())
                .min(Duration::from_millis(50)),
        );
    }
    !client_gone(stream)
}

/// Upper bound on the onMetaData payload the relay is willing to parse.
const MAX_METADATA_BYTES: usize = 64 * 1024;

fn codec_from_id(id: u32) -> Option<String> {
    match id {
        2 => Some("h263".to_owned()),
        4 => Some("vp6".to_owned()),
        7 => Some("h264".to_owned()),
        12 => Some("hevc".to_owned()),
        _ => None,
    }
}

fn codec_from_name(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if lower.contains("avc") || lower.contains("h264") {
        Some("h264".to_owned())
    } else if lower.contains("hev") || lower.contains("h265") {
        Some("hevc".to_owned())
    } else {
        None
    }
}

/// Parse an FLV onMetaData AMF0 script payload into the bounded summary the mpv
/// title needs. This mirrors the diagnostic stream parser in flv.rs but works on
/// the tag the relay already read, so the launch-time hints cost no extra
/// connection. Unsupported AMF0 kinds end the scan instead of guessing.
fn parse_metadata(payload: &[u8]) -> Option<RelayStreamInfo> {
    if payload.first() != Some(&0x02) {
        return None;
    }
    let mut p = 1usize;
    let name_len = usize::from(u16::from_be_bytes([*payload.get(p)?, *payload.get(p + 1)?]));
    p += 2 + name_len;
    let table = *payload.get(p)?;
    p += match table {
        0x08 => 5,
        0x03 => 1,
        _ => return None,
    };
    let mut info = RelayStreamInfo::default();
    let mut found = false;
    while p + 3 <= payload.len() {
        if payload[p..p + 3] == [0, 0, 9] {
            break;
        }
        let key_len = usize::from(u16::from_be_bytes([payload[p], payload[p + 1]]));
        p += 2;
        if key_len == 0 || p + key_len >= payload.len() {
            break;
        }
        let key = String::from_utf8_lossy(&payload[p..p + key_len]).into_owned();
        p += key_len;
        let marker = payload[p];
        p += 1;
        match marker {
            0x00 => {
                if p + 8 > payload.len() {
                    break;
                }
                let value = f64::from_be_bytes(payload[p..p + 8].try_into().unwrap());
                p += 8;
                match key.as_str() {
                    "width" => {
                        info.width = value.max(0.0).round() as u32;
                        found = true;
                    }
                    "height" => {
                        info.height = value.max(0.0).round() as u32;
                        found = true;
                    }
                    "framerate" => {
                        info.fps = value.max(0.0);
                        found = true;
                    }
                    "videodatarate" => {
                        info.video_kbps = value.max(0.0).round() as u32;
                        found = true;
                    }
                    "videocodecid" => {
                        info.codec = codec_from_id(value.max(0.0).round() as u32);
                        found |= info.codec.is_some();
                    }
                    _ => {}
                }
            }
            0x01 => p += 1,
            0x02 => {
                if p + 2 > payload.len() {
                    break;
                }
                let len = usize::from(u16::from_be_bytes([payload[p], payload[p + 1]]));
                if p + 2 + len > payload.len() {
                    break;
                }
                if key.as_str() == "codecname" && info.codec.is_none() {
                    info.codec =
                        codec_from_name(&String::from_utf8_lossy(&payload[p + 2..p + 2 + len]));
                }
                p += 2 + len;
            }
            0x0c => {
                if p + 4 > payload.len() {
                    break;
                }
                let len = u32::from_be_bytes(payload[p..p + 4].try_into().unwrap()) as usize;
                if p + 4 + len > payload.len() {
                    break;
                }
                p += 4 + len;
            }
            0x05 | 0x06 => {}
            0x0b => p += 10,
            _ => break,
        }
    }
    (found || info.codec.is_some()).then_some(info)
}

/// The connection thread remains responsive while a platform worker waits on
/// blocking HTTP or a verification refresh.
const RESOLVE_POLL_INTERVAL: Duration = Duration::from_millis(25);
const RESOLVE_DEADLINE: Duration = Duration::from_secs(35);
const MAX_RESOLVER_WORKERS: usize = 8;

struct ResolverSlot(Arc<AtomicUsize>);

impl ResolverSlot {
    fn acquire(workers: &Arc<AtomicUsize>) -> Option<Self> {
        workers
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
                (active < MAX_RESOLVER_WORKERS).then_some(active + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(workers)))
    }
}

impl Drop for ResolverSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One resolver call made while the player connection stays observable.
enum ResolveAttempt {
    Resolved(ResolvedStream),
    Failed(anyhow::Error),
    PlayerGone,
}

/// Run `resolver.resolve()` on a worker thread instead of the connection thread,
/// then wait for its result in short slices while polling the player socket. A
/// player that closes during a long resolve (e.g. the Douyin verification refresh)
/// makes this return promptly. A worker retains its permit until it really stops.
fn resolve_while_player_connected(
    resolver: Arc<dyn StreamResolver>,
    stream: &TcpStream,
    workers: &Arc<AtomicUsize>,
) -> ResolveAttempt {
    // A disconnected player can also reach this path after a warm-up wait.
    if client_gone(stream) {
        return ResolveAttempt::PlayerGone;
    }
    let Some(slot) = ResolverSlot::acquire(workers) else {
        return ResolveAttempt::Failed(anyhow::anyhow!("upstream resolver is busy"));
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = Arc::clone(&cancelled);
    let deadline = Instant::now() + RESOLVE_DEADLINE;
    let (sender, receiver) = mpsc::sync_channel(1);
    if thread::Builder::new()
        .name("relay-upstream-resolve".into())
        .spawn(move || {
            let _slot = slot;
            let _ = sender.send(resolver.resolve_cancellable(&worker_cancelled));
        })
        .is_err()
    {
        return ResolveAttempt::Failed(anyhow::anyhow!("upstream resolver worker could not start"));
    }
    loop {
        match receiver.recv_timeout(RESOLVE_POLL_INTERVAL) {
            Ok(Ok(resolved)) => return ResolveAttempt::Resolved(resolved),
            Ok(Err(error)) => return ResolveAttempt::Failed(error),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if client_gone(stream) {
                    cancelled.store(true, Ordering::Release);
                    return ResolveAttempt::PlayerGone;
                }
                if Instant::now() >= deadline {
                    cancelled.store(true, Ordering::Release);
                    return ResolveAttempt::Failed(anyhow::anyhow!(
                        "upstream resolution deadline elapsed"
                    ));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return ResolveAttempt::Failed(anyhow::anyhow!("upstream resolver worker stopped"));
            }
        }
    }
}

/// A complete tag should not wait for a partial header or payload behind it.
/// This is only a batching decision; the FLV reader still validates every tag.
fn complete_tag_buffered(data: &[u8]) -> bool {
    data.len() >= 15
        && data.len()
            >= 15 + ((data[1] as usize) << 16 | (data[2] as usize) << 8 | data[3] as usize)
}

/// A per-read timeout cannot stop an incomplete FLV tag trickling in forever.
/// Wrap the buffered reader's source so only actual refills poll the player,
/// at most once per interval, even inside a single read_exact.
struct FrameSource<'a> {
    body: prefetch::Body,
    player: &'a TcpStream,
    next_poll: Instant,
    deadline: Instant,
    stopped: Option<RelayFailure>,
}

impl Read for FrameSource<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let now = Instant::now();
        if now >= self.next_poll {
            self.next_poll = now + PLAYER_POLL_INTERVAL;
            if client_gone(self.player) {
                self.stopped = Some(RelayFailure::PlayerDisconnected);
                return Err(ErrorKind::ConnectionAborted.into());
            }
        }
        if now >= self.deadline {
            self.stopped = Some(RelayFailure::MediaNotAdvancing);
            return Err(ErrorKind::TimedOut.into());
        }
        self.body.read(buf)
    }
}

fn pump(
    stream: &mut TcpStream,
    config: &RelayConfig,
    resolver: &Arc<dyn StreamResolver>,
    lifetime: &PlayerLifetime,
    statistics: Arc<Mutex<RelayStatistics>>,
    confirmed_offline: &AtomicBool,
    resolver_workers: &Arc<AtomicUsize>,
    warmup: &Arc<prefetch::Warmup>,
) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(config.write_timeout))?;
    let request = match read_request(stream, config.request_timeout) {
        Ok(request) => request,
        Err(_) => {
            let _ = reject(stream, "400 Bad Request");
            return Ok(());
        }
    };
    if let Some(query) = request_query(&request, "POST", "/__livehub/watch") {
        if !token_matches(query, &config.token) {
            reject(stream, "403 Forbidden")?;
            return Ok(());
        }
        let pids: Vec<_> = url::form_urlencoded::parse(query.as_bytes())
            .filter(|(key, _)| key == "pid")
            .map(|(_, value)| value.parse::<u32>())
            .collect();
        let pid = match pids.as_slice() {
            [Ok(pid)] if *pid > 0 => *pid,
            _ => {
                reject(stream, "400 Bad Request")?;
                return Ok(());
            }
        };
        let status = if lifetime.register(pid).is_ok() {
            "204 No Content"
        } else {
            "409 Conflict"
        };
        relay_log(
            config.log_dir.as_deref(),
            if status == "204 No Content" {
                diag::Level::Info
            } else {
                diag::Level::Warn
            },
            &format!("player lifetime registration pid={pid}: {status}"),
        );
        reject(stream, status)?;
        return Ok(());
    }
    if let Some(query) = request_query(&request, "GET", "/__livehub/status") {
        if !token_matches(query, &config.token) {
            reject(stream, "403 Forbidden")?;
            return Ok(());
        }
        let snapshot = snapshot_with_timing(&statistics);
        let body = serde_json::to_vec(&snapshot)?;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(&body)?;
        return Ok(());
    }
    if !authorized(&request, &config.token) {
        let mut snapshot = statistics.lock().unwrap_or_else(|error| error.into_inner());
        snapshot.rejected_requests = snapshot.rejected_requests.saturating_add(1);
        drop(snapshot);
        relay_log(
            config.log_dir.as_deref(),
            diag::Level::Warn,
            "rejected relay request (missing or mismatched session token)",
        );
        reject(stream, "403 Forbidden")?;
        return Ok(());
    }
    {
        let mut snapshot = statistics.lock().unwrap_or_else(|error| error.into_inner());
        snapshot.media_get_requests = snapshot.media_get_requests.saturating_add(1);
    }
    // A player can reopen the media URL after EOF. Only an explicit offline
    // result with waiting disabled is final for this relay session.
    if confirmed_offline.load(Ordering::Acquire) {
        reject(stream, "410 Gone")?;
        return Ok(());
    }
    let mut statistics = StreamStatistics::begin(statistics, config.log_dir.clone());
    statistics.trace = warmup.trace.clone();
    if let Some(trace) = &statistics.trace {
        trace.mark("media_request");
    }
    // Some PotPlayer builds stop consuming an unframed, open-ended HTTP
    // response at a 4 GiB boundary. Keep legacy framing for all other clients.
    statistics.chunked = request
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(2))
        == Some("HTTP/1.1")
        && request_query(&request, "GET", "/live.flv")
            .is_some_and(|q| q.split('&').any(|field| field == "player=potplayer"));
    let http_header: &[u8] = if statistics.chunked {
        b"HTTP/1.1 200 OK\r\nContent-Type: video/x-flv\r\nTransfer-Encoding: chunked\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n"
    } else {
        b"HTTP/1.1 200 OK\r\nContent-Type: video/x-flv\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n"
    };
    if let Err(error) = stream.write_all(http_header) {
        statistics.finish(
            RelayConnectionState::WriteFailed,
            Some(RelayFailure::PlayerWriteFailed),
        );
        return Err(error.into());
    }
    let result = pump_response(
        stream,
        config,
        resolver,
        confirmed_offline,
        resolver_workers,
        &statistics,
        warmup,
    );
    if result.is_ok() && statistics.chunked && !client_gone(stream) {
        stream.write_all(b"0\r\n\r\n")?;
    }
    result
}

fn pump_response(
    stream: &TcpStream,
    config: &RelayConfig,
    resolver: &Arc<dyn StreamResolver>,
    confirmed_offline: &AtomicBool,
    resolver_workers: &Arc<AtomicUsize>,
    statistics: &StreamStatistics,
    warmup: &Arc<prefetch::Warmup>,
) -> Result<()> {
    let mut output = stream;
    let mut initial = true;
    let mut timeline = ReconnectTimeline::default();
    let mut header_sent = false;
    let mut reconnect = false;
    let mut consecutive_failures = 0usize;
    // A productive segment that ends is a normal CDN boundary, not a failure:
    // reconnect quickly so the player is not starved for the whole backoff.
    let mut last_segment_stable = false;
    let mut reported_jumps = 0_u64;
    // Read-only synchronization diagnostics: clock generations, stale-tail drops
    // and the latest A/V interleave in both the input and output clocks. They are
    // published at most once per second so per-tag work stays unchanged.
    let mut reported_discarded = 0_u64;
    let mut reported_epochs = 0_u64;
    let mut next_clock_report = Instant::now();
    let mut media_high_water: [Option<u32>; 2] = [None, None];
    'attempts: loop {
        if client_gone(stream) {
            statistics.finish(
                RelayConnectionState::PlayerDisconnected,
                Some(RelayFailure::PlayerDisconnected),
            );
            return Ok(());
        }
        if reconnect {
            timeline.begin_reconnect();
            let reconnect_delay = if last_segment_stable {
                config.retry_delay.min(MEDIA_SEGMENT_RETRY_DELAY)
            } else {
                config.retry_delay
            };
            if !wait_retry(stream, reconnect_delay.max(MIN_RETRY_DELAY)) {
                statistics.finish(
                    RelayConnectionState::PlayerDisconnected,
                    Some(RelayFailure::PlayerDisconnected),
                );
                return Ok(());
            }
        }
        statistics.attempt(reconnect);
        reconnect = true;
        let mut progress = MediaProgress::default();
        let segment_failure = 'segment: {
            let mut prepared = None;
            let first = std::mem::take(&mut initial);
            let attempt = if confirmed_offline.load(Ordering::Acquire) {
                ResolveAttempt::Failed(ResolveUnavailable("offline").into())
            } else if first && let Some(warm) = warmup.take(stream, statistics) {
                prepared = Some(warm.body);
                ResolveAttempt::Resolved(warm.stream)
            } else {
                resolve_while_player_connected(Arc::clone(resolver), stream, resolver_workers)
            };
            let resolved = match attempt {
                ResolveAttempt::Resolved(resolved) => resolved,
                ResolveAttempt::Failed(error) => {
                    if let Some(confirmed) = error.downcast_ref::<ResolveUnavailable>() {
                        if confirmed.0 == "offline" {
                            confirmed_offline.store(true, Ordering::Release);
                        }
                        statistics.update(|_, record| {
                            record.state = RelayConnectionState::Ended;
                            record.waiting_state = Some(confirmed.0.to_owned());
                            record.last_error = None;
                        });
                        statistics.log(
                            diag::Level::Info,
                            format!("confirmed {}: stream ended", confirmed.0),
                        );
                        return Ok(());
                    }
                    if let Some(waiting) = error.downcast_ref::<ResolveWaiting>() {
                        if matches!(
                            waiting.state.as_str(),
                            "offline" | "replay_unavailable" | "verification"
                        ) {
                            statistics.waiting(&waiting.state);
                            let delay = waiting
                                .retry_after
                                .clamp(Duration::from_secs(1), Duration::from_secs(60));
                            if !wait_retry(stream, delay) {
                                statistics.finish(
                                    RelayConnectionState::PlayerDisconnected,
                                    Some(RelayFailure::PlayerDisconnected),
                                );
                                return Ok(());
                            }
                            // This known room state is not a failed media retry.
                            // Keep timeline watermarks and its pending catch-up,
                            // but do not add another generic retry delay.
                            reconnect = false;
                            continue 'attempts;
                        }
                    }
                    break 'segment RelayFailure::ResolveFailed;
                }
                // A blocking platform call may still be finishing its own bound.
                ResolveAttempt::PlayerGone => {
                    statistics.finish(
                        RelayConnectionState::PlayerDisconnected,
                        Some(RelayFailure::PlayerDisconnected),
                    );
                    return Ok(());
                }
            };
            if client_gone(stream) {
                statistics.finish(
                    RelayConnectionState::PlayerDisconnected,
                    Some(RelayFailure::PlayerDisconnected),
                );
                return Ok(());
            }
            let response = match prepared.unwrap_or_else(|| {
                open_upstream(&resolved, config)
                    .inspect_err(|_| resolver.discard_failed_stream(&resolved))
                    .map(|response| Box::new(response) as prefetch::Body)
            }) {
                Ok(response) => response,
                Err(error) if error.downcast_ref::<UpstreamPolicy>().is_some() => {
                    // Persist the redacted rule/stage/host/status before closing:
                    // this is the evidence needed to review a CDN policy gap.
                    if let Some(policy) = error.downcast_ref::<UpstreamPolicy>() {
                        statistics.policy_rejected(policy);
                    }
                    statistics.finish(
                        RelayConnectionState::PolicyRejected,
                        Some(RelayFailure::UpstreamPolicyRejected),
                    );
                    return Err(error);
                }
                Err(_) => break 'segment RelayFailure::ConnectFailed,
            };
            let now = Instant::now();
            let mut upstream = BufReader::with_capacity(
                UPSTREAM_READ_BUFFER,
                FrameSource {
                    body: response,
                    player: stream,
                    next_poll: now,
                    deadline: now + MEDIA_PROGRESS_TIMEOUT,
                    stopped: None,
                },
            );
            let header = match flv::read_header(&mut upstream) {
                Ok(header) => header,
                Err(_) => {
                    let stopped = upstream.get_ref().stopped;
                    if stopped == Some(RelayFailure::PlayerDisconnected) {
                        statistics.finish(RelayConnectionState::PlayerDisconnected, stopped);
                        return Ok(());
                    }
                    resolver.discard_failed_stream(&resolved);
                    break 'segment stopped.unwrap_or(RelayFailure::InvalidFlv);
                }
            };
            if !header_sent {
                // A player write error always ends the session, never a retry.
                if let Err(error) = statistics.write_to_player(&mut output, &header) {
                    statistics.finish(
                        RelayConnectionState::WriteFailed,
                        Some(RelayFailure::PlayerWriteFailed),
                    );
                    return Err(error.into());
                }
                statistics.forwarded(header.len(), false);
                header_sent = true;
            }
            let mut tag_buffer = Vec::new();
            let mut write_buffer = Vec::with_capacity(WRITE_BATCH_BYTES * 2);
            let mut pending_media_tags = 0_u64;
            let mut pending_stable = false;
            let mut watchdog = TrackWatchdog::start(header[4], media_high_water);
            // Measure A/V interleave only within one response and clock epoch.
            let mut clock_epoch = timeline.epochs();
            let mut last_raw_ts = [None; 2];
            let mut last_out_ts = [None; 2];
            // Some encoders write a codec header before onMetaData. Inspect
            // only the early tags of the already-open production stream.
            let mut metadata_remaining = 16;
            loop {
                // Time spent writing to a paused player is not an upstream stall.
                let read_start = Instant::now();
                upstream.get_mut().deadline = read_start + MEDIA_PROGRESS_TIMEOUT;
                let mut tag = match flv::read_tag_reusing(&mut upstream, &mut tag_buffer) {
                    Ok(Some(tag)) => {
                        if metadata_remaining > 0 {
                            metadata_remaining -= 1;
                            if tag.kind() == 18 && tag.payload().len() <= MAX_METADATA_BYTES {
                                if let Some(info) = parse_metadata(tag.payload()) {
                                    statistics.stream_info(info);
                                    metadata_remaining = 0;
                                }
                            }
                        }
                        tag
                    }
                    ended => {
                        let stopped = upstream.get_ref().stopped;
                        if stopped == Some(RelayFailure::PlayerDisconnected) {
                            statistics.finish(RelayConnectionState::PlayerDisconnected, stopped);
                            return Ok(());
                        }
                        if let Err(error) = flush_player(
                            &mut output,
                            statistics,
                            &mut write_buffer,
                            &mut pending_media_tags,
                            &mut pending_stable,
                        ) {
                            statistics.finish(
                                RelayConnectionState::WriteFailed,
                                Some(RelayFailure::PlayerWriteFailed),
                            );
                            return Err(error.into());
                        }
                        if !progress.stable || stopped.is_some() {
                            resolver.discard_failed_stream(&resolved);
                        }
                        if let Some(reason) = stopped {
                            break 'segment reason;
                        }
                        break 'segment if ended.is_ok() {
                            RelayFailure::UpstreamEof
                        } else {
                            RelayFailure::ReadFailed
                        };
                    }
                };
                let arrival = Instant::now();
                watchdog.read_for(arrival.duration_since(read_start));
                let media = matches!(tag.kind(), 8 | 9)
                    && !tag.is_codec_header()
                    && !tag.payload().is_empty();
                let video = tag.kind() == 9 && media;
                let raw_timestamp = tag.timestamp();
                let accepted = timeline.accept(&mut tag);
                if video {
                    let pts = accepted.then(|| keyframe::video_pts(&tag)).flatten();
                    statistics.video_arrived(
                        arrival,
                        pts,
                        timeline.epochs(),
                        pts.is_some() && tag.payload().first() == Some(&0x17),
                    );
                }
                if accepted {
                    if clock_epoch != timeline.epochs() {
                        clock_epoch = timeline.epochs();
                        last_raw_ts = [None; 2];
                        last_out_ts = [None; 2];
                    }
                    if timeline.jumps() != reported_jumps {
                        reported_jumps = timeline.jumps();
                        statistics.timeline_jump(timeline.last_jump_ms());
                    }
                    if media {
                        let slot = if tag.kind() == 8 { 0 } else { 1 };
                        watchdog.observe_media(slot, tag.timestamp(), &mut media_high_water);
                        last_raw_ts[slot] = Some(raw_timestamp);
                        last_out_ts[slot] = Some(tag.timestamp());
                        pending_media_tags = pending_media_tags.saturating_add(1);
                    }
                    write_buffer.extend_from_slice(tag.as_bytes());
                    pending_stable |= progress.observe(&tag);
                }
                if timeline.exhausted() {
                    statistics.timeline_exhausted();
                    statistics.finish(RelayConnectionState::Ended, None);
                    bail!("媒体时间线已超出FLV可表示范围，请重新打开会话");
                }
                // Recycle the framing allocation (the common case); a rare
                // very large tag is freed instead of pinning its buffer.
                if tag.as_bytes().len() <= TAG_RECYCLE_LIMIT {
                    tag_buffer = tag.into_bytes();
                }
                let media_stalled = watchdog.stalled();
                if media_stalled
                    || write_buffer.len() >= WRITE_BATCH_BYTES
                    || !complete_tag_buffered(upstream.buffer())
                {
                    if let Err(error) = flush_player(
                        &mut output,
                        statistics,
                        &mut write_buffer,
                        &mut pending_media_tags,
                        &mut pending_stable,
                    ) {
                        statistics.finish(
                            RelayConnectionState::WriteFailed,
                            Some(RelayFailure::PlayerWriteFailed),
                        );
                        return Err(error.into());
                    }
                }
                if media_stalled {
                    resolver.discard_failed_stream(&resolved);
                    break 'segment RelayFailure::MediaNotAdvancing;
                }
                // Publish read-only synchronization diagnostics at most once a
                // second (also while a whole stale generation is being dropped,
                // when no player write would otherwise trigger a report). Tag
                // forwarding itself stays unchanged between reports.
                if Instant::now() >= next_clock_report {
                    next_clock_report = Instant::now() + Duration::from_secs(1);
                    if timeline.discarded_epoch_tail() != reported_discarded {
                        reported_discarded = timeline.discarded_epoch_tail();
                        statistics.timeline_tail_discarded(reported_discarded);
                    }
                    if timeline.epochs() != reported_epochs {
                        reported_epochs = timeline.epochs();
                        statistics.timeline_generations(reported_epochs);
                    }
                    statistics.clock_state(
                        timeline.shift_ms(),
                        av_delta_ms(last_raw_ts),
                        av_delta_ms(last_out_ts),
                    );
                }
            }
        };
        // A one-sided stall can have plenty of bytes from the other track.
        // Count it against the retry budget and use the normal failure delay.
        let productive = progress.stable && segment_failure != RelayFailure::MediaNotAdvancing;
        if productive {
            consecutive_failures = 0;
        } else {
            consecutive_failures = consecutive_failures.saturating_add(1);
        }
        last_segment_stable = productive;
        statistics.interrupted(segment_failure, consecutive_failures, productive);
        if config.max_reconnects == 0 {
            statistics.finish(RelayConnectionState::Ended, None);
            return Ok(());
        }
        if consecutive_failures > config.max_reconnects {
            statistics.finish(
                RelayConnectionState::Exhausted,
                Some(RelayFailure::RetryBudgetExhausted),
            );
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn independent_relay_ignores_detachment_from_a_different_session_or_player() {
        let lifetime = PlayerLifetime {
            required: true,
            registration_deadline: Instant::now() + Duration::from_secs(10),
            process: Mutex::new(None),
        };
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("session");
        let slot = dir.path().join("session.metrics1");
        let pid = std::process::id();
        let stamp = jiff::Timestamp::now().as_second();
        let marker = |owner| format!("v3 {stamp} {owner} - - - - waiting - detached 2\n");
        std::fs::write(&slot, marker(pid)).unwrap();
        assert!(!lifetime.mpv_detached(&state));
        lifetime.register(pid).unwrap();
        assert!(lifetime.mpv_detached(&state));
        assert!(!lifetime.mpv_detached(&dir.path().join("other")));
        std::fs::write(&slot, marker(pid + 1)).unwrap();
        assert!(!lifetime.mpv_detached(&state));
        assert!(!lifetime.should_exit());
    }

    #[test]
    fn relay_batching_never_waits_on_an_incomplete_tag() {
        let tag = flv::FlvTag::new(9, 100, &[0x27; 70000]).unwrap();
        let data = tag.as_bytes();
        for n in [0, 1, 3, 4, 11, 15, 65536, data.len() - 1] {
            assert!(!complete_tag_buffered(&data[..n]));
        }
        assert!(complete_tag_buffered(data));
    }

    #[test]
    fn expired_frame_deadline_stops_even_a_readable_source() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (player, _) = listener.accept().unwrap();
        let now = Instant::now();
        let mut source = FrameSource {
            body: Box::new(io::Cursor::new(b"partial")),
            player: &player,
            next_poll: now + PLAYER_POLL_INTERVAL,
            deadline: now,
            stopped: None,
        };
        let error = source.read_exact(&mut [0]).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        assert_eq!(source.stopped, Some(RelayFailure::MediaNotAdvancing));
    }

    #[test]
    fn stable_media_is_accounted_only_after_downstream_write_succeeds() {
        let storage = Arc::new(Mutex::new(RelayStatistics::default()));
        let statistics = StreamStatistics::begin(Arc::clone(&storage), None);
        let mut payload = b"synthetic media batch".to_vec();
        let mut tags = STABLE_MEDIA_TAGS;
        let mut stable = true;
        let mut failing_writer: &mut [u8] = &mut [];
        assert!(
            flush_player(
                &mut failing_writer,
                &statistics,
                &mut payload,
                &mut tags,
                &mut stable
            )
            .is_err()
        );
        assert_eq!(storage.lock().unwrap().stable_segments, 0);
        assert!(stable);

        let mut destination = Vec::new();
        flush_player(
            &mut destination,
            &statistics,
            &mut payload,
            &mut tags,
            &mut stable,
        )
        .unwrap();
        let snapshot = storage.lock().unwrap();
        assert_eq!(snapshot.stable_segments, 1);
        assert_eq!(snapshot.forwarded_tags, STABLE_MEDIA_TAGS);
        assert_eq!(destination, b"synthetic media batch");
        assert!(!stable);
    }

    #[test]
    fn probe_metadata_does_not_override_the_active_media_summary() {
        let store = Arc::new(Mutex::new(RelayStatistics::default()));
        let width = || snapshot_with_timing(&store).stream_info.map(|i| i.width);
        let info = |width| RelayStreamInfo {
            width,
            ..Default::default()
        };
        let primary = StreamStatistics::begin(store.clone(), None);
        primary.attempt(false);
        primary.stream_info(info(1920));
        assert_eq!(width(), None);
        primary.forwarded(256, true);
        assert_eq!(width(), Some(1920));
        let probe = StreamStatistics::begin(store.clone(), None);
        probe.attempt(false);
        probe.stream_info(info(640));
        probe.forwarded(32, false);
        assert_eq!(width(), Some(1920));
        probe.forwarded(256, true);
        assert_eq!(width(), Some(640));
        drop(probe);
        assert_eq!(width(), Some(1920));
        primary.clock_state(0, Some(40), Some(40));
        primary.interrupted(RelayFailure::ReadFailed, 1, false);
        assert_eq!(width(), None);
        primary.attempt(true);
        assert_eq!(width(), None);
        let snapshot = snapshot_with_timing(&store);
        assert_eq!(snapshot.connections[0].av_delta_in_ms, None);
        assert_eq!(snapshot.connections[0].av_delta_out_ms, None);
        primary.forwarded(256, true);
        assert_eq!(width(), None);
        primary.stream_info(info(1280));
        assert_eq!(width(), Some(1280));
        primary.finish(RelayConnectionState::Ended, None);
        assert_eq!(width(), Some(1280));
    }

    #[test]
    fn completed_probe_cannot_revive_stalled_media_or_reset_the_player_bitrate() {
        use crate::core::Platform;
        use crate::playback::{HintSpec, PlaybackEvent, RelayTelemetry, SessionHints};
        use crate::room_state::{RoomObservation, RoomState};
        let store = Arc::new(Mutex::new(RelayStatistics::default()));
        let dir = tempfile::tempdir().unwrap();
        let mut spec = HintSpec::new(Platform::Douyin, "123", "synthetic", "synthetic");
        spec.relay = true;
        let hints = SessionHints::prepare_in(dir.path(), spec).unwrap();
        let start = Instant::now();
        let sample = |seconds| {
            let telemetry = RelayTelemetry::from_statistics(&snapshot_with_timing(&store));
            hints.observe_at(
                &PlaybackEvent::RelayStatistics { telemetry },
                start + Duration::from_secs(seconds),
            );
        };
        let state = || std::fs::read_to_string(&hints.paths().state).unwrap();
        let bitrate = || std::fs::read_to_string(&hints.paths().bitrate).unwrap();
        let primary = StreamStatistics::begin(store.clone(), None);
        primary.attempt(false);
        primary.forwarded_batch(512, 100);
        sample(0);
        primary.forwarded_batch(2_000_000, 100);
        sample(2);
        assert_eq!(bitrate(), "8000");
        let offline = RoomObservation {
            state: RoomState::Offline,
            title: None,
            note: String::new(),
        };
        hints.observe_room(&offline);
        let probe = StreamStatistics::begin(store.clone(), None);
        probe.attempt(false);
        probe.forwarded(4096, true);
        drop(probe);
        sample(4);
        assert_eq!(snapshot_with_timing(&store).forwarded_tags, 201);
        assert_eq!(state(), "OFFLINE");
        assert_eq!(bitrate(), "8000");
        primary.forwarded_batch(2_000_000, 2);
        sample(6);
        assert_eq!(state(), "LIVE");
        let overlapping = StreamStatistics::begin(store.clone(), None);
        overlapping.attempt(false);
        overlapping.forwarded(3_000_000, true);
        sample(7);
        drop(overlapping);
        primary.forwarded_batch(2_000_000, 2);
        sample(8);
        assert_eq!(bitrate(), "8000");
        drop(primary);
        hints.observe_room(&offline);
        let replacement = StreamStatistics::begin(store.clone(), None);
        replacement.attempt(false);
        replacement.forwarded(512, true);
        sample(10);
        assert_eq!(state(), "LIVE");
        assert_eq!(bitrate(), "");
    }

    #[test]
    fn failed_probe_does_not_override_the_current_stream_failure_streak() {
        use crate::playback::RelayTelemetry;
        let store = Arc::new(Mutex::new(RelayStatistics::default()));
        let telemetry = || RelayTelemetry::from_statistics(&snapshot_with_timing(&store));
        let primary = StreamStatistics::begin(store.clone(), None);
        primary.attempt(false);
        primary.forwarded(256, true);
        let probe = StreamStatistics::begin(store.clone(), None);
        for attempt in 1..=3 {
            probe.attempt(attempt > 1);
            probe.interrupted(RelayFailure::ConnectFailed, attempt, false);
        }
        assert_eq!(telemetry().state, "streaming");
        assert_eq!(telemetry().consecutive_failures, 0);
        probe.finish(RelayConnectionState::PlayerDisconnected, None);
        drop(probe);
        primary.interrupted(RelayFailure::ReadFailed, 1, false);
        assert_eq!(telemetry().consecutive_failures, 1);
        primary.attempt(true);
        primary.forwarded(256, true);
        primary.stable();
        let current = telemetry();
        assert_eq!(current.state, "streaming");
        assert_eq!(current.consecutive_failures, 0);
        assert_eq!(current.failures, 4);
    }

    #[test]
    fn edge_hint_requires_fresh_unambiguous_video_and_tracks_epochs() {
        use crate::playback::RelayTelemetry;
        let store = Arc::new(Mutex::new(RelayStatistics::default()));
        let stats = StreamStatistics::begin(store.clone(), None);
        let edge = || RelayTelemetry::from_statistics(&snapshot_with_timing(&store)).video_edge;
        stats.attempt(false);
        stats.forwarded(100, true);
        assert!(edge().is_none());
        stats.video_arrived(Instant::now(), Some(9100), 0, true);
        stats.video_arrived(Instant::now(), Some(9010), 0, false);
        assert_eq!(edge().unwrap().pts_ms, 9100);
        let other = StreamStatistics::begin(store.clone(), None);
        assert!(edge().is_none());
        drop(other);
        stats.video_arrived(
            Instant::now() - Duration::from_secs(2),
            Some(9800),
            0,
            false,
        );
        assert!(edge().is_none());
        stats.attempt(true);
        stats.forwarded(100, true);
        assert!(edge().is_none());
        stats.video_arrived(Instant::now(), Some(1000), 1, true);
        let after = edge().unwrap();
        assert_eq!((after.pts_ms, after.epoch, after.attempt), (1000, 1, 2));
        stats.video_arrived(Instant::now(), None, 1, false);
        assert!(edge().is_none());
    }

    #[test]
    fn write_wait_is_visible_and_timeouts_do_not_advance_progress() {
        struct Timeout(Arc<Mutex<RelayStatistics>>);
        impl Write for Timeout {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                let snap = snapshot_with_timing(&self.0);
                let r = &snap.connections[0];
                assert!(r.flow.writing_ms.is_some());
                assert_eq!(r.forwarded_bytes, 0);
                Err(io::ErrorKind::TimedOut.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let store = Arc::new(Mutex::new(RelayStatistics::default()));
        let stats = StreamStatistics::begin(store.clone(), None);
        stats.video_arrived(Instant::now() - Duration::from_secs(5), None, 0, false);
        assert!(
            stats
                .write_to_player(&mut Timeout(store.clone()), b"video")
                .is_err()
        );
        let snap = snapshot_with_timing(&store);
        let r = &snap.connections[0];
        assert_eq!(r.flow.video_tags, 1);
        assert!(r.flow.video_age_ms.unwrap() >= 5000);
        assert_eq!(r.flow.write_timeouts, 1);
        assert_eq!(r.flow.write_age_ms, None);
        assert_eq!(r.flow.writing_ms, None);
        assert_eq!(r.forwarded_bytes, 0);
        let wire = serde_json::to_string(&snap).unwrap();
        assert!(!wire.contains("written_at") && !wire.contains("video_at"));
        let mut legacy = serde_json::to_value(&snap).unwrap();
        legacy["connections"][0]
            .as_object_mut()
            .unwrap()
            .remove("flow");
        let restored: RelayStatistics = serde_json::from_value(legacy).unwrap();
        assert!(restored.connections[0].flow.video_age_ms.is_none());
    }

    #[test]
    fn resolving_workers_hold_their_slots_until_drop() {
        let workers = Arc::new(AtomicUsize::new(0));
        let mut permits = (0..MAX_RESOLVER_WORKERS)
            .map(|_| ResolverSlot::acquire(&workers).unwrap())
            .collect::<Vec<_>>();
        assert!(ResolverSlot::acquire(&workers).is_none());
        drop(permits.pop());
        permits.push(ResolverSlot::acquire(&workers).unwrap());
        drop(permits);
        assert_eq!(workers.load(Ordering::Acquire), 0);
    }
    #[test]
    fn rejects_wrong_method_path_token_and_duplicate_tokens() {
        for target in [
            "/live.flv",
            "/other?t=secret",
            "/live.flv?t=wrong",
            "/live.flv?t=secret&t=wrong",
        ] {
            assert!(!authorized(
                &format!("GET {target} HTTP/1.1\r\n\r\n"),
                "secret"
            ));
        }
        assert!(!authorized(
            "POST /live.flv?t=secret HTTP/1.1\r\n\r\n",
            "secret"
        ));
        assert!(authorized(
            "GET /live.flv?t=secret HTTP/1.1\r\n\r\n",
            "secret"
        ));
    }

    #[test]
    fn dns_policy_excludes_local_reserved_and_mapped_addresses() {
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "198.18.0.1",
            "192.0.2.1",
            "224.0.0.1",
            "0.0.0.0",
            "::1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
        assert!(is_public("8.8.8.8".parse().unwrap()));
        assert!(is_public("2606:4700:4700::1111".parse().unwrap()));
    }

    /// Synthetic media DNS: host -> raw address answers with the hop port applied.
    /// No lookup leaves the process; each test decides the answer set.
    struct FakeMediaDns(std::collections::BTreeMap<&'static str, Vec<IpAddr>>);

    impl FakeMediaDns {
        fn new(entries: &[(&'static str, &[&str])]) -> Self {
            let mut map = std::collections::BTreeMap::new();
            for (host, addresses) in entries {
                map.insert(
                    *host,
                    addresses
                        .iter()
                        .map(|address| address.parse().unwrap())
                        .collect(),
                );
            }
            Self(map)
        }
    }

    impl MediaDnsResolver for FakeMediaDns {
        fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>> {
            Ok(self
                .0
                .get(host)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect())
        }
    }

    /// Resolver that stalls past the caller deadline, used to prove the DNS worker
    /// deadline and in-flight budget behave without any real lookup.
    struct BlockingMediaDns(Duration);

    impl MediaDnsResolver for BlockingMediaDns {
        fn resolve(&self, _host: &str, _port: u16) -> Result<Vec<SocketAddr>> {
            thread::sleep(self.0);
            Ok(Vec::new())
        }
    }

    #[test]
    fn initial_media_request_keeps_the_original_scheme_and_accepts_an_unknown_public_cdn() {
        let config = RelayConfig::default();
        for (address, scheme) in [
            (
                "http://pull-flv-new-cdn.example/live.flv?synthetic=1",
                "http",
            ),
            (
                "https://pull-flv-new-cdn.example/live.flv?synthetic=1",
                "https",
            ),
        ] {
            let resolved = ResolvedStream {
                url: address.into(),
                headers: std::collections::BTreeMap::new(),
                title: "Synthetic".into(),
            };
            let (request, fixture) = initial_media_request(&resolved, &config).unwrap();
            assert!(!fixture);
            assert_eq!(
                request.url.scheme(),
                scheme,
                "scheme was rewritten for {address}"
            );
            assert_eq!(request.url.host_str(), Some("pull-flv-new-cdn.example"));
            assert_eq!(request.url.query(), Some("synthetic=1"));
        }
        // Unknown public hosts pass the syntax policy; literal private addresses and
        // local names are still refused before any lookup or connection.
        for (address, rule) in [
            ("http://127.0.0.1/live.flv", "media-host-literal-private"),
            ("http://10.0.0.1/live.flv", "media-host-literal-private"),
            (
                "http://169.254.169.254/live.flv",
                "media-host-literal-private",
            ),
            ("http://localhost/live.flv", "media-host-local"),
            ("http://cdn.example/live.flv#fragment", "media-fragment"),
            (
                "http://user:password@cdn.example/live.flv",
                "media-credentials",
            ),
            ("ftp://cdn.example/live.flv", "media-scheme"),
        ] {
            let resolved = ResolvedStream {
                url: address.into(),
                headers: std::collections::BTreeMap::new(),
                title: "Synthetic".into(),
            };
            let error = initial_media_request(&resolved, &config).unwrap_err();
            let policy = error
                .downcast_ref::<UpstreamPolicy>()
                .expect("structured policy error");
            assert_eq!(policy.rule(), rule, "unexpected rule for {address}");
            assert_eq!(policy.stage(), "initial");
        }
    }

    #[test]
    fn redirect_targets_keep_protocols_and_refuse_downgrade_credentials_and_private_targets() {
        let https_current =
            url::Url::parse("https://a.bilivideo.com/live.flv?synthetic=1").unwrap();
        let http_current = url::Url::parse("http://a.bilivideo.com/live.flv?synthetic=1").unwrap();
        // An unknown public CDN family is no longer a static rejection: the per-hop
        // DNS pinning is the boundary (proved by the media-DNS tests below).
        let unknown = redirect_target(
            &https_current,
            "https://new-public-cdn.example/media.flv",
            Some(302),
        )
        .unwrap();
        assert_eq!(unknown.host_str(), Some("new-public-cdn.example"));
        assert_eq!(
            redirect_target(&https_current, "/next.flv?synthetic=2", None)
                .unwrap()
                .as_str(),
            "https://a.bilivideo.com/next.flv?synthetic=2"
        );
        // Same-protocol http and http→https keep working; no scheme is invented.
        let http_hop =
            redirect_target(&http_current, "http://b.bilivideo.com/live.flv", Some(302)).unwrap();
        assert_eq!(http_hop.scheme(), "http");
        let upgraded =
            redirect_target(&http_current, "https://b.bilivideo.com/live.flv", Some(302)).unwrap();
        assert_eq!(upgraded.scheme(), "https");
        // https→http is refused: the connection would silently become plaintext.
        let error = redirect_target(
            &https_current,
            "http://b.bilivideo.com/live.flv?token=secret",
            Some(302),
        )
        .unwrap_err();
        let policy = error
            .downcast_ref::<UpstreamPolicy>()
            .expect("structured policy error");
        assert_eq!(policy.rule(), "redirect-downgrade");
        assert_eq!(policy.stage(), "redirect");
        assert_eq!(policy.host(), Some("b.bilivideo.com"));
        assert_eq!(policy.status(), Some(302));
        assert!(!policy.diagnostics().contains("secret"));
        for (target, rule) in [
            ("ftp://b.bilivideo.com/live.flv", "redirect-scheme"),
            ("file:///private/media.flv", "redirect-scheme"),
            ("https://127.0.0.1/live.flv", "media-host-literal-private"),
            ("https://10.0.0.1/live.flv", "media-host-literal-private"),
            (
                "https://169.254.169.254/live.flv",
                "media-host-literal-private",
            ),
            ("https://[::1]/live.flv", "media-host-literal-private"),
            ("https://localhost/live.flv", "media-host-local"),
            (
                "https://user:password@b.bilivideo.com/live.flv",
                "media-credentials",
            ),
            (
                "https://b.bilivideo.com/live.flv#fragment",
                "media-fragment",
            ),
        ] {
            let error = redirect_target(&https_current, target, Some(302)).unwrap_err();
            let policy = error
                .downcast_ref::<UpstreamPolicy>()
                .expect("structured policy error");
            assert_eq!(policy.rule(), rule, "unexpected rule for {target}");
            assert_eq!(policy.stage(), "redirect");
            assert_eq!(policy.status(), Some(302));
        }
    }

    #[test]
    fn media_dns_policy_pins_unknown_public_cdn_and_rejects_private_answers() {
        let dns: Arc<dyn MediaDnsResolver> = Arc::new(FakeMediaDns::new(&[
            ("public-cdn.example", &["93.184.216.34"]),
            ("tun-cdn.example", &["198.18.0.5"]),
            (
                "mixed-cdn.example",
                &[
                    "127.0.0.1",
                    "10.1.2.3",
                    "169.254.169.254",
                    "198.18.0.5",
                    "93.184.216.34",
                ],
            ),
            (
                "private-cdn.example",
                &["127.0.0.1", "10.1.2.3", "169.254.169.254"],
            ),
        ]));
        // A host that is not a documented CDN family is accepted once its synthetic
        // DNS answer is public; the pinned list is exactly that answer.
        let pinned = public_media_addresses(
            "public-cdn.example",
            443,
            Duration::from_secs(1),
            Arc::clone(&dns),
        )
        .unwrap();
        assert_eq!(
            pinned,
            vec!["93.184.216.34:443".parse::<SocketAddr>().unwrap()]
        );
        // Only loopback/private/link-local (cloud metadata) answers are kept out;
        // a local TUN fake-IP stays usable like the rest of the app.
        let pinned = public_media_addresses(
            "mixed-cdn.example",
            8443,
            Duration::from_secs(1),
            Arc::clone(&dns),
        )
        .unwrap();
        assert_eq!(
            pinned,
            vec![
                "198.18.0.5:8443".parse::<SocketAddr>().unwrap(),
                "93.184.216.34:8443".parse::<SocketAddr>().unwrap()
            ]
        );
        let tun = public_media_addresses(
            "tun-cdn.example",
            443,
            Duration::from_secs(1),
            Arc::clone(&dns),
        )
        .unwrap();
        assert_eq!(tun, vec!["198.18.0.5:443".parse::<SocketAddr>().unwrap()]);
        for host in ["private-cdn.example", "no-answer.example"] {
            let error = public_media_addresses(host, 443, Duration::from_secs(1), Arc::clone(&dns))
                .unwrap_err();
            let policy = error
                .downcast_ref::<UpstreamPolicy>()
                .expect("structured policy error");
            assert_eq!(policy.rule(), "dns-no-public-address", "{host}");
            assert_eq!(policy.stage(), "dns");
            assert_eq!(policy.host(), Some(host));
        }
    }

    #[test]
    fn dns_lookup_deadline_releases_the_in_flight_budget() {
        let slow: Arc<dyn MediaDnsResolver> =
            Arc::new(BlockingMediaDns(Duration::from_millis(300)));
        let error = public_media_addresses(
            "slow.example",
            443,
            Duration::from_millis(20),
            Arc::clone(&slow),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("timed out"), "{error:#}");
        // The worker still owns its budget slot while it unwinds. After it has
        // finished, a new lookup must acquire the slot instead of "resolver busy".
        thread::sleep(Duration::from_millis(400));
        let empty: Arc<dyn MediaDnsResolver> = Arc::new(FakeMediaDns::new(&[]));
        let error = public_media_addresses("empty.example", 443, Duration::from_secs(1), empty)
            .unwrap_err();
        let policy = error
            .downcast_ref::<UpstreamPolicy>()
            .expect("structured policy error");
        assert_eq!(policy.rule(), "dns-no-public-address");
    }

    #[test]
    fn open_upstream_with_rejects_private_dns_answers_without_connecting() {
        let resolved = ResolvedStream {
            url: "https://private-cdn.example/live.flv?synthetic=1".into(),
            headers: std::collections::BTreeMap::new(),
            title: "Synthetic".into(),
        };
        let dns: Arc<dyn MediaDnsResolver> = Arc::new(FakeMediaDns::new(&[(
            "private-cdn.example",
            &["10.1.2.3", "169.254.169.254"],
        )]));
        let error = match open_upstream_with(&resolved, &RelayConfig::default(), dns) {
            Ok(_) => panic!("private synthetic DNS answer was not rejected"),
            Err(error) => error,
        };
        let policy = error
            .downcast_ref::<UpstreamPolicy>()
            .expect("structured policy error");
        assert_eq!(policy.rule(), "dns-no-public-address");
        assert_eq!(policy.stage(), "dns");
        assert_eq!(policy.host(), Some("private-cdn.example"));
    }

    #[test]
    fn cross_host_redirect_headers_keep_only_user_agent_and_safe_referer() {
        let headers = forwarding_headers(&std::collections::BTreeMap::from([
            ("User-Agent".to_owned(), "Synthetic-UA".to_owned()),
            (
                "Referer".to_owned(),
                "https://live.example.invalid/room".to_owned(),
            ),
            (
                "Origin".to_owned(),
                "https://live.example.invalid".to_owned(),
            ),
        ]))
        .unwrap();
        // Initial hop: the target equals the initial host, so the Referer survives.
        // Origin is never forwarded to a media request.
        let initial = media_request_headers(&headers, Some("a.bilivideo.com"), "a.bilivideo.com");
        assert_eq!(
            initial.get("user-agent").unwrap().to_str().unwrap(),
            "Synthetic-UA"
        );
        assert_eq!(
            initial.get("referer").unwrap().to_str().unwrap(),
            "https://live.example.invalid/room"
        );
        assert!(initial.get("origin").is_none());
        // Cross-host redirect into an unknown family: Referer dropped, UA kept.
        let unknown =
            media_request_headers(&headers, Some("a.bilivideo.com"), "new-public-cdn.example");
        assert_eq!(
            unknown.get("user-agent").unwrap().to_str().unwrap(),
            "Synthetic-UA"
        );
        assert!(unknown.get("referer").is_none());
        assert!(unknown.get("origin").is_none());
        // Cross-host redirect into a documented CDN family keeps the Referer.
        let known = media_request_headers(
            &headers,
            Some("unknown-initial.example"),
            "pull-flv-f13.douyinliving.com",
        );
        assert_eq!(
            known.get("referer").unwrap().to_str().unwrap(),
            "https://live.example.invalid/room"
        );
        assert!(known.get("origin").is_none());
        // Credentials never even pass the whitelist: the media request is rejected
        // before DNS or a connection could carry them.
        for blocked in ["Cookie", "Authorization", "X-Api-Key"] {
            let headers = std::collections::BTreeMap::from([(
                blocked.to_owned(),
                "SYNTHETIC_PLACEHOLDER".to_owned(),
            )]);
            let error = forwarding_headers(&headers).unwrap_err();
            let policy = error
                .downcast_ref::<UpstreamPolicy>()
                .expect("structured policy error");
            assert_eq!(policy.rule(), "header-not-forwarded", "{blocked}");
        }
    }

    #[test]
    fn policy_rejections_carry_redacted_rule_stage_host_and_status() {
        let current = url::Url::parse("https://a.bilivideo.com/live.flv?synthetic=secret").unwrap();
        let error = redirect_target(
            &current,
            "http://b.bilivideo.com/live.flv?token=secret",
            Some(302),
        )
        .unwrap_err();
        let policy = error
            .downcast_ref::<UpstreamPolicy>()
            .expect("structured policy error");
        assert_eq!(policy.stage(), "redirect");
        assert_eq!(policy.rule(), "redirect-downgrade");
        assert_eq!(policy.host(), Some("b.bilivideo.com"));
        assert_eq!(policy.status(), Some(302));
        let diagnostics = policy.diagnostics();
        assert!(diagnostics.contains("rule=redirect-downgrade"));
        assert!(diagnostics.contains("host=b.bilivideo.com"));
        assert!(diagnostics.contains("status=302"));
        assert!(
            !diagnostics.contains("secret") && !diagnostics.contains("token"),
            "signed query leaked: {diagnostics}"
        );
    }

    #[test]
    fn policy_rejection_is_recorded_redacted_in_statistics() {
        let store = Arc::new(Mutex::new(RelayStatistics::default()));
        let stats = StreamStatistics::begin(Arc::clone(&store), None);
        let policy = UpstreamPolicy::new(
            "redirect-downgrade",
            "redirect",
            "upstream redirect downgrades https to plaintext http",
        )
        .with_host(Some("b.bilivideo.com".into()))
        .with_status(302);
        stats.policy_rejected(&policy);
        stats.finish(
            RelayConnectionState::PolicyRejected,
            Some(RelayFailure::UpstreamPolicyRejected),
        );
        drop(stats);
        let snapshot = store.lock().unwrap();
        assert_eq!(snapshot.policy_rejections, 1);
        let reject = snapshot
            .last_policy_reject
            .as_ref()
            .expect("rejection diagnostics recorded");
        assert_eq!(reject.rule, "redirect-downgrade");
        assert_eq!(reject.stage, "redirect");
        assert_eq!(reject.host.as_deref(), Some("b.bilivideo.com"));
        assert_eq!(reject.status, Some(302));
        assert_eq!(snapshot.connections.len(), 1);
        assert_eq!(snapshot.connections[0].policy_rejections, 1);
    }

    #[test]
    fn redirects_reject_cycles_and_allow_at_most_five_validated_hops() {
        let initial = url::Url::parse("https://a.bilivideo.com/live.flv").unwrap();
        let mut visited = std::collections::HashSet::from([initial.as_str().to_owned()]);
        let next = next_redirect(&initial, "/next.flv", &mut visited, 0, None).unwrap();
        assert!(next_redirect(&next, initial.as_str(), &mut visited, 1, None).is_err());
        let mut visited = std::collections::HashSet::from([initial.as_str().to_owned()]);
        let mut current = initial;
        for hop in 0..MAX_MEDIA_REDIRECTS {
            current = next_redirect(
                &current,
                &format!("/hop-{}.flv", hop + 1),
                &mut visited,
                hop,
                None,
            )
            .unwrap();
        }
        assert!(
            next_redirect(
                &current,
                "/sixth.flv",
                &mut visited,
                MAX_MEDIA_REDIRECTS,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn media_probe_labels_stay_redacted_and_av_delta_uses_both_tracks() {
        assert_eq!(av_delta_ms([Some(1000), Some(1040)]), Some(40));
        assert_eq!(av_delta_ms([Some(1000), None]), None);
        let error: anyhow::Error =
            UpstreamPolicy::new("media-fragment", "initial", "媒体地址不允许包含片段")
                .with_host(Some("cdn.bilivideo.com".into()))
                .into();
        let label = upstream_failure_label(&error);
        assert!(label.contains("media-fragment"));
        assert!(!label.contains("bilivideo.com/live"));
    }

    #[test]
    fn advancing_audio_or_video_does_not_hide_a_stalled_peer() {
        for moving in [0, 1] {
            let mut watch = TrackWatchdog::default();
            watch.advance(0);
            watch.advance(1);
            watch.read_for(MEDIA_PROGRESS_TIMEOUT - Duration::from_millis(1));
            watch.advance(moving);
            assert!(!watch.stalled());
            watch.read_for(Duration::from_millis(1));
            watch.advance(moving);
            assert!(watch.stalled());
        }
    }

    #[test]
    fn single_track_can_keep_playing_and_a_late_peer_can_catch_up() {
        for moving in [0, 1] {
            let mut watch = TrackWatchdog::start(5, [None, None]);
            for _ in 0..4 {
                watch.read_for(MEDIA_PROGRESS_TIMEOUT - Duration::from_millis(10));
                watch.advance(moving);
                assert!(!watch.stalled());
            }
            watch.advance(1 - moving);
            watch.read_for(MEDIA_PROGRESS_TIMEOUT - Duration::from_millis(1));
            watch.advance(moving);
            watch.advance(1 - moving);
            watch.read_for(Duration::from_millis(1));
            assert!(!watch.stalled());
        }
        let mut empty = TrackWatchdog::default();
        empty.read_for(MEDIA_PROGRESS_TIMEOUT);
        assert!(empty.stalled());
    }

    #[test]
    fn reconnect_guards_known_tracks_until_the_header_changes() {
        let both = [Some(1234), Some(1230)];
        for (flags, previous, stalled) in [
            (5, both, true),
            (4, both, false),
            (5, [Some(0), None], false),
        ] {
            let mut watch = TrackWatchdog::start(flags, previous);
            watch.read_for(MEDIA_PROGRESS_TIMEOUT);
            watch.advance(0);
            assert_eq!(watch.stalled(), stalled);
        }
    }

    #[test]
    fn empty_single_track_response_does_not_erase_previous_track_history() {
        for (flags, moving) in [(4, 0), (1, 1)] {
            for duplicate in [false, true] {
                let mut high_water = [None, None];
                let mut both = TrackWatchdog::start(5, high_water);
                both.observe_media(0, 1200, &mut high_water);
                both.observe_media(1, 1200, &mut high_water);
                // This response ends without forwarding any new media.
                let mut empty = TrackWatchdog::start(flags, high_water);
                if duplicate {
                    empty.observe_media(moving, 1200, &mut high_water);
                }
                assert_eq!(high_water, [Some(1200), Some(1200)]);
                let mut resumed = TrackWatchdog::start(5, high_water);
                resumed.read_for(MEDIA_PROGRESS_TIMEOUT);
                resumed.observe_media(moving, 2000, &mut high_water);
                assert!(resumed.stalled());
            }
        }
    }

    #[test]
    fn generic_reconnect_header_does_not_rearm_a_removed_track() {
        for (single_track_flags, moving) in [(4, 0), (1, 1)] {
            let mut high_water = [Some(1234), Some(1230)];
            let mut single = TrackWatchdog::start(single_track_flags, high_water);
            single.observe_media(moving, 2000, &mut high_water);
            assert_eq!(high_water[1 - moving], None);
            let mut watch = TrackWatchdog::start(5, high_water);
            watch.read_for(MEDIA_PROGRESS_TIMEOUT);
            watch.observe_media(moving, 3000, &mut high_water);
            assert!(!watch.stalled());
            // A real packet from the missing peer enables protection again.
            watch.observe_media(1 - moving, 3000, &mut high_water);
            watch.read_for(MEDIA_PROGRESS_TIMEOUT);
            watch.observe_media(moving, 4000, &mut high_water);
            assert!(watch.stalled());
        }
    }

    #[test]
    fn stable_progress_requires_real_media_bytes_tags_and_time_advance() {
        let mut progress = MediaProgress::default();
        let script = flv::FlvTag::new(18, 0, &vec![0; STABLE_MEDIA_BYTES as usize]).unwrap();
        let codec = flv::FlvTag::new(9, 0, &[0x17, 0, 1]).unwrap();
        for _ in 0..100 {
            assert!(!progress.observe(&script));
            assert!(!progress.observe(&codec));
        }
        let mut payload = vec![0; 512];
        payload[0] = 0x27;
        payload[1] = 1;
        for _ in 0..STABLE_MEDIA_TAGS {
            assert!(!progress.observe(&flv::FlvTag::new(9, 0, &payload).unwrap()));
        }
        assert!(
            !progress.stable,
            "static timestamps cannot recover a failure budget"
        );
        assert!(progress.observe(&flv::FlvTag::new(9, STABLE_MEDIA_SPAN_MS, &payload).unwrap()));
        assert!(
            !progress.observe(&flv::FlvTag::new(9, STABLE_MEDIA_SPAN_MS + 1, &payload).unwrap()),
            "one recovery per segment"
        );
    }

    #[test]
    fn completed_connection_statistics_have_a_fixed_retention_bound() {
        let store = Arc::new(Mutex::new(RelayStatistics::default()));
        for _ in 0..100 {
            let stats = StreamStatistics::begin(Arc::clone(&store), None);
            stats.finish(RelayConnectionState::Ended, None);
            drop(stats);
        }
        let snapshot = store.lock().unwrap();
        assert_eq!(snapshot.total_streams, 100);
        assert_eq!(snapshot.active_streams, 0);
        assert_eq!(snapshot.connections.len(), RECENT_CONNECTIONS);
    }
}
