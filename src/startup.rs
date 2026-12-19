//! Short-lived launch correlation. Carry only elapsed time across process
//! boundaries, never the media URL, session secret, account, room or title.
use crate::diag;
use std::{
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

const TRACE: &str = "LIVE_HUB_STARTUP";
const LOGS: &str = "LIVE_HUB_STARTUP_LOGS";

// QPC has one origin across processes on the same Windows machine. Measure
// the time between passing the command and the child taking over, including
// executable loading. Instant remains the local clock on every platform.
#[cfg(windows)]
fn system_millis() -> Option<u64> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceCounter(counter: *mut i64) -> i32;
        fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
    }
    let (mut ticks, mut frequency) = (0_i64, 0_i64);
    // SAFETY: both calls write exactly one i64 into a live local variable.
    if unsafe { QueryPerformanceCounter(&mut ticks) } == 0
        || unsafe { QueryPerformanceFrequency(&mut frequency) } == 0
        || frequency <= 0
        || ticks < 0
    {
        return None;
    }
    Some(((ticks as u128 * 1000) / frequency as u128) as u64)
}

#[cfg(not(windows))]
fn system_millis() -> Option<u64> {
    None
}

#[derive(Debug)]
pub(crate) struct Trace {
    id: u64,
    at: Instant,
    offset_ms: u64,
    attempt: AtomicUsize,
}

impl Default for Trace {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().as_u64_pair().0,
            at: Instant::now(),
            offset_ms: 0,
            attempt: AtomicUsize::new(0),
        }
    }
}

impl Trace {
    pub(crate) fn attempt(&self) {
        self.attempt.fetch_add(1, Ordering::Relaxed);
        self.mark("resolving");
    }

    pub(crate) fn elapsed(&self) -> u64 {
        self.offset_ms
            .saturating_add(self.at.elapsed().as_millis() as u64)
    }

    pub(crate) fn mark(&self, event: &'static str) {
        self.measure(event, 0);
    }

    pub(crate) fn measure(&self, event: &'static str, value_ms: u64) {
        if diag::is_initialized() {
            diag::log(
                "startup",
                diag::Level::Info,
                &format!(
                    "launch={:016x} attempt={} elapsed_ms={} event={} value_ms={}",
                    self.id,
                    self.attempt.load(Ordering::Relaxed),
                    self.elapsed(),
                    event,
                    value_ms
                ),
            );
        }
    }

    pub(crate) fn attach(&self, command: &mut Command) {
        command.env_remove(TRACE).env_remove(LOGS);
        if let Some(directory) = diag::directory() {
            command.env(
                TRACE,
                format!(
                    "{}:{}:{}:{}",
                    self.id,
                    self.elapsed(),
                    self.attempt.load(Ordering::Relaxed),
                    system_millis().unwrap_or(0)
                ),
            );
            command.env(LOGS, directory);
        }
    }

    // If a shared counter is unavailable, the parent's duration is a lower bound.
    pub(crate) fn inherit() -> Option<Self> {
        let raw = std::env::var(TRACE).ok()?;
        let mut parts = raw.split(':');
        let mut trace = Self {
            id: parts.next()?.parse().ok()?,
            at: Instant::now(),
            offset_ms: parts.next()?.parse().ok()?,
            attempt: AtomicUsize::new(parts.next()?.parse().ok()?),
        };
        let sent = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        if sent != 0
            && let Some(now) = system_millis()
        {
            trace.offset_ms = trace.offset_ms.saturating_add(now.saturating_sub(sent));
        }
        if !diag::is_initialized() {
            diag::init(std::path::PathBuf::from(std::env::var_os(LOGS)?));
        }
        Some(trace)
    }

    pub(crate) fn expired(&self) -> bool {
        self.at.elapsed() >= Duration::from_secs(45)
    }
}
