//! Admission policy independent of drawing, networking and real user data.
use crate::{
    core::DanmakuBehavior,
    danmaku::{DanmakuMessage, DanmakuMode},
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Upper bound on ordinary reservations that can mature during one wait.
/// Delaying comments to match playback does not increase the admission rate.
pub fn adaptive_chat_capacity(capacity: usize, wait_ms: u16, rate: f64) -> usize {
    let rate = if rate.is_finite() {
        rate.clamp(1.0, 120.0)
    } else {
        1.0
    };
    let slots = (rate * f64::from(wait_ms.min(1000)) / 1000.0).ceil() as usize;
    capacity.min(slots).max(1)
}

pub fn fine_delay(current_ms: u16, direction: i32) -> u16 {
    (i32::from(current_ms) + direction.signum() * 100).clamp(0, 15_000) as u16
}

/// Normalises text for duplicate detection only: runs of whitespace collapse,
/// full-width ASCII becomes half-width and the result is lower-cased. The first
/// message keeps its original text; only the merge key is normalised.
pub fn normalize_for_merge(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut pending_space = false;
    for character in text.chars() {
        let character = if ('！'..='～').contains(&character) {
            char::from_u32(character as u32 - 0xFEE0).unwrap_or(character)
        } else if character == '　' {
            ' '
        } else {
            character
        };
        if character.is_whitespace() {
            pending_space = !output.is_empty();
            continue;
        }
        if pending_space {
            output.push(' ');
            pending_space = false;
        }
        output.push(character);
    }
    output.make_ascii_lowercase();
    output
}
#[derive(Clone)]
pub struct PendingMessage {
    pub message: DanmakuMessage,
    pub release_at: f64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AdmissionSkip {
    Merged,
    Dropped,
}

struct Group {
    id: String,
    first: f64,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct MergeKey {
    mode: DanmakuMode,
    color: u32,
    font_size: u16,
    prefix: String,
    text: String,
    image: Option<String>,
    large: bool,
}

/// Admission gate for the legacy smooth-admission options.
/// Messages that arrive faster than the configured rate may wait for a short,
/// bounded slot; beyond that they are dropped instead of growing a backlog.
#[derive(Debug, Clone)]
pub struct AdmissionGate {
    rate: f32,
    capacity: usize,
    reservations: VecDeque<f64>,
    last_slot: Option<f64>,
    queue_wait_ms: u16,
}

impl AdmissionGate {
    pub fn new(per_second: u8, queue_wait_ms: u16, queue_capacity: u8) -> Self {
        Self::with_default_rate(per_second, 30.0, queue_wait_ms, queue_capacity)
    }

    /// Builds the gate with the legacy derived rate when the user did not pin
    /// one: rate = max(1, MaxOnScreen / max(2, crossing duration)) messages per
    /// second (danmaku-admission.cs Admitted()).
    pub fn with_default_rate(
        per_second: u8,
        default_rate: f32,
        queue_wait_ms: u16,
        queue_capacity: u8,
    ) -> Self {
        let fallback = if default_rate.is_finite() {
            default_rate.clamp(1.0, 120.0)
        } else {
            30.0
        };
        let rate = if per_second == 0 {
            fallback
        } else {
            f32::from(per_second)
        };
        Self {
            rate,
            capacity: usize::from(queue_capacity.max(1)),
            reservations: VecDeque::new(),
            last_slot: None,
            queue_wait_ms,
        }
    }

    pub fn rate_per_second(&self) -> f32 {
        self.rate
    }

    /// Returns None when the message should be dropped, otherwise the extra
    /// release delay in seconds (0 when a slot was immediately available).
    pub fn admit(&mut self, now: f64) -> Option<f64> {
        if !now.is_finite() {
            return None;
        }
        // Count actual waiting messages, even partway through a slot or after
        // a speed change. The user's separate display delay is not rate debt.
        const EPSILON: f64 = 1e-9;
        while self
            .reservations
            .front()
            .is_some_and(|t| *t <= now + EPSILON)
        {
            self.reservations.pop_front();
        }
        let slot = self
            .last_slot
            .map_or(now, |t| t + 1.0 / f64::from(self.rate));
        if slot <= now + EPSILON {
            self.last_slot = Some(now);
            return Some(0.0);
        }
        let delay = slot - now;
        let capacity =
            adaptive_chat_capacity(self.capacity, self.queue_wait_ms, f64::from(self.rate));
        if delay > f64::from(self.queue_wait_ms) / 1000.0 + EPSILON
            || self.reservations.len() >= capacity
        {
            return None;
        }
        self.reservations.push_back(slot);
        self.last_slot = Some(slot);
        Some(delay)
    }
}

pub struct ChatPipeline {
    settings: DanmakuBehavior,
    groups: BTreeMap<MergeKey, Group>,
    counts: BTreeMap<String, u32>,
    sequence: u64,
    rules: crate::danmaku_rules::CompiledRules,
    gate: Option<AdmissionGate>,
}
impl ChatPipeline {
    pub fn new(settings: DanmakuBehavior) -> Self {
        Self::build(settings, 30.0)
    }

    /// Builds the admission gate with the legacy derived rate (see
    /// DanmakuBehavior::admission_per_second): MaxOnScreen / max(2, duration).
    pub fn new_for_display(
        settings: DanmakuBehavior,
        max_visible: u16,
        duration_secs: f64,
    ) -> Self {
        Self::build(settings, Self::display_rate(max_visible, duration_secs))
    }

    fn display_rate(max_visible: u16, duration_secs: f64) -> f32 {
        let duration = if duration_secs.is_finite() {
            duration_secs.max(2.0)
        } else {
            8.0
        };
        (f32::from(max_visible.max(1)) / duration as f32).clamp(1.0, 120.0)
    }

    pub(crate) fn update_display_rate(&mut self, max_visible: u16, duration_secs: f64) {
        if self.settings.admission_per_second == 0
            && let Some(gate) = &mut self.gate
        {
            // Already reserved slots keep their original release times.
            gate.rate = Self::display_rate(max_visible, duration_secs);
        }
    }

    fn build(settings: DanmakuBehavior, derived_rate: f32) -> Self {
        let rules = crate::danmaku_rules::compile_with_users(
            &settings.blocked_keywords,
            &settings.blocked_users,
            &[],
            &[],
        );
        let gate = if settings.smooth_admission {
            Some(AdmissionGate::with_default_rate(
                settings.admission_per_second,
                derived_rate,
                settings.queue_wait_ms,
                settings.queue_capacity,
            ))
        } else {
            None
        };
        Self {
            settings,
            groups: BTreeMap::new(),
            counts: BTreeMap::new(),
            sequence: 0,
            rules,
            gate,
        }
    }
    /// Applies blocking, visibility, duplicate merging and the admission gate.
    ///
    /// With duplicate merging on, the returned message id is rewritten to
    /// `local-merge-N` (the merge group id). Callers that keep per-message state
    /// keyed by id — e.g. the overlay's highlight colour set — must key it off
    /// the *returned* id, never the wire id, or merged messages lose that state.
    pub fn admit(&mut self, message: DanmakuMessage, now: f64) -> Option<PendingMessage> {
        self.admit_inner(message, now, String::new(), true, || None)
            .ok()
            .map(|(pending, _)| pending)
    }

    /// Only the display copy needs a stable sprite key when merging is off.
    /// Some platforms send no ID at all or reuse one for different messages.
    pub(crate) fn admit_for_display(
        &mut self,
        message: DanmakuMessage,
        now: f64,
        prefix: String,
        has_capacity: bool,
    ) -> Result<PendingMessage, AdmissionSkip> {
        self.admit_with_priority(message, now, prefix, has_capacity, || None)
            .map(|(pending, _)| pending)
    }

    /// Request a weaker slot only when the normal gate is full. Its original
    /// time is preserved so a burst of pins cannot exceed the configured rate.
    pub(crate) fn admit_with_priority(
        &mut self,
        message: DanmakuMessage,
        now: f64,
        prefix: String,
        has_capacity: bool,
        fallback: impl FnOnce() -> Option<(usize, f64)>,
    ) -> Result<(PendingMessage, Option<usize>), AdmissionSkip> {
        let (mut pending, replaced) =
            self.admit_inner(message, now, prefix, has_capacity, fallback)?;
        if !self.settings.merge_duplicates {
            self.sequence = self.sequence.wrapping_add(1);
            pending.message.id = format!("local-chat-{}", self.sequence);
        }
        Ok((pending, replaced))
    }

    /// A settings reload rechecks in-flight and queued messages without
    /// charging another admission slot or modifying a merge count.
    pub(crate) fn allows_message(&self, message: &DanmakuMessage) -> bool {
        if self.rules.is_blocked(message) || !self.mode_visible(message.mode) {
            return false;
        }
        if !self.settings.show_colored
            && message.color != 0
            && (message.color & 0xffffff) != 0xffffff
        {
            return false;
        }
        if message.user_level > 0 && message.user_level < u16::from(self.settings.min_user_level) {
            return false;
        }
        let medal_level = message.medal.as_ref().map(|medal| medal.level).unwrap_or(0);
        medal_level >= u16::from(self.settings.min_medal_level)
    }

    fn admit_inner(
        &mut self,
        mut message: DanmakuMessage,
        now: f64,
        prefix: String,
        has_capacity: bool,
        fallback: impl FnOnce() -> Option<(usize, f64)>,
    ) -> Result<(PendingMessage, Option<usize>), AdmissionSkip> {
        if !self.allows_message(&message) {
            return Err(AdmissionSkip::Dropped);
        }
        let key = self.settings.merge_duplicates.then(|| MergeKey {
            mode: message.mode,
            color: message.color,
            font_size: message.font_size,
            prefix,
            text: normalize_for_merge(&message.text),
            image: if self.settings.show_images {
                message.image_url.clone()
            } else {
                None
            },
            large: self.settings.show_images && message.image_url.is_some() && message.image_large,
        });
        if let Some(group) = key.as_ref().and_then(|k| self.groups.get(k))
            && now - group.first < f64::from(self.settings.merge_window_ms) / 1000.0
            && let Some(count) = self.counts.get_mut(&group.id)
        {
            *count = count.saturating_add(1).min(9999);
            return Err(AdmissionSkip::Merged);
        }
        // A rejected first message has no visible recipient for later repeats.
        // Existing groups can still merge while the queue is full.
        let ready = now + f64::from(self.settings.delay_ms) / 1000.0;
        let queued = match (has_capacity, self.gate.as_mut()) {
            (false, _) => None,
            (true, Some(gate)) => gate.admit(now),
            (true, None) => Some(0.0),
        };
        let (release_at, replaced) = if let Some(wait) = queued {
            (ready + wait, None)
        } else {
            let (index, slot) = fallback().ok_or(AdmissionSkip::Dropped)?;
            // A stale slot must not shorten an intentional playback delay or
            // overrun a newly reduced wait limit.
            if !(slot >= ready
                && slot <= ready + f64::from(self.settings.queue_wait_ms) / 1000.0 + 1e-9)
            {
                return Err(AdmissionSkip::Dropped);
            }
            (slot, Some(index))
        };
        if let Some(key) = key {
            self.sequence = self.sequence.wrapping_add(1);
            message.id = format!("local-merge-{}", self.sequence);
            self.counts.insert(message.id.clone(), 1);
            self.groups.insert(
                key,
                Group {
                    id: message.id.clone(),
                    first: now,
                },
            );
            if self.groups.len() > 2688 {
                // delayed queue plus active flights
                if let Some(key) = self
                    .groups
                    .iter()
                    .min_by(|a, b| a.1.first.total_cmp(&b.1.first))
                    .map(|(k, _)| k.clone())
                {
                    self.groups.remove(&key);
                }
            }
        }
        Ok((
            PendingMessage {
                message,
                release_at,
            },
            replaced,
        ))
    }
    /// Updates the arrival delay without touching merge/gate state (used by the
    /// legacy delay hotkeys while the overlay is running).
    pub fn set_delay_ms(&mut self, delay_ms: u16) {
        self.settings.delay_ms = delay_ms.min(15_000);
    }

    // Playback delay is independent of the short rate queue. A single
    // fixed 128-item limit starves a long, otherwise valid delayed stream.
    pub(crate) fn display_capacity(&self) -> usize {
        let rate = self
            .gate
            .as_ref()
            .map_or(120.0, |gate| f64::from(gate.rate));
        let delayed = (rate * f64::from(self.settings.delay_ms) / 1000.0).ceil() as usize;
        (128 + delayed).min(2048)
    }

    /// Keep local merge IDs unique across a settings reload. A queued or
    /// on-screen message may outlive the settings that admitted it.
    pub(crate) fn reconfigure(&mut self, mut next: Self) {
        next.sequence = self.sequence;
        if next.settings.merge_duplicates {
            next.groups = std::mem::take(&mut self.groups);
            next.counts = std::mem::take(&mut self.counts);
        }
        // A settings reload must not put new messages ahead of existing
        // reservations or grant another immediate slot within the same frame.
        if let (Some(old), Some(new)) = (self.gate.take(), &mut next.gate) {
            new.last_slot = old.last_slot;
            new.reservations = old.reservations;
        }
        *self = next;
    }

    /// Dropping the waiting queue also refunds the reserved admission slots.
    pub(crate) fn reset_admission(&mut self) {
        if let Some(gate) = &mut self.gate {
            gate.reservations.clear();
            gate.last_slot = None;
        }
    }

    /// Whether the configured display mode includes this message position.
    pub fn mode_visible(&self, mode: DanmakuMode) -> bool {
        match mode {
            DanmakuMode::Scroll => self.settings.show_scrolling,
            DanmakuMode::Top => self.settings.show_top,
            DanmakuMode::Bottom => self.settings.show_bottom,
            DanmakuMode::Reverse => self.settings.show_reverse,
        }
    }
    pub fn allows(&self, user: &str, text: &str) -> bool {
        self.allows_event(0, user, text)
    }

    pub fn allows_event(&self, user_id: u64, user: &str, text: &str) -> bool {
        !self.rules.is_blocked(&DanmakuMessage {
            image_url: None,
            id: String::new(),
            user: user.into(),
            text: text.into(),
            mode: DanmakuMode::Scroll,
            color: 0xffffff,
            font_size: 25,
            user_id,
            user_level: 0,
            guard_level: 0,
            medal: None,
            image_width: 0,
            image_height: 0,
            image_large: false,
        })
    }
    pub(crate) fn forget_replaced(&mut self, id: &str) {
        if self.counts.remove(id).is_some() {
            self.groups.retain(|_, group| group.id != id);
        }
    }

    pub fn count(&self, id: &str) -> u32 {
        self.counts.get(id).copied().unwrap_or(1)
    }
    pub fn retain<'a>(&mut self, ids: impl Iterator<Item = &'a str>) {
        let keep: BTreeSet<_> = ids.collect();
        self.retain_ids(&keep);
    }

    pub(crate) fn has_display_groups(&self) -> bool {
        !self.counts.is_empty()
    }

    pub(crate) fn retain_ids(&mut self, keep: &BTreeSet<&str>) {
        self.counts.retain(|id, _| keep.contains(id.as_str()));
        self.groups
            .retain(|_, group| keep.contains(group.id.as_str()));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::danmaku::DanmakuMode;
    fn message() -> DanmakuMessage {
        DanmakuMessage {
            image_url: None,
            id: "server-id".into(),
            user: "synthetic".into(),
            text: "hello world".into(),
            mode: DanmakuMode::Scroll,
            color: 0xffffff,
            font_size: 27,
            user_id: 0,
            user_level: 0,
            guard_level: 0,
            medal: None,
            image_width: 0,
            image_height: 0,
            image_large: false,
        }
    }
    #[test]
    fn blocked_users_and_words_do_not_enter_delay_queue() {
        let settings = DanmakuBehavior {
            blocked_keywords: vec!["WORLD".into()],
            ..Default::default()
        };
        assert!(ChatPipeline::new(settings).admit(message(), 0.0).is_none());
        let settings = DanmakuBehavior {
            blocked_users: vec!["SYNTHETIC".into()],
            ..Default::default()
        };
        assert!(ChatPipeline::new(settings).admit(message(), 0.0).is_none());
    }
    #[test]
    fn duplicates_merge_only_while_the_group_is_still_queued_or_visible() {
        let mut pipe = ChatPipeline::new(DanmakuBehavior {
            delay_ms: 500,
            ..Default::default()
        });
        let first = pipe.admit(message(), 1.0).unwrap();
        assert_eq!(first.release_at, 1.5);
        assert!(pipe.admit(message(), 1.1).is_none());
        assert_eq!(pipe.count(&first.message.id), 2);
        pipe.retain(std::iter::empty());
        let next = pipe.admit(message(), 1.2).unwrap();
        assert_ne!(first.message.id, next.message.id);
    }
    #[test]
    fn duplicate_merge_normalises_only_the_key_not_the_displayed_text() {
        assert_eq!(normalize_for_merge("  Hello   WORLD "), "hello world");
        assert_eq!(normalize_for_merge("ＡＢＣ　１２３"), "abc 123");
        assert_eq!(normalize_for_merge(""), "");
        let mut pipe = ChatPipeline::new(Default::default());
        let first = pipe
            .admit(
                DanmakuMessage {
                    text: "Hello  world".into(),
                    ..message()
                },
                0.0,
            )
            .unwrap();
        assert_eq!(first.message.text, "Hello  world");
        assert!(
            pipe.admit(
                DanmakuMessage {
                    text: "  hello WORLD ".into(),
                    ..message()
                },
                0.1
            )
            .is_none()
        );
        assert_eq!(pipe.count(&first.message.id), 2);
    }

    #[test]
    fn mode_colour_and_level_filters_are_applied_at_admission() {
        let settings = DanmakuBehavior {
            show_top: false,
            show_bottom: false,
            show_colored: false,
            min_user_level: 10,
            min_medal_level: 5,
            ..Default::default()
        };
        let mut pipe = ChatPipeline::new(settings.clone());
        assert!(
            pipe.admit(
                DanmakuMessage {
                    mode: DanmakuMode::Top,
                    ..message()
                },
                0.0
            )
            .is_none()
        );
        assert!(
            pipe.admit(
                DanmakuMessage {
                    mode: DanmakuMode::Bottom,
                    ..message()
                },
                0.0
            )
            .is_none()
        );
        let allowed = || DanmakuMessage {
            user_level: 30,
            medal: Some(crate::danmaku::Medal {
                name: "合成".into(),
                level: 5,
                color: 0,
            }),
            ..message()
        };
        assert!(pipe.admit(allowed(), 0.0).is_some());
        assert!(
            pipe.admit(
                DanmakuMessage {
                    color: 0x123456,
                    ..allowed()
                },
                0.0
            )
            .is_none()
        );
        assert!(
            pipe.admit(
                DanmakuMessage {
                    user_level: 3,
                    ..allowed()
                },
                0.0
            )
            .is_none()
        );
        // A message without a medal cannot satisfy a minimum medal level.
        assert!(
            pipe.admit(
                DanmakuMessage {
                    medal: None,
                    ..allowed()
                },
                0.0
            )
            .is_none()
        );
        assert!(
            pipe.admit(
                DanmakuMessage {
                    medal: Some(crate::danmaku::Medal {
                        name: "合成".into(),
                        level: 4,
                        color: 0
                    }),
                    ..allowed()
                },
                0.0
            )
            .is_none()
        );
        assert!(!pipe.mode_visible(DanmakuMode::Top));
        assert!(pipe.mode_visible(DanmakuMode::Scroll));
    }

    #[test]
    fn admission_gate_limits_the_rate_with_a_bounded_wait() {
        let mut gate = AdmissionGate::new(10, 150, 4);
        assert_eq!(gate.admit(0.0), Some(0.0));
        // Immediately after, the slot is taken: the wait is charged instead of
        // dropping until the bounded wait budget is exhausted.
        let waited = gate.admit(0.0).expect("within wait budget");
        assert!((waited - 0.1).abs() < 1e-4, "{waited}");
        // Deep backlog beyond the wait budget is dropped.
        let mut gate = AdmissionGate::new(1, 1000, 2);
        assert_eq!(gate.admit(0.0), Some(0.0));
        assert_eq!(gate.admit(0.0), Some(1.0));
        assert!(gate.admit(0.0).is_none());
        assert!(gate.admit(f64::NAN).is_none());
        // After enough time another immediate slot is available.
        let mut gate = AdmissionGate::new(1, 0, 4);
        assert_eq!(gate.admit(0.0), Some(0.0));
        assert!(gate.admit(0.1).is_none());
        assert!(gate.admit(1.0).is_some());
        assert!((AdmissionGate::new(0, 0, 1).rate_per_second() - 30.0).abs() < 1e-4);
    }

    #[test]
    fn partial_intervals_do_not_free_reserved_queue_slots() {
        let mut gate = AdmissionGate::new(10, 800, 1);
        assert_eq!(gate.admit(0.0), Some(0.0));
        assert_eq!(gate.admit(0.0), Some(0.1));
        assert_eq!(gate.admit(0.05), None);
        gate.rate = 5.0;
        assert_eq!(gate.admit(0.099), None);
        assert!((gate.admit(0.1).unwrap() - 0.2).abs() < 1e-9);
        assert_eq!(gate.admit(0.299), None);
        assert_eq!(gate.admit(0.5), Some(0.0));
    }

    #[test]
    fn reloading_admission_limits_keeps_old_slots_and_applies_new_limits() {
        let settings = DanmakuBehavior {
            merge_duplicates: false,
            admission_per_second: 10,
            queue_wait_ms: 800,
            queue_capacity: 4,
            ..Default::default()
        };
        let mut pipe = ChatPipeline::new(settings.clone());
        assert_eq!(pipe.admit(message(), 0.0).unwrap().release_at, 0.0);
        assert_eq!(pipe.admit(message(), 0.0).unwrap().release_at, 0.1);
        pipe.reconfigure(ChatPipeline::new(DanmakuBehavior {
            admission_per_second: 5,
            queue_capacity: 1,
            ..settings
        }));
        assert!(pipe.admit(message(), 0.05).is_none());
        assert!((pipe.admit(message(), 0.1).unwrap().release_at - 0.3).abs() < 1e-9);
    }

    #[test]
    fn smooth_admission_queues_a_second_message_instead_of_dropping_it() {
        let mut pipe = ChatPipeline::new(DanmakuBehavior {
            admission_per_second: 5,
            queue_wait_ms: 500,
            queue_capacity: 8,
            ..Default::default()
        });
        let first = pipe.admit(message(), 0.0).expect("first");
        assert_eq!(first.release_at, 0.0);
        // A distinct message (different colour) is queued, not duplicate-merged.
        let second = pipe
            .admit(
                DanmakuMessage {
                    color: 0xff0000,
                    ..message()
                },
                0.0,
            )
            .expect("queued");
        assert!((second.release_at - 0.2).abs() < 1e-4);
        // Disabling smooth admission bypasses the gate entirely.
        let mut plain = ChatPipeline::new(DanmakuBehavior {
            smooth_admission: false,
            merge_duplicates: false,
            ..Default::default()
        });
        for _ in 0..50 {
            assert!(plain.admit(message(), 0.0).is_some());
        }
    }

    #[test]
    fn reverse_messages_follow_the_reverse_display_setting() {
        let mut pipe = ChatPipeline::new(DanmakuBehavior::default());
        assert!(pipe.mode_visible(DanmakuMode::Reverse));
        pipe = ChatPipeline::new(DanmakuBehavior {
            show_reverse: false,
            ..Default::default()
        });
        assert!(!pipe.mode_visible(DanmakuMode::Reverse));
        assert!(
            pipe.admit(
                DanmakuMessage {
                    mode: DanmakuMode::Reverse,
                    ..message()
                },
                0.0
            )
            .is_none()
        );
    }

    #[test]
    fn merged_counts_cannot_change_an_unrelated_message() {
        let mut pipe = ChatPipeline::new(Default::default());
        let first = pipe.admit(message(), 0.0).unwrap();
        let mut other = message();
        other.color = 0xff0000;
        let other = pipe.admit(other, 0.0).unwrap();
        pipe.admit(message(), 0.2);
        assert_eq!(pipe.count(&first.message.id), 2);
        assert_eq!(pipe.count(&other.message.id), 1);
    }

    #[test]
    fn merge_window_starts_at_the_first_message_and_rejected_groups_do_not_linger() {
        let mut pipe = ChatPipeline::new(DanmakuBehavior {
            merge_window_ms: 1000,
            admission_per_second: 2,
            queue_wait_ms: 0,
            ..Default::default()
        });
        let first = pipe.admit(message(), 0.0).unwrap();
        let other = DanmakuMessage {
            text: "other".into(),
            ..message()
        };
        assert!(pipe.admit(other.clone(), 0.1).is_none());
        assert_eq!(
            pipe.admit_for_display(other.clone(), 0.5, String::new(), false)
                .err(),
            Some(AdmissionSkip::Dropped)
        );
        assert!(pipe.admit(other, 0.5).is_some());
        assert_eq!(
            pipe.admit_for_display(message(), 0.9, String::new(), false)
                .err(),
            Some(AdmissionSkip::Merged)
        );
        assert_eq!(pipe.count(&first.message.id), 2);
        let next = pipe.admit(message(), 1.0).expect("the first window ended");
        assert_ne!(first.message.id, next.message.id);
        pipe.retain(std::iter::once(next.message.id.as_str()));
        assert_eq!((pipe.groups.len(), pipe.counts.len()), (1, 1));
        pipe.retain(std::iter::empty());
        assert!(pipe.groups.is_empty() && pipe.counts.is_empty());
    }

    #[test]
    fn unmerged_display_ids_are_unique_even_when_platform_ids_are_missing_or_reused() {
        let mut pipe = ChatPipeline::new(DanmakuBehavior {
            merge_duplicates: false,
            smooth_admission: false,
            ..Default::default()
        });
        let mut ids = BTreeSet::new();
        for id in ["", "", "repeat", "repeat"] {
            let wire = DanmakuMessage {
                id: id.into(),
                ..message()
            };
            assert_eq!(pipe.admit(wire.clone(), 0.0).unwrap().message.id, id);
            let pending = pipe
                .admit_for_display(wire, 0.0, String::new(), true)
                .unwrap();
            assert!(ids.insert(pending.message.id));
        }
    }

    #[test]
    fn user_rules_from_settings_support_uid_name_regex_and_contains() {
        let settings = DanmakuBehavior {
            blocked_users: vec![
                "uid:42".into(),
                "name:Alice".into(),
                "re:^Bob\\d+$".into(),
                "观众".into(),
            ],
            ..Default::default()
        };
        let mut pipe = ChatPipeline::new(settings);
        let blocked = |pipe: &mut ChatPipeline, user: &str, user_id: u64| {
            pipe.admit(
                DanmakuMessage {
                    user: user.into(),
                    user_id,
                    ..message()
                },
                0.0,
            )
            .is_none()
        };
        assert!(blocked(&mut pipe, "anyone", 42));
        assert!(blocked(&mut pipe, "alice", 1));
        assert!(blocked(&mut pipe, "Bob123", 1));
        assert!(blocked(&mut pipe, "老观众", 1));
        assert!(!blocked(&mut pipe, "normal", 7));
        // The live-event filter uses the same compiled rules.
        assert!(!pipe.allows("Alice", "普通消息"));
        assert!(pipe.allows("normal", "普通消息"));
    }

    #[test]
    fn an_invalid_user_rule_is_skipped_instead_of_blocking_everything() {
        let mut pipe = ChatPipeline::new(DanmakuBehavior {
            blocked_users: vec!["re:[abc".into()],
            ..Default::default()
        });
        // The overlay logs the compile error; the pipeline itself keeps working
        // and must not interpret the malformed rule as a match-everything rule.
        assert!(pipe.admit(message(), 0.0).is_some());
    }
}
