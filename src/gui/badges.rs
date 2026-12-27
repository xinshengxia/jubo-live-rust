//! Room-live badge scheduling for favorites and recent rooms.
//!
//! Policy is pure and testable offline: bounded parallelism, a two-minute
//! freshness window per room, and a shorter retry after an unknown/failed query
//! so a transient platform limit heals quickly. The launcher only displays the
//! result for the exact room key; nothing here claims a room is live from a
//! cached favorite list.

use super::*;
use crate::room_state::RoomState;
use serde::{Deserialize, Serialize};

/// Maximum queries in flight at once. Kept low because Douyin/Bilibili rate
/// limits react to client bursts; four is enough to fill a 14-room list quickly.
pub const BADGE_MAX_IN_FLIGHT: usize = 4;
/// A confirmed room state is reused for this long before an automatic re-query.
pub const BADGE_FRESH_SECS: u64 = 120;
/// An unknown/failed query is retried after this short window instead of 2 min.
pub const BADGE_UNKNOWN_RETRY_SECS: u64 = 20;
/// The favorites file may contain thousands of rooms. Keep a bounded working
/// set and leave slots for explicitly selected rooms and late replies.
pub const BADGE_MAX_TRACKED: usize = 256;
const AUTO_BADGE_LIMIT: usize = BADGE_MAX_TRACKED - BADGE_MAX_IN_FLIGHT * 2;

/// Rotate the protected working set rather than polling the same prefix of
/// a long list forever. This does not increase the cache or request budget.
#[derive(Default)]
pub(super) struct BadgeScan {
    page: usize,
    last_turn: Option<std::time::Instant>,
    last_batch: Option<std::time::Instant>,
}

fn rotated<T>(items: &[T], page: usize) -> impl Iterator<Item = &T> {
    let offset = page.wrapping_mul(64) % items.len().max(1);
    items[offset..].iter().chain(&items[..offset])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Badge {
    Live,
    Offline,
    Replay,
    Unknown,
}

impl Badge {
    pub fn from_state(state: RoomState) -> Self {
        match state {
            RoomState::Live => Self::Live,
            RoomState::Offline => Self::Offline,
            RoomState::Replay => Self::Replay,
            RoomState::Unknown => Self::Unknown,
        }
    }

    /// Prefix shown in lists; an unknown result never pretends the room is off.
    pub fn label(self) -> &'static str {
        match self {
            Self::Live => "[播] ",
            Self::Offline => "[休] ",
            Self::Replay => "[重播] ",
            Self::Unknown => "",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Live => "直播中",
            Self::Offline => "未开播",
            Self::Replay => "重播中",
            Self::Unknown => "状态待确认",
        }
    }

    /// Favorites-page ordering rank, identical to the legacy launcher:
    /// live first, then replay, then offline, then unknown. Ties keep the
    /// caller's stable name ordering.
    pub fn favorite_rank(self) -> u8 {
        match self {
            Self::Live => 0,
            Self::Replay => 1,
            Self::Offline => 2,
            Self::Unknown => 3,
        }
    }
}

/// Stable key for one room; platform is part of the identity.
pub fn room_key(target: &Target) -> String {
    format!("{}:{}", target.platform, target.room)
}

fn badge_failure_note(error: &anyhow::Error) -> &'static str {
    use crate::platforms::AdapterError;
    match error.downcast_ref::<AdapterError>() {
        Some(AdapterError::RateLimited) => "平台暂时限流或房间数据不完整",
        Some(AdapterError::VerificationRequired) => "平台要求登录或网页验证",
        Some(AdapterError::Transport) => "网络请求失败",
        Some(AdapterError::InvalidResponse(_) | AdapterError::Unsupported(_)) => {
            "暂时无法识别平台返回的房态"
        }
        _ => "本次房态查询失败",
    }
}

fn badge_observation(result: Result<RoomState, &'static str>) -> (Badge, Option<&'static str>) {
    match result {
        Ok(RoomState::Unknown) => (Badge::Unknown, Some("平台尚未返回可识别的房态")),
        Ok(state) => (Badge::from_state(state), None),
        Err(reason) => (Badge::Unknown, Some(reason)),
    }
}

#[derive(Default)]
pub(super) struct BadgeNote {
    reason: &'static str,
    pub(super) last_confirmed: Option<(Badge, u64)>,
}

impl BadgeNote {
    pub(super) fn show(&self, response: &egui::Response) {
        response.clone().on_hover_ui(|ui| {
            ui.label(self.reason);
            if let Some((badge, time)) = self.last_confirmed
                && let Ok(at) = jiff::Timestamp::from_second(time as i64)
            {
                let local = at.to_zoned_datetime(jiff::tz::TimeZone::system());
                ui.label(format!(
                    "上次确认：{} {}",
                    local.strftime("%m-%d %H:%M:%S"),
                    badge.description()
                ));
            }
        });
    }
}

/// Records a query time. An unknown result is backdated so the room becomes
/// eligible again after BADGE_UNKNOWN_RETRY_SECS, not after the full freshness
/// window (mirrors the C# BadgeScheduler policy).
pub fn record_result(times: &mut BTreeMap<String, u64>, key: &str, now: u64, unknown: bool) {
    if key.is_empty() {
        return;
    }
    let stamped = if unknown {
        now.saturating_sub(BADGE_FRESH_SECS)
            .saturating_add(BADGE_UNKNOWN_RETRY_SECS)
    } else {
        now
    };
    times.insert(key.to_owned(), stamped);
}

/// Picks the rooms that may be queried now: not already in flight, not checked
/// within the freshness window, deduplicated, and bounded by the in-flight cap.
/// Input order is preserved (favorites before recent rooms).
pub fn pick_badges(
    ordered_keys: &[String],
    pending: &BTreeSet<String>,
    times: &BTreeMap<String, u64>,
    now: u64,
    max_in_flight: usize,
) -> Vec<String> {
    let mut batch = Vec::new();
    if max_in_flight == 0 {
        return batch;
    }
    let mut in_flight = pending.len();
    for key in ordered_keys {
        if in_flight >= max_in_flight {
            break;
        }
        if key.is_empty() || pending.contains(key) || batch.contains(key) {
            continue;
        }
        if let Some(at) = times.get(key) {
            // A clock that moved backwards keeps the entry fresh instead of
            // creating a query storm.
            if now <= *at || now - *at < BADGE_FRESH_SECS {
                continue;
            }
        }
        batch.push(key.clone());
        in_flight += 1;
    }
    batch
}

impl Launcher {
    pub(super) fn track_visible_badge(&mut self, target: &Target) {
        if self.badge_networking && self.visible_badges.len() < AUTO_BADGE_LIMIT {
            self.visible_badges.insert(room_key(target), target.clone());
        }
    }

    fn automatic_badge_keys(&self) -> Vec<String> {
        // Current rows have priority, even if they are thousands of positions
        // into the list. Never schedule a working set larger than the cache.
        let mut seen = BTreeSet::new();
        let page = self.badge_scan.page;
        let reminders = self.snapshot.room_profiles.reminder_keys();
        let count = reminders.len();
        let skip = page.wrapping_mul(64) % count.max(1);
        let filtered = rotated(&self.favorite_view.filtered_checks, page)
            .filter_map(|&i| self.snapshot.favorites.get(i))
            .map(|item| room_key(&item.target));
        self.visible_badges
            .keys()
            .cloned()
            .chain(reminders.cycle().skip(skip).take(count.min(80)).cloned())
            .chain(filtered)
            .chain(
                rotated(&self.snapshot.favorites, page)
                    .map(|entry| room_key(&entry.target))
                    .chain(
                        self.snapshot
                            .history
                            .iter()
                            .map(|entry| room_key(&entry.target)),
                    ),
            )
            .filter(|key| seen.insert(key.clone()))
            .take(AUTO_BADGE_LIMIT)
            .collect()
    }

    fn badge_target(&self, key: &str) -> Option<Target> {
        if let Some(target) = self.visible_badges.get(key) {
            return Some(target.clone());
        }
        self.snapshot
            .favorites
            .iter()
            .map(|entry| &entry.target)
            .chain(self.snapshot.history.iter().map(|entry| &entry.target))
            .find(|target| room_key(target) == key)
            .cloned()
    }

    /// Fills the in-flight slots from favorites and recent rooms. Called from the
    /// render loop; badge_networking is false in headless/test constructors so no
    /// platform request is ever made by a test.
    pub(super) fn schedule_room_badges(&mut self, context: &egui::Context) {
        if !self.badge_networking || self.badge_pending.len() >= BADGE_MAX_IN_FLIGHT {
            return;
        }
        let clock = std::time::Instant::now();
        if let Some(last) = self.badge_scan.last_batch {
            let wait = Duration::from_secs(1).saturating_sub(clock.duration_since(last));
            if !wait.is_zero() {
                context.request_repaint_after(wait);
                return;
            }
        }
        let ordered = self.badge_order_at(clock);
        let now = health_now();
        let batch = pick_badges(
            &ordered,
            &self.badge_pending,
            &self.badge_times,
            now,
            BADGE_MAX_IN_FLIGHT,
        );
        for key in batch {
            if let Some(target) = self.badge_target(&key) {
                self.spawn_badge_check(key, target);
                self.badge_scan.last_batch = Some(clock);
            }
        }
    }

    fn badge_order_at(&mut self, clock: std::time::Instant) -> Vec<String> {
        let mut ordered = self.automatic_badge_keys();
        let last = *self.badge_scan.last_turn.get_or_insert(clock);
        if self.snapshot.favorites.len() + self.snapshot.history.len() > AUTO_BADGE_LIMIT
            && clock.duration_since(last) >= Duration::from_secs(BADGE_FRESH_SECS)
            && ordered.iter().all(|key| self.badge_times.contains_key(key))
        {
            self.badge_scan.page = self.badge_scan.page.wrapping_add(1);
            self.badge_scan.last_turn = Some(clock);
            ordered = self.automatic_badge_keys();
        }
        // During a partial outage, retrying unknown results must not starve
        // rooms that did not get their first observation yet.
        ordered.sort_by_key(|key| self.badge_times.contains_key(key));
        ordered
    }

    fn spawn_badge_check(&mut self, key: String, target: Target) {
        if self.badge_pending.len() >= BADGE_MAX_IN_FLIGHT * 2 {
            return;
        }
        self.badge_pending.insert(key.clone());
        let sender = self.event_sender.clone();
        let root = self.snapshot.root.clone();
        thread::spawn(move || {
            let vault = CookieVault::open(root.join("credentials")).ok();
            let result = crate::room_state::check(&target, vault.as_ref())
                .map(|observation| observation.state)
                .map_err(|error| badge_failure_note(&error));
            let _ = sender.send(Event::Badge { key, result });
        });
    }

    fn badge_checked_recently(&self, key: &str, now: u64) -> bool {
        self.badge_times.get(key).is_some_and(|&at| {
            // Unknown observations are backdated only for the automatic retry.
            let checked = if self.badges.get(key) == Some(&Badge::Unknown) {
                at.saturating_add(BADGE_FRESH_SECS - BADGE_UNKNOWN_RETRY_SECS)
            } else {
                at
            };
            now.saturating_sub(checked) < 5
        })
    }

    /// Explicit request from a user selection; bypasses the freshness window but
    /// still respects single-flight per room.
    pub(super) fn request_room_badge(&mut self, target: &Target) {
        let key = room_key(target);
        // A click already starts a fresh playback resolve. Do not race it
        // with a redundant background query for a recently refreshed badge.
        if !self.badge_networking
            || self.badge_pending.contains(&key)
            || self.badge_checked_recently(&key, health_now())
        {
            return;
        }
        self.spawn_badge_check(key, target.clone());
    }

    pub(super) fn apply_badge_result(
        &mut self,
        key: String,
        result: std::result::Result<RoomState, &'static str>,
    ) {
        self.badge_pending.remove(&key);
        let now = health_now();
        let (badge, note) = badge_observation(result);
        self.room_notice(&key, badge);
        if let Some(reason) = note {
            let detail = self.badge_notes.entry(key.clone()).or_default();
            detail.reason = reason;
            if let (Some(&previous), Some(&at)) =
                (self.badges.get(&key), self.badge_times.get(&key))
                && previous != Badge::Unknown
            {
                detail.last_confirmed = Some((previous, at));
            }
        } else {
            self.badge_notes.remove(&key);
        }
        record_result(&mut self.badge_times, &key, now, badge == Badge::Unknown);
        self.badges.insert(key.clone(), badge);
        if self.badges.len() > BADGE_MAX_TRACKED {
            let protected: BTreeSet<_> = self.automatic_badge_keys().into_iter().collect();
            if let Some(oldest) = self
                .badge_times
                .iter()
                .filter(|(candidate, _)| *candidate != &key && !protected.contains(*candidate))
                .min_by_key(|(_, stamp)| **stamp)
                .map(|(candidate, _)| candidate.clone())
            {
                self.badges.remove(&oldest);
                self.badge_notes.remove(&oldest);
                self.badge_times.remove(&oldest);
            }
        }
    }

    /// Show the most recent observation while it refreshes, or the initial query in flight.
    pub(super) fn badge_label(&self, target: &Target) -> Option<&'static str> {
        let key = room_key(target);
        self.badges
            .get(&key)
            .map(|badge| badge.description())
            .or_else(|| self.badge_pending.contains(&key).then_some("查询中"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(platform: Platform, room: &str) -> String {
        room_key(&Target::new(platform, room).unwrap())
    }

    #[test]
    fn large_badge_sets_keep_fresh_and_visible_rooms_without_a_query_storm() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        for i in 1..=BADGE_MAX_TRACKED + 20 {
            app.snapshot.favorites.push(Favorite {
                name: format!("合成房间 {i}"),
                target: Target::new(Platform::Bili, i.to_string()).unwrap(),
            });
        }
        let far = app.snapshot.favorites.last().unwrap().target.clone();
        app.visible_badges.insert(room_key(&far), far.clone());
        let ordered = app.automatic_badge_keys();
        assert_eq!(ordered.len(), AUTO_BADGE_LIMIT);
        assert_eq!(ordered.first(), Some(&room_key(&far)));
        for key in &ordered {
            app.apply_badge_result(key.clone(), Ok(RoomState::Live));
        }
        for i in 1000..1030 {
            app.apply_badge_result(key(Platform::Huya, &i.to_string()), Err("合成失败"));
        }
        assert_eq!(app.badges.len(), BADGE_MAX_TRACKED);
        assert_eq!(app.badge_times.len(), BADGE_MAX_TRACKED);
        assert_eq!(app.badge_notes.len(), BADGE_MAX_TRACKED - AUTO_BADGE_LIMIT);
        assert_eq!(app.badge_label(&far), Some("直播中"));
        let failed = key(Platform::Huya, "1029");
        let checked = app.badge_times[&failed] + BADGE_FRESH_SECS - BADGE_UNKNOWN_RETRY_SECS;
        assert!(app.badge_checked_recently(&failed, checked + 4));
        assert!(!app.badge_checked_recently(&failed, checked + 5));
        assert!(
            pick_badges(
                &ordered,
                &app.badge_pending,
                &app.badge_times,
                health_now(),
                BADGE_MAX_IN_FLIGHT
            )
            .is_empty()
        );
        assert!(!app.badge_networking);
    }

    #[test]
    fn hidden_live_only_candidates_eventually_rotate_into_the_bounded_queue() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        for i in 1..=500 {
            app.snapshot.favorites.push(Favorite {
                name: format!("测试 {i}"),
                target: Target::new(Platform::Bili, i.to_string()).unwrap(),
            });
        }
        app.favorite_view.live_only = true;
        app.favorite_view.filtered_checks = (0..500).collect();
        let start = std::time::Instant::now();
        let mut observed = BTreeSet::new();
        for page in 0..6 {
            let ordered = app.badge_order_at(start + Duration::from_secs(BADGE_FRESH_SECS * page));
            assert_eq!(ordered.len(), AUTO_BADGE_LIMIT);
            for key in ordered {
                observed.insert(key.clone());
                app.apply_badge_result(key, Ok(RoomState::Offline));
            }
            assert!(app.badges.len() <= BADGE_MAX_TRACKED);
        }
        assert_eq!(observed.len(), 500);
        assert!(!app.badge_networking && app.badge_pending.is_empty());
    }

    #[test]
    fn picking_respects_freshness_dedupe_and_the_in_flight_cap() {
        let keys = vec![
            key(Platform::Bili, "1"),
            key(Platform::Huya, "2"),
            key(Platform::Bili, "1"),
            key(Platform::Douyu, "3"),
            key(Platform::Douyin, "4"),
            key(Platform::Bili, "5"),
        ];
        let mut times = BTreeMap::new();
        let now = 10_000;
        // One room is still fresh, one is eligible again.
        times.insert(keys[0].clone(), now - 10);
        times.insert(keys[1].clone(), now - BADGE_FRESH_SECS);
        let pending = BTreeSet::from([keys[3].clone()]);
        let batch = pick_badges(&keys, &pending, &times, now, 4);
        // Bili:1 fresh and Douyu:3 pending are skipped; duplicates deduplicated;
        // total in flight (pending + batch) stays at the cap.
        assert_eq!(batch.len(), 3);
        assert_eq!(batch[0], keys[1]);
        assert_eq!(batch[1], keys[4]);
        assert_eq!(batch[2], keys[5]);
        assert!(!batch.contains(&keys[0]));
        assert!(!batch.contains(&keys[3]));
        assert!(pick_badges(&keys, &pending, &times, now, 0).is_empty());
    }

    #[test]
    fn unknown_results_retry_far_sooner_than_confirmed_states() {
        let mut times = BTreeMap::new();
        let room = key(Platform::Bili, "1");
        record_result(&mut times, &room, 10_000, true);
        assert_eq!(
            times[&room],
            10_000 - BADGE_FRESH_SECS + BADGE_UNKNOWN_RETRY_SECS
        );
        // Allowed again after the short retry window.
        assert!(
            pick_badges(
                std::slice::from_ref(&room),
                &BTreeSet::new(),
                &times,
                10_000 + BADGE_UNKNOWN_RETRY_SECS + 1,
                4
            )
            .len()
                == 1
        );
        record_result(&mut times, &room, 20_000, false);
        assert!(
            pick_badges(
                std::slice::from_ref(&room),
                &BTreeSet::new(),
                &times,
                20_000 + BADGE_FRESH_SECS - 1,
                4
            )
            .is_empty()
        );
    }

    #[test]
    fn badges_distinguish_live_offline_and_replay_without_guessing() {
        assert_eq!(Badge::from_state(RoomState::Live).label(), "[播] ");
        assert_eq!(Badge::from_state(RoomState::Offline).label(), "[休] ");
        assert_eq!(Badge::from_state(RoomState::Replay).label(), "[重播] ");
        assert_eq!(Badge::from_state(RoomState::Live).description(), "直播中");
        assert_eq!(Badge::from_state(RoomState::Replay).description(), "重播中");
        assert_eq!(Badge::from_state(RoomState::Unknown).label(), "");
        assert_eq!(
            Badge::from_state(RoomState::Unknown).description(),
            "状态待确认"
        );
    }
}
#[test]
fn favorite_rank_puts_live_first_then_replay_offline_unknown() {
    assert_eq!(Badge::Live.favorite_rank(), 0);
    assert_eq!(Badge::Replay.favorite_rank(), 1);
    assert_eq!(Badge::Offline.favorite_rank(), 2);
    assert_eq!(Badge::Unknown.favorite_rank(), 3);
    let mut badges = vec![Badge::Offline, Badge::Live, Badge::Unknown, Badge::Replay];
    badges.sort_by_key(|badge| badge.favorite_rank());
    assert_eq!(
        badges,
        vec![Badge::Live, Badge::Replay, Badge::Offline, Badge::Unknown]
    );
}
