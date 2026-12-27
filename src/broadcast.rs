//! Platform resolution for a long-lived relay. Confirmed offline/replay states
//! wait without consuming failure budget; transport errors remain errors.
use crate::{
    auth::CookieVault,
    core::{Platform, ResolvedStream, Settings, Target},
    platforms,
    relay::{ResolveUnavailable, ResolveWaiting, StreamResolver},
    room_state::{self, RoomObservation, RoomState},
};
use anyhow::Result;
use std::{
    sync::{
        Arc, Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// A verification failure after one failed silent refresh is a known room state,
/// not a media retry failure: the relay keeps the player connection waiting and
/// does not consume the reconnect budget while the shared gate cools down. The
/// state string is recognised by the relay pump alongside offline/replay.
fn verification_wait(_original: anyhow::Error) -> anyhow::Error {
    ResolveWaiting {
        state: "verification".into(),
        retry_after: Duration::from_secs(60),
    }
    .into()
}

pub trait BroadcastBackend: Send + Sync {
    fn resolve(&self) -> Result<ResolvedStream>;
    fn observe(&self) -> Result<RoomObservation>;

    fn route_failed(&self, _stream: &ResolvedStream) {}

    fn resolve_cancellable(&self, cancelled: &AtomicBool) -> Result<ResolvedStream> {
        anyhow::ensure!(
            !cancelled.load(Ordering::Acquire),
            "upstream resolution cancelled"
        );
        self.resolve()
    }
}

// Local to one room and one relay process. Keep only normalized host names
// for a short retry window. Never cache or share signed stream addresses.
#[derive(Default)]
struct BiliRouteCooldown(Vec<(String, Instant)>);

impl BiliRouteCooldown {
    fn note(&mut self, stream: &ResolvedStream, now: Instant) {
        let Some(host) = url::Url::parse(&stream.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
        else {
            return;
        };
        self.0.retain(|(name, until)| *until > now && name != &host);
        if self.0.len() >= 8 {
            self.0.remove(0);
        }
        self.0.push((host, now + Duration::from_secs(30)));
    }

    fn hosts(&self, now: Instant) -> Vec<String> {
        self.0
            .iter()
            .filter(|(_, until)| *until > now)
            .map(|(name, _)| name.clone())
            .collect()
    }
}

struct OfficialBackend {
    target: Target,
    settings: Settings,
    vault: CookieVault,
    routes: Mutex<BiliRouteCooldown>,
}
impl BroadcastBackend for OfficialBackend {
    fn resolve(&self) -> Result<ResolvedStream> {
        self.resolve_cancellable(&AtomicBool::new(false))
    }

    fn route_failed(&self, stream: &ResolvedStream) {
        if self.target.platform == Platform::Bili {
            self.routes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .note(stream, Instant::now());
        }
    }

    fn resolve_cancellable(&self, cancelled: &AtomicBool) -> Result<ResolvedStream> {
        anyhow::ensure!(
            !cancelled.load(Ordering::Acquire),
            "upstream resolution cancelled"
        );
        if self.target.platform == Platform::Bili {
            let deferred = self
                .routes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .hosts(Instant::now());
            return platforms::resolve_relay_bili(
                &self.target,
                &self.settings,
                &self.vault,
                &deferred,
            );
        }
        let first =
            match platforms::resolve_authenticated(&self.target, &self.settings, &self.vault) {
                Ok(stream) => return Ok(stream),
                Err(error) => error,
            };
        if self.target.platform != Platform::Douyin || !platforms::is_verification_required(&first)
        {
            return Err(first);
        }
        anyhow::ensure!(
            !cancelled.load(Ordering::Acquire),
            "upstream resolution cancelled"
        );
        // A long-lived relay may reconnect into Douyin's verification page: allow
        // one silent refresh of this application's own session, then retry the
        // current room once. The shared single-flight/cooldown gate keeps a
        // reconnect loop from launching browsers repeatedly.
        crate::diag::log(
            "relay",
            crate::diag::Level::Warn,
            "douyin relay resolve reported a verification requirement; attempting one silent refresh",
        );
        let cancelled = || cancelled.load(Ordering::Acquire);
        let refreshed =
            crate::douyin_guard::try_silent_refresh(&self.vault, &self.target.room, &cancelled);
        match refreshed {
            Ok(true) => platforms::resolve_authenticated(&self.target, &self.settings, &self.vault),
            Ok(false) => Err(verification_wait(first)),
            Err(error) => {
                crate::diag::log(
                    "relay",
                    crate::diag::Level::Warn,
                    &format!("douyin relay silent refresh failed: {error:#}"),
                );
                Err(verification_wait(first))
            }
        }
    }
    fn observe(&self) -> Result<RoomObservation> {
        room_state::check(&self.target, Some(&self.vault))
    }
}
enum CachedResolution {
    Media {
        stream: ResolvedStream,
        resolved_at: Instant,
        initial: bool,
    },
    Waiting {
        state: String,
        retry_at: Instant,
    },
}

impl CachedResolution {
    fn waiting(wait: &ResolveWaiting) -> Self {
        Self::Waiting {
            state: wait.state.clone(),
            retry_at: Instant::now()
                + wait
                    .retry_after
                    .clamp(Duration::from_secs(1), Duration::from_secs(60)),
        }
    }
}

pub struct BroadcastResolver {
    backend: Arc<dyn BroadcastBackend>,
    cache: Mutex<Option<CachedResolution>>,
    reuse: Duration,
    wait: bool,
}
impl BroadcastResolver {
    pub fn new(
        target: Target,
        mut settings: Settings,
        vault: CookieVault,
        initial: Option<ResolvedStream>,
    ) -> Self {
        let reuse = if matches!(target.platform, Platform::Huya | Platform::Douyin) {
            Duration::from_secs(20)
        } else {
            Duration::ZERO
        };
        let wait = settings.playback.wait_for_live;
        // A standalone relay may inherit a user's direct-player preference.
        // Its own upstream must still prefer FLV on every resolution.
        settings.playback.relay_bili = true;
        Self::with_backend(
            Arc::new(OfficialBackend {
                target,
                settings,
                vault,
                routes: Mutex::default(),
            }),
            initial,
            reuse,
            wait,
        )
    }
    pub fn with_backend(
        backend: Arc<dyn BroadcastBackend>,
        initial: Option<ResolvedStream>,
        reuse: Duration,
        wait: bool,
    ) -> Self {
        Self {
            backend,
            cache: Mutex::new(initial.map(|stream| CachedResolution::Media {
                stream,
                resolved_at: Instant::now(),
                initial: true,
            })),
            reuse,
            wait,
        }
    }
}
impl StreamResolver for BroadcastResolver {
    fn resolve(&self) -> Result<ResolvedStream> {
        self.resolve_cancellable(&AtomicBool::new(false))
    }

    fn discard_failed_stream(&self, failed: &ResolvedStream) {
        self.backend.route_failed(failed);
        if let Ok(mut cache) = self.cache.try_lock()
            && matches!(cache.as_ref(), Some(CachedResolution::Media { stream, .. }) if stream.url == failed.url)
        {
            *cache = None;
        }
    }

    fn resolve_cancellable(&self, cancelled: &AtomicBool) -> Result<ResolvedStream> {
        // A waiting caller may reuse a room state or a reusable media URL.
        // Contention must not turn a one-use address into a shared one.
        let mut cache = loop {
            anyhow::ensure!(
                !cancelled.load(Ordering::Acquire),
                "upstream resolution cancelled"
            );
            match self.cache.try_lock() {
                Ok(cache) => break cache,
                Err(TryLockError::Poisoned(error)) => break error.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        };
        match cache.as_ref() {
            Some(CachedResolution::Media {
                stream,
                initial: true,
                ..
            }) if self.reuse.is_zero() => {
                let stream = stream.clone();
                *cache = None;
                return Ok(stream);
            }
            Some(CachedResolution::Media {
                stream,
                resolved_at,
                ..
            }) if resolved_at.elapsed() < self.reuse => {
                return Ok(stream.clone());
            }
            Some(CachedResolution::Waiting { state, retry_at }) if *retry_at > Instant::now() => {
                return Err(ResolveWaiting {
                    state: state.clone(),
                    retry_after: retry_at.saturating_duration_since(Instant::now()),
                }
                .into());
            }
            _ => {}
        }
        *cache = None;
        match self.backend.resolve_cancellable(cancelled) {
            Ok(stream) => {
                if !self.reuse.is_zero() {
                    *cache = Some(CachedResolution::Media {
                        stream: stream.clone(),
                        resolved_at: Instant::now(),
                        initial: false,
                    });
                }
                Ok(stream)
            }
            Err(error) => {
                anyhow::ensure!(
                    !cancelled.load(Ordering::Acquire),
                    "upstream resolution cancelled"
                );
                // A backend that already classified the wait (offline, replay
                // unavailable, verification) must not trigger a second room probe.
                if let Some(waiting) = error.downcast_ref::<ResolveWaiting>() {
                    *cache = Some(CachedResolution::waiting(waiting));
                    return Err(error);
                }
                let state = match error.downcast_ref::<platforms::AdapterError>() {
                    Some(platforms::AdapterError::Offline) => Some("offline"),
                    Some(platforms::AdapterError::ReplayUnavailable) => Some("replay_unavailable"),
                    _ if self.wait => self.backend.observe().ok().and_then(|observation| {
                        match observation.state {
                            RoomState::Offline => Some("offline"),
                            RoomState::Replay => Some("replay_unavailable"),
                            _ => None,
                        }
                    }),
                    _ => None,
                };
                if let Some(state) = state {
                    return if self.wait {
                        let waiting = ResolveWaiting {
                            state: state.into(),
                            retry_after: Duration::from_secs(20),
                        };
                        *cache = Some(CachedResolution::waiting(&waiting));
                        Err(waiting.into())
                    } else {
                        Err(ResolveUnavailable(state).into())
                    };
                }
                Err(error)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn failed_bili_hosts_are_session_local_bounded_and_expire() {
        let now = Instant::now();
        let mut routes = BiliRouteCooldown::default();
        for n in 0..12 {
            let mut item = media();
            item.url = format!("https://cdn-{n}.bilivideo.com/test.flv?synthetic=1");
            routes.note(&item, now);
            routes.note(&item, now);
        }
        let hosts = routes.hosts(now + Duration::from_secs(29));
        assert_eq!(hosts.len(), 8);
        assert_eq!(hosts[0], "cdn-4.bilivideo.com");
        assert_eq!(hosts[7], "cdn-11.bilivideo.com");
        assert!(routes.hosts(now + Duration::from_secs(30)).is_empty());
        assert!(BiliRouteCooldown::default().hosts(now).is_empty());
    }

    struct Backend {
        calls: AtomicUsize,
        state: RoomState,
        works: bool,
    }
    impl BroadcastBackend for Backend {
        fn resolve(&self) -> Result<ResolvedStream> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.works {
                Ok(media())
            } else {
                anyhow::bail!("synthetic unavailable")
            }
        }
        fn observe(&self) -> Result<RoomObservation> {
            Ok(RoomObservation {
                state: self.state,
                title: None,
                note: String::new(),
            })
        }
    }
    fn media() -> ResolvedStream {
        ResolvedStream {
            url: "https://cdn.example.test/synthetic.flv".into(),
            title: "synthetic".into(),
            headers: Default::default(),
        }
    }
    #[test]
    fn explicitly_offline_closes_without_waiting_or_reprobing_when_disabled() {
        struct Ended;
        impl BroadcastBackend for Ended {
            fn resolve(&self) -> Result<ResolvedStream> {
                Err(platforms::AdapterError::Offline.into())
            }
            fn observe(&self) -> Result<RoomObservation> {
                panic!("already classified by adapter")
            }
        }
        let resolver =
            BroadcastResolver::with_backend(Arc::new(Ended), None, Duration::ZERO, false);
        let error = resolver.resolve().unwrap_err();
        assert_eq!(
            error.downcast_ref::<ResolveUnavailable>().unwrap().0,
            "offline"
        );
    }

    #[test]
    fn known_offline_waits_but_unknown_keeps_error() {
        for state in [RoomState::Offline, RoomState::Replay, RoomState::Unknown] {
            let resolver = BroadcastResolver::with_backend(
                Arc::new(Backend {
                    calls: AtomicUsize::new(0),
                    state,
                    works: false,
                }),
                None,
                Duration::ZERO,
                true,
            );
            let error = resolver.resolve().unwrap_err();
            assert_eq!(
                error.downcast_ref::<ResolveWaiting>().is_some(),
                state != RoomState::Unknown
            );
        }
    }
    #[test]
    fn one_shot_direct_link_and_short_reuse_are_distinct() {
        for reuse in [Duration::ZERO, Duration::from_secs(20)] {
            let backend = Arc::new(Backend {
                calls: AtomicUsize::new(0),
                state: RoomState::Live,
                works: true,
            });
            let resolver =
                BroadcastResolver::with_backend(backend.clone(), Some(media()), reuse, true);
            resolver.resolve().unwrap();
            resolver.resolve().unwrap();
            assert_eq!(
                backend.calls.load(Ordering::SeqCst),
                if reuse.is_zero() { 1 } else { 0 }
            );
        }
    }

    #[test]
    fn concurrent_resolutions_share_only_reusable_media() {
        struct Issuer(AtomicUsize);
        impl BroadcastBackend for Issuer {
            fn resolve(&self) -> Result<ResolvedStream> {
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(20));
                let mut stream = media();
                stream.url.push_str(&format!("?ticket={n}"));
                Ok(stream)
            }

            fn observe(&self) -> Result<RoomObservation> {
                panic!("successful media needs no room probe")
            }
        }

        for reuse in [Duration::ZERO, Duration::from_secs(20)] {
            let backend = Arc::new(Issuer(AtomicUsize::new(0)));
            let resolver = BroadcastResolver::with_backend(backend.clone(), None, reuse, true);
            let ready = std::sync::Barrier::new(4);
            let urls = thread::scope(|scope| {
                let workers: Vec<_> = (0..4)
                    .map(|_| {
                        scope.spawn(|| {
                            ready.wait();
                            resolver.resolve().unwrap().url
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .map(|worker| worker.join().unwrap())
                    .collect::<std::collections::HashSet<_>>()
            });
            let expected = if reuse.is_zero() { 4 } else { 1 };
            assert_eq!(urls.len(), expected);
            assert_eq!(backend.0.load(Ordering::SeqCst), expected);
            assert_eq!(resolver.cache.lock().unwrap().is_none(), reuse.is_zero());
        }
    }

    #[test]
    fn cancelled_waiter_does_not_consume_the_launch_address() {
        let backend = Arc::new(Backend {
            calls: AtomicUsize::new(0),
            state: RoomState::Live,
            works: true,
        });
        let resolver =
            BroadcastResolver::with_backend(backend.clone(), Some(media()), Duration::ZERO, true);
        let cancelled = AtomicBool::new(false);
        let (sent, received) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            let held = resolver.cache.lock().unwrap();
            scope.spawn(|| {
                sent.send(resolver.resolve_cancellable(&cancelled).is_err())
                    .unwrap();
            });
            cancelled.store(true, Ordering::Release);
            let stopped = received.recv_timeout(Duration::from_secs(2));
            drop(held);
            assert_eq!(stopped, Ok(true));
        });
        resolver.resolve().unwrap();
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn reopening_player_during_wait_reuses_authoritative_room_state() {
        let backend = Arc::new(Backend {
            calls: AtomicUsize::new(0),
            state: RoomState::Offline,
            works: false,
        });
        let resolver = BroadcastResolver::with_backend(backend.clone(), None, Duration::ZERO, true);
        for _ in 0..3 {
            let error = resolver.resolve().unwrap_err();
            let waiting = error.downcast_ref::<ResolveWaiting>().unwrap();
            assert_eq!(waiting.state, "offline");
            assert!(
                !waiting.retry_after.is_zero() && waiting.retry_after <= Duration::from_secs(20)
            );
        }
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn expired_replay_wait_does_not_hide_a_network_error_or_reopening() {
        struct Reopening(AtomicUsize);
        impl BroadcastBackend for Reopening {
            fn resolve(&self) -> Result<ResolvedStream> {
                match self.0.fetch_add(1, Ordering::SeqCst) {
                    0 => Err(platforms::AdapterError::ReplayUnavailable.into()),
                    1 => Err(platforms::AdapterError::Transport.into()),
                    _ => Ok(media()),
                }
            }

            fn observe(&self) -> Result<RoomObservation> {
                Ok(RoomObservation::unknown("synthetic"))
            }
        }
        let backend = Arc::new(Reopening(AtomicUsize::new(0)));
        let resolver = BroadcastResolver::with_backend(backend.clone(), None, Duration::ZERO, true);
        for _ in 0..2 {
            let error = resolver.resolve().unwrap_err();
            assert_eq!(
                error.downcast_ref::<ResolveWaiting>().unwrap().state,
                "replay_unavailable"
            );
        }
        assert_eq!(backend.0.load(Ordering::SeqCst), 1);
        if let Some(CachedResolution::Waiting { retry_at, .. }) =
            resolver.cache.lock().unwrap().as_mut()
        {
            *retry_at = Instant::now();
        }
        let error = resolver.resolve().unwrap_err();
        assert_eq!(
            error.downcast_ref::<platforms::AdapterError>(),
            Some(&platforms::AdapterError::Transport)
        );
        assert_eq!(resolver.resolve().unwrap().url, media().url);
    }

    #[test]
    fn failed_media_is_not_reused_during_short_cache_lifetime() {
        let backend = Arc::new(Backend {
            calls: AtomicUsize::new(0),
            state: RoomState::Live,
            works: true,
        });
        let resolver =
            BroadcastResolver::with_backend(backend.clone(), None, Duration::from_secs(20), true);
        let first = resolver.resolve().unwrap();
        resolver.resolve().unwrap();
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
        resolver.discard_failed_stream(&first);
        resolver.resolve().unwrap();
        assert_eq!(backend.calls.load(Ordering::SeqCst), 2);
    }
}
