//! Bounded danmaku events, protocol decoders and blocking receiver workers.
//!
//! Protocol/model reference: xfgryujk/blivedm (MIT), see
//! `licenses/blivedm-LICENSE.txt` and `docs/danmaku-protocol-sources.md`.
//! The new Rust implementation does not import the legacy application's data.

use crate::auth::CookieVault;
use crate::core::{Platform, Target};
use crate::platforms::CookieSource;
#[path = "danmaku_rich.rs"]
pub mod rich;
#[path = "danmaku_session.rs"]
pub mod session;
use anyhow::{Context, Result, bail, ensure};
use flate2::read::{GzDecoder, ZlibDecoder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    io::{ErrorKind, Read, Write},
    net::{IpAddr, TcpStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::{
    Message, WebSocket, client::IntoClientRequest, protocol::WebSocketConfig,
    stream::MaybeTlsStream,
};

pub const MAX_WIRE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_EXPANDED_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_EVENTS_PER_FRAME: usize = 1024;
pub const MAX_QUEUE_CAPACITY: usize = 1024;
pub const MAX_TEXT_CHARS: usize = 512;
/// Fixed (top/bottom) danmaku leave the screen after this many seconds;
/// the legacy renderer used FixedUntil = createdAt + 4s.
pub const FIXED_LIFETIME_SECS: f64 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DanmakuMode {
    Scroll,
    Top,
    Bottom,
    /// Right-to-left mirror of Scroll (B站 mode 6, the "逆向弹幕" option).
    Reverse,
}

/// Fan medal attached to one B站/斗鱼 message. The name and level are the
/// platform's own values; color is the platform-provided 0xRRGGBB badge color
/// (0 when the platform did not send one).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Medal {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub level: u16,
    #[serde(default)]
    pub color: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DanmakuMessage {
    #[serde(default)]
    pub image_url: Option<String>,
    pub id: String,
    pub user: String,
    pub text: String,
    /// 0xRRGGBB, independent of any rendering framework.
    pub color: u32,
    pub mode: DanmakuMode,
    pub font_size: u16,
    /// Platform user id when the protocol supplies one (0 otherwise).
    #[serde(default)]
    pub user_id: u64,
    /// Platform user level when supplied (0 otherwise).
    #[serde(default)]
    pub user_level: u16,
    /// 0 = none, 1 = 总督, 2 = 提督, 3 = 舰长, as the platform encodes it.
    #[serde(default)]
    pub guard_level: u8,
    #[serde(default)]
    pub medal: Option<Medal>,
    /// Intrinsic size of a server-provided image emoticon (0 when unknown).
    #[serde(default)]
    pub image_width: u16,
    #[serde(default)]
    pub image_height: u16,
    /// A "bulge" emoticon may occupy several text rows.
    #[serde(default)]
    pub image_large: bool,
}

fn sc_default_top_color() -> u32 {
    0xedf5ff
}
fn sc_default_bottom_color() -> u32 {
    0x2a60b2
}
fn sc_default_start_color() -> u32 {
    0x3171d2
}
fn sc_default_font_color() -> u32 {
    0xa3f6ff
}
fn sc_default_name_color() -> u32 {
    0x666666
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuperChat {
    pub id: String,
    pub user: String,
    pub text: String,
    pub price_cents: u64,
    pub duration_secs: u32,
    /// End of a validated platform interval, in Unix seconds. Untimed pushes
    /// and older offline fixtures start a bounded lifetime on arrival.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
    /// Platform-provided translation of the message, when present.
    #[serde(default)]
    pub message_trans: String,
    /// Avatar URL; never fetched unless the overlay loads it through the
    /// bounded image pipeline.
    #[serde(default)]
    pub face: String,
    /// Optional avatar frame image URL (B站 face_frame); empty when the room
    /// does not use one.
    #[serde(default)]
    pub face_frame: String,
    #[serde(default)]
    pub user_level: u16,
    #[serde(default)]
    pub guard_level: u8,
    #[serde(default)]
    pub medal: Option<Medal>,
    /// Upper header band colour (legacy background_color); the content band
    /// uses background_bottom_color.
    #[serde(default = "sc_default_top_color")]
    pub background_color: u32,
    #[serde(default = "sc_default_bottom_color")]
    pub background_bottom_color: u32,
    #[serde(default = "sc_default_start_color")]
    pub background_color_start: u32,
    #[serde(default = "sc_default_font_color")]
    pub message_font_color: u32,
    #[serde(default = "sc_default_name_color")]
    pub name_color: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DanmakuEvent {
    Message(DanmakuMessage),
    SuperChat(SuperChat),
    DeleteSuperChat(String),
    Status(String),
    Live(LiveEvent),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiveEventKind {
    Gift,
    Guard,
    Enter,
    Follow,
    Notice,
    /// Passive room statistics (watched count, likes, popularity rank).
    Status,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveEvent {
    #[serde(default)]
    pub source: LiveEventSource,
    pub id: String,
    pub kind: LiveEventKind,
    pub user: String,
    pub text: String,
    pub count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveEventSource {
    pub user_id: u64,
    pub combo_id: String,
    pub cumulative: bool,
}

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);
impl Cancellation {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

// Preserve arrival order while making room for paid-message/delete/control
// events under a chat flood. Capacity is hard-bounded and producers never wait.
struct EventQueueState {
    queue: VecDeque<(Instant, DanmakuEvent)>,
    latest_status: Option<String>,
    paid_queued: usize,
    capacity: usize,
    senders: usize,
    receiver_alive: bool,
    dropped: u64,
}
struct EventQueue {
    bili_room: AtomicU64,
    emoticon_request: AtomicU64,
    state: Mutex<EventQueueState>,
    wake: Condvar,
    emoticons: Mutex<(u64, rich::EmoticonDictionary)>,
}
pub struct EventSender(Arc<EventQueue>);
pub struct EventReceiver(Arc<EventQueue>);
impl Clone for EventSender {
    fn clone(&self) -> Self {
        if let Ok(mut state) = self.0.state.lock() {
            state.senders += 1;
        }
        Self(self.0.clone())
    }
}
impl Drop for EventSender {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.senders = state.senders.saturating_sub(1);
        }
        self.0.wake.notify_all();
    }
}
impl Drop for EventReceiver {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.receiver_alive = false;
            state.queue.clear();
            state.paid_queued = 0;
            state.latest_status = None;
        }
        self.0.wake.notify_all();
    }
}
fn event_priority(event: &DanmakuEvent) -> u8 {
    match event {
        DanmakuEvent::Message(_) => 0,
        DanmakuEvent::Live(_) => 1,
        DanmakuEvent::Status(_) => 2,
        DanmakuEvent::SuperChat(_) => 3,
        DanmakuEvent::DeleteSuperChat(_) => 4,
    }
}
impl EventSender {
    pub(crate) fn receiver_closed(&self) -> bool {
        self.0
            .state
            .lock()
            .map_or(true, |state| !state.receiver_alive)
    }

    pub(crate) fn wait_for_retry(&self, cancel: &Cancellation, duration: Duration) {
        let deadline = Instant::now() + duration;
        while !cancel.is_cancelled() && !self.receiver_closed() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }

    /// Publish the current room's dictionary to its own receiver.
    pub fn cache_emoticons(&self, dictionary: rich::EmoticonDictionary) {
        if !dictionary.is_empty() {
            self.publish_emoticons(self.begin_emoticon_request(), dictionary);
        }
    }

    // A reconnect can start a second fetch before the first one completes.
    // Compare successful requests by issue order, not response arrival time.
    fn begin_emoticon_request(&self) -> u64 {
        self.0.emoticon_request.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn publish_emoticons(&self, request: u64, dictionary: rich::EmoticonDictionary) {
        if !dictionary.is_empty()
            && !self.receiver_closed()
            && let Ok(mut current) = self.0.emoticons.lock()
            && request > current.0
        {
            *current = (request, dictionary);
        }
    }

    pub fn try_send(
        &self,
        event: DanmakuEvent,
    ) -> std::result::Result<(), mpsc::TrySendError<DanmakuEvent>> {
        let Ok(mut state) = self.0.state.lock() else {
            return Err(mpsc::TrySendError::Disconnected(event));
        };
        if !state.receiver_alive {
            return Err(mpsc::TrySendError::Disconnected(event));
        }
        if let DanmakuEvent::Status(status) = event {
            if state.latest_status.replace(status).is_some() {
                state.dropped = state.dropped.saturating_add(1);
            }
            drop(state);
            self.0.wake.notify_one();
            return Ok(());
        }
        if state.queue.len() >= state.capacity {
            let priority = event_priority(&event);
            // Evict the oldest event of the *lowest* eligible priority. Taking
            // the first lower-priority event can discard an SC for a delete
            // while ordinary chat still occupies a later slot.
            let replace_same = matches!(&event, DanmakuEvent::Message(_));
            let eviction =
                if state.queue.front().is_some_and(|(_, old)| {
                    event_priority(old) == 0 && (priority > 0 || replace_same)
                }) {
                    Some(0)
                } else {
                    state
                        .queue
                        .iter()
                        .map(|(_, old)| event_priority(old))
                        .enumerate()
                        .filter(|(_, old)| *old < priority || (replace_same && *old == priority))
                        .min_by_key(|(_, old)| *old)
                        .map(|(index, _)| index)
                };
            if let Some(index) = eviction {
                if state
                    .queue
                    .remove(index)
                    .is_some_and(|(_, event)| event_priority(&event) >= 3)
                {
                    state.paid_queued -= 1;
                }
                state.dropped = state.dropped.saturating_add(1);
            } else {
                state.dropped = state.dropped.saturating_add(1);
                return Err(mpsc::TrySendError::Full(event));
            }
        }
        if event_priority(&event) >= 3 {
            state.paid_queued += 1;
        }
        state.queue.push_back((Instant::now(), event));
        drop(state);
        self.0.wake.notify_one();
        Ok(())
    }
}
impl EventReceiver {
    /// A visibility transition must not replay ordinary chat from a previous
    /// frame. Paid messages, deletes and connection events keep their order.
    pub(crate) fn clear_chat(&self) {
        if let Ok(mut state) = self.0.state.lock() {
            state
                .queue
                .retain(|(_, event)| !matches!(event, DanmakuEvent::Message(_)));
        }
    }

    /// Only the Bilibili worker publishes a resolved room. Fixtures and other
    /// platforms never start a request. Dropping the receiver discards the reply.
    pub(crate) fn refresh_sc(&self) -> Option<mpsc::Receiver<Vec<SuperChat>>> {
        let room = self.0.bili_room.load(Ordering::Acquire);
        if room == 0 {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("bili-active-sc".into())
            .spawn(move || {
                let url = format!(
                    "https://api.live.bilibili.com/av/v1/SuperChat/getMessageList?room_id={room}"
                );
                if let Ok(url) = url.parse()
                    && let Ok(body) =
                        crate::platforms::public_json_get(url, "https://live.bilibili.com/")
                {
                    let _ = tx.send(active_super_chats(body));
                }
            })
            .ok()?;
        Some(rx)
    }

    /// Clone the snapshot only after a new nonempty dictionary is published.
    pub fn emoticons_after(&self, version: u64) -> Option<(u64, rich::EmoticonDictionary)> {
        let current = self.0.emoticons.lock().ok()?;
        (current.0 != version).then(|| current.clone())
    }

    pub fn try_recv(&self) -> std::result::Result<DanmakuEvent, mpsc::TryRecvError> {
        self.try_recv_since(None).map(|(_, event)| event)
    }

    /// A suspended overlay can have old chat waiting in the socket inbox
    /// before the display scheduler has seen it. Never age out SC or deletes.
    pub(crate) fn try_recv_since(
        &self,
        chat_cutoff: Option<Instant>,
    ) -> std::result::Result<(Instant, DanmakuEvent), mpsc::TryRecvError> {
        let mut state = self
            .0
            .state
            .lock()
            .map_err(|_| mpsc::TryRecvError::Disconnected)?;
        if let Some(status) = state.latest_status.take() {
            return Ok((Instant::now(), DanmakuEvent::Status(status)));
        }
        // The visual consumer has a short per-frame budget. Under a flood
        // skip ahead to SC and withdrawals, in their original relative order.
        // Raw readers and ordinary low-volume streams remain strict FIFO.
        if chat_cutoff.is_some()
            && state.paid_queued > 0
            && state.queue.len() > 64
            && let Some(index) = state
                .queue
                .iter()
                .position(|(_, event)| event_priority(event) >= 3)
            && let Some(row) = state.queue.remove(index)
        {
            state.paid_queued -= 1;
            return Ok(row);
        }
        while let Some((received, event)) = state.queue.pop_front() {
            if event_priority(&event) >= 3 {
                state.paid_queued -= 1;
            }
            if matches!(event, DanmakuEvent::Message(_))
                && chat_cutoff.is_some_and(|cutoff| received < cutoff)
            {
                state.dropped = state.dropped.saturating_add(1);
                continue;
            }
            return Ok((received, event));
        }
        Err(if state.senders == 0 {
            mpsc::TryRecvError::Disconnected
        } else {
            mpsc::TryRecvError::Empty
        })
    }
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<DanmakuEvent, mpsc::RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        let mut state = self
            .0
            .state
            .lock()
            .map_err(|_| mpsc::RecvTimeoutError::Disconnected)?;
        loop {
            if let Some(status) = state.latest_status.take() {
                return Ok(DanmakuEvent::Status(status));
            }
            if let Some((_, event)) = state.queue.pop_front() {
                if event_priority(&event) >= 3 {
                    state.paid_queued -= 1;
                }
                return Ok(event);
            }
            if state.senders == 0 {
                return Err(mpsc::RecvTimeoutError::Disconnected);
            }
            let Some(wait) = deadline.checked_duration_since(Instant::now()) else {
                return Err(mpsc::RecvTimeoutError::Timeout);
            };
            let (next, _) = self
                .0
                .wake
                .wait_timeout(state, wait)
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)?;
            state = next;
        }
    }
    pub fn dropped_count(&self) -> u64 {
        self.0.state.lock().map(|s| s.dropped).unwrap_or(0)
    }
}
pub fn bounded_channel(capacity: usize) -> (EventSender, EventReceiver) {
    let shared = Arc::new(EventQueue {
        bili_room: AtomicU64::new(0),
        emoticon_request: AtomicU64::new(0),
        emoticons: Mutex::default(),
        state: Mutex::new(EventQueueState {
            queue: VecDeque::new(),
            latest_status: None,
            paid_queued: 0,
            capacity: capacity.clamp(1, MAX_QUEUE_CAPACITY),
            senders: 1,
            receiver_alive: true,
            dropped: 0,
        }),
        wake: Condvar::new(),
    });
    (EventSender(shared.clone()), EventReceiver(shared))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    Dropped,
    Closed,
}
pub fn emit(sender: &EventSender, event: DanmakuEvent) -> Delivery {
    match sender.try_send(event) {
        Ok(()) => Delivery::Sent,
        Err(TrySendError::Full(_)) => Delivery::Dropped,
        Err(TrySendError::Disconnected(_)) => Delivery::Closed,
    }
}

fn limit(text: &str) -> String {
    text.chars().take(MAX_TEXT_CHARS).collect()
}
fn text(value: &Value) -> String {
    match value {
        Value::String(v) => limit(v),
        Value::Number(v) => v.to_string(),
        _ => String::new(),
    }
}
fn number(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .unwrap_or(0)
}

// Zero is a missing platform identifier. Anonymous cards remain independently
// dismissible, while real numeric ids match both JSON numbers and STT strings.
fn sc_wire_id(value: &str) -> String {
    let value = value.trim();
    if value.bytes().all(|b| b.is_ascii_digit()) {
        return limit(value.trim_start_matches('0'));
    }
    if value
        .strip_prefix('-')
        .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()))
    {
        return String::new();
    }
    limit(value)
}

/// Parses a platform colour string such as "#FF00AA" or "#80FF00AA".
fn hex_color(value: &Value) -> Option<u32> {
    let text = value.as_str()?.trim();
    let digits = text.trim_start_matches('#');
    let digits = if digits.len() == 8 {
        &digits[2..]
    } else {
        digits
    };
    (digits.len() == 6)
        .then(|| u32::from_str_radix(digits, 16).ok())
        .flatten()
        .map(|color| color & 0xffffff)
}

/// Guard level 0/1/2/3 from an integer field; anything outside stays 0.
fn guard_level_from(value: &Value) -> u8 {
    number(value).min(3) as u8
}

/// Builds one live-event user name, preferring the first non-empty source.
fn first_text(primary: &Value, fallback: &Value) -> String {
    let primary = text(primary);
    if primary.is_empty() {
        text(fallback)
    } else {
        primary
    }
}

fn decode_bili_json(bytes: &[u8], output: &mut Vec<DanmakuEvent>) -> Result<()> {
    decode_bili_value(serde_json::from_slice(bytes)?, output)
}

fn active_super_chats(mut body: Value) -> Vec<SuperChat> {
    if body["code"].as_i64() != Some(0) {
        return Vec::new();
    }
    let Some(rows) = body.pointer_mut("/data/list").and_then(Value::as_array_mut) else {
        return Vec::new();
    };
    let mut cards = Vec::new();
    for row in rows.iter_mut().take(200) {
        if number(&row["id"]) == 0 {
            continue;
        }
        let mut events = Vec::new();
        let value = serde_json::json!({"cmd":"SUPER_CHAT_MESSAGE","data":row.take()});
        if decode_bili_value(value, &mut events).is_ok()
            && let Some(DanmakuEvent::SuperChat(card)) = events.pop()
            && card.end_time.is_some()
            && !card.text.trim().is_empty()
        {
            cards.push(card);
        }
    }
    cards.sort_by_key(|card| {
        card.end_time
            .unwrap_or_default()
            .saturating_sub(u64::from(card.duration_secs))
    });
    cards
}

fn decode_bili_value(value: Value, output: &mut Vec<DanmakuEvent>) -> Result<()> {
    let cmd = value["cmd"]
        .as_str()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    match cmd {
        "DANMU_MSG" => {
            let info = &value["info"];
            let head = &info[0];
            let mut body = text(&info[1]);
            // dm_type == 1 carries a server-provided image emoticon at head[13]
            // ({url,width,height,bulge_display}). Older local fixtures put the
            // image object directly at head[12]; accept that only when it really
            // carries a URL, so a real numeric head[12] is never misread.
            let emoticon = if number(&head[12]) == 1 {
                &head[13]
            } else if head[12]["url"].is_string() {
                &head[12]
            } else {
                &Value::Null
            };
            let image_url = emoticon["url"]
                .as_str()
                .and_then(|url| crate::images::approved_url(url).ok())
                .map(|url| url.to_string());
            let image_width = number(&emoticon["width"]).min(4096) as u16;
            let image_height = number(&emoticon["height"]).min(4096) as u16;
            let image_large = match &emoticon["bulge_display"] {
                Value::Bool(value) => *value,
                Value::Number(value) => value.as_u64() == Some(1),
                Value::String(value) => value == "1" || value.eq_ignore_ascii_case("true"),
                _ => false,
            };
            let mut user = text(&info[2][1]);
            let guard_from_new_layout = number(&head[15]["user"]["guard"]["level"]);
            if user.is_empty() {
                user = text(&head[15]["user"]["base"]["name"]);
            }
            // The new head[15] layout wins when present; info[7] is the legacy
            // fallback, exactly like the C# guard-level resolution order.
            let guard_level = if guard_from_new_layout > 0 {
                guard_from_new_layout.min(3) as u8
            } else {
                number(&info[7]).min(3) as u8
            };
            let user_level = number(&info[4][0]).min(600) as u16;
            let medal = info[3]
                .as_array()
                .filter(|medal| medal.len() >= 5)
                .map(|medal| Medal {
                    name: text(&medal[1]),
                    level: number(&medal[0]).min(999) as u16,
                    color: number(&medal[4]) as u32 & 0xffffff,
                })
                .filter(|medal| !medal.name.is_empty());
            if body.is_empty() && image_url.is_none() {
                return Ok(());
            }
            if body.is_empty() {
                // Keep a text fallback for the "images off" mode and for width
                // measurement; the image itself is drawn over this placeholder.
                body = "[表情]".into();
            }
            let mode = match number(&head[1]) {
                4 => DanmakuMode::Bottom,
                5 => DanmakuMode::Top,
                6 => DanmakuMode::Reverse,
                _ => DanmakuMode::Scroll,
            };
            output.push(DanmakuEvent::Message(DanmakuMessage {
                image_url,
                id: text(&head[5]),
                user,
                text: body,
                color: head[3].as_u64().unwrap_or(0xffffff) as u32 & 0xffffff,
                mode,
                font_size: number(&head[2]).clamp(8, 96) as u16,
                user_id: number(&info[2][0]),
                user_level,
                guard_level,
                medal,
                image_width,
                image_height,
                image_large,
            }));
        }
        "SUPER_CHAT_MESSAGE" => {
            let data = &value["data"];
            if !data.is_object() {
                return Ok(());
            }
            let user_info = &data["user_info"];
            // In a snapshot `time` is the remaining interval. In a replayed
            // push it can still be the full duration. Prefer a valid pair.
            let start = number(&data["start_time"]);
            let end = number(&data["end_time"]);
            let timed = start > 0 && end > start && end - start <= 3600;
            let medal = if data["medal_info"].is_object() {
                let medal = &data["medal_info"];
                Some(Medal {
                    name: text(&medal["medal_name"]),
                    level: number(&medal["medal_level"]).min(999) as u16,
                    color: number(&medal["medal_color"]).min(0xffff_ffff) as u32 & 0xffffff,
                })
                .filter(|medal| !medal.name.is_empty())
            } else {
                None
            };
            output.push(DanmakuEvent::SuperChat(SuperChat {
                id: sc_wire_id(&text(&data["id"])),
                user: text(&user_info["uname"]),
                text: text(&data["message"]),
                price_cents: number(&data["price"]).saturating_mul(100),
                duration_secs: if timed {
                    (end - start) as u32
                } else if data["time"].is_null() {
                    60
                } else {
                    number(&data["time"]).clamp(1, 3600) as u32
                },
                end_time: timed.then_some(end),
                message_trans: text(&data["message_trans"]),
                face: user_info["face"]
                    .as_str()
                    .and_then(|url| crate::images::approved_url(url).ok())
                    .map(|url| url.to_string())
                    .unwrap_or_default(),
                face_frame: user_info["face_frame"]
                    .as_str()
                    .and_then(|url| crate::images::approved_url(url).ok())
                    .map(|url| url.to_string())
                    .unwrap_or_default(),
                user_level: number(&user_info["user_level"]).min(600) as u16,
                guard_level: number(&user_info["guard_level"]).min(3) as u8,
                medal,
                background_color: hex_color(&data["background_color"])
                    .unwrap_or_else(sc_default_top_color),
                background_bottom_color: hex_color(&data["background_bottom_color"])
                    .unwrap_or_else(sc_default_bottom_color),
                background_color_start: hex_color(&data["background_color_start"])
                    .unwrap_or_else(sc_default_start_color),
                message_font_color: hex_color(&data["message_font_color"])
                    .unwrap_or_else(sc_default_font_color),
                name_color: hex_color(&user_info["name_color"])
                    .unwrap_or_else(sc_default_name_color),
            }));
        }
        "SUPER_CHAT_MESSAGE_DELETE" => {
            if let Some(ids) = value["data"]["ids"].as_array() {
                let mut seen = std::collections::BTreeSet::new();
                for id in ids {
                    if output.len() >= MAX_EVENTS_PER_FRAME {
                        break;
                    }
                    let id = number(id);
                    if id != 0 && seen.insert(id) {
                        output.push(DanmakuEvent::DeleteSuperChat(id.to_string()));
                    }
                }
            }
        }
        "SEND_GIFT" | "COMBO_SEND" | "GUARD_BUY" | "USER_TOAST_MSG" | "USER_TOAST_MSG_V2"
        | "INTERACT_WORD" | "WELCOME" | "WELCOME_GUARD" | "ENTRY_EFFECT" => {
            if cmd == "INTERACT_WORD" && !matches!(number(&value["data"]["msg_type"]), 1 | 2) {
                return Ok(());
            }
            let data = &value["data"];
            // Guard purchases from the auto-renew channel are duplicate noise.
            if matches!(cmd, "GUARD_BUY" | "USER_TOAST_MSG" | "USER_TOAST_MSG_V2")
                && number(&data["source"]) == 2
            {
                return Ok(());
            }
            let mut user = first_text(&data["uname"], &data["username"]);
            if user.is_empty() {
                user = text(&data["sender_uinfo"]["base"]["name"]);
            }
            let kind = match cmd {
                "GUARD_BUY" | "USER_TOAST_MSG" | "USER_TOAST_MSG_V2" => LiveEventKind::Guard,
                "SEND_GIFT" | "COMBO_SEND" => LiveEventKind::Gift,
                "INTERACT_WORD" if number(&data["msg_type"]) == 2 => LiveEventKind::Follow,
                _ => LiveEventKind::Enter,
            };
            let guard = guard_level_from(&data["guard_level"]);
            let name = if kind == LiveEventKind::Gift {
                let name = first_text(&data["giftName"], &data["gift_name"]);
                if name.is_empty() {
                    "礼物".to_owned()
                } else {
                    name
                }
            } else {
                String::new()
            };
            let event_text = match kind {
                LiveEventKind::Enter => "进入直播间".to_owned(),
                LiveEventKind::Follow => "关注了主播".to_owned(),
                LiveEventKind::Guard => match guard {
                    1 => "开通总督".to_owned(),
                    2 => "开通提督".to_owned(),
                    _ => "开通舰长".to_owned(),
                },
                _ => name,
            };
            let count = if cmd == "COMBO_SEND" {
                number(&data["total_num"]).max(number(&data["num"]))
            } else {
                number(&data["num"])
            };
            output.push(DanmakuEvent::Live(LiveEvent {
                source: LiveEventSource {
                    user_id: number(&data["uid"]),
                    combo_id: first_text(&data["combo_id"], &data["batch_combo_id"]),
                    cumulative: cmd == "COMBO_SEND",
                },
                id: if cmd == "COMBO_SEND" {
                    String::new()
                } else {
                    first_text(&data["tid"], &data["id"])
                },
                kind,
                user,
                text: rich::sanitize_event_text(&event_text, MAX_TEXT_CHARS),
                count: count.max(1).min(999999) as u32,
            }));
        }
        "WATCHED_CHANGE" | "ONLINE_RANK_COUNT" | "LIKE_INFO_V3_UPDATE" => {
            let data = &value["data"];
            let topic = match cmd {
                "WATCHED_CHANGE" => "watched",
                "ONLINE_RANK_COUNT" => "rank-count",
                _ => "likes",
            };
            let value_text = match cmd {
                "WATCHED_CHANGE" => first_text(&data["text_large"], &data["num"]),
                "ONLINE_RANK_COUNT" => text(&data["count"]),
                _ => first_text(&data["click_count"], &data["total_like"]),
            };
            if value_text.is_empty() {
                return Ok(());
            }
            let label = match topic {
                "watched" => "看过",
                "rank-count" => "高能榜",
                _ => "点赞",
            };
            output.push(DanmakuEvent::Live(LiveEvent {
                id: String::new(),
                kind: LiveEventKind::Status,
                source: Default::default(),
                user: String::new(),
                text: rich::sanitize_event_text(&format!("{label} {value_text}"), MAX_TEXT_CHARS),
                count: 1,
            }));
        }
        "NOTICE_MSG" => {
            let data = if value["data"].is_object() {
                &value["data"]
            } else {
                &value
            };
            let notice = first_text(&data["msg_common"], &data["msg_self"]);
            if !notice.is_empty() {
                output.push(DanmakuEvent::Live(LiveEvent {
                    id: text(&data["id"]),
                    kind: LiveEventKind::Notice,
                    source: Default::default(),
                    user: String::new(),
                    text: rich::sanitize_event_text(&notice, MAX_TEXT_CHARS),
                    count: 1,
                }));
            }
        }
        "POPULARITY_RED_POCKET_START" | "POPULARITY_RED_POCKET_NEW" => {
            output.push(DanmakuEvent::Live(LiveEvent {
                id: text(&value["data"]["lot_id"]),
                kind: LiveEventKind::Notice,
                source: Default::default(),
                user: String::new(),
                text: "直播间红包活动开始".into(),
                count: 1,
            }));
        }
        "SEND_GIFT_V2" | "INTERACT_WORD_V2" => {
            if let Some(encoded) = value["data"]["pb"]
                .as_str()
                .filter(|s| s.len() <= 256 * 1024)
            {
                use base64::Engine;
                if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(encoded) {
                    if let Ok(fields) = proto_fields(&raw) {
                        let user = proto_bytes(&fields, 2)
                            .and_then(|b| std::str::from_utf8(b).ok())
                            .map(limit)
                            .unwrap_or_default();
                        if cmd == "INTERACT_WORD_V2" {
                            let kind = fields.iter().find(|f| f.tag == 5).and_then(|f| f.number);
                            if matches!(kind, Some(1 | 2)) {
                                output.push(DanmakuEvent::Live(LiveEvent {
                                    id: String::new(),
                                    source: LiveEventSource {
                                        user_id: fields
                                            .iter()
                                            .find(|f| f.tag == 1)
                                            .and_then(|f| f.number)
                                            .unwrap_or(0),
                                        ..Default::default()
                                    },
                                    kind: if kind == Some(1) {
                                        LiveEventKind::Enter
                                    } else {
                                        LiveEventKind::Follow
                                    },
                                    user,
                                    text: if kind == Some(1) {
                                        "进入直播间"
                                    } else {
                                        "关注了主播"
                                    }
                                    .into(),
                                    count: 1,
                                }));
                            }
                        } else {
                            for gift in fields
                                .iter()
                                .filter(|f| f.tag == 10)
                                .filter_map(|f| f.bytes)
                                .take(64)
                            {
                                if let Ok(g) = proto_fields(gift) {
                                    let name = proto_bytes(&g, 2)
                                        .and_then(|b| std::str::from_utf8(b).ok())
                                        .map(limit)
                                        .unwrap_or_default();
                                    if !name.is_empty() {
                                        output.push(DanmakuEvent::Live(LiveEvent {
                                            source: LiveEventSource {
                                                user_id: fields
                                                    .iter()
                                                    .find(|f| f.tag == 1)
                                                    .and_then(|f| f.number)
                                                    .unwrap_or(0),
                                                ..Default::default()
                                            },
                                            id: proto_bytes(&g, 9)
                                                .and_then(|b| std::str::from_utf8(b).ok())
                                                .map(limit)
                                                .unwrap_or_default(),
                                            kind: LiveEventKind::Gift,
                                            user: user.clone(),
                                            text: name,
                                            count: g
                                                .iter()
                                                .find(|f| f.tag == 3)
                                                .and_then(|f| f.number)
                                                .unwrap_or(1)
                                                .clamp(1, 999999)
                                                as u32,
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    ensure!(
        output.len() <= MAX_EVENTS_PER_FRAME,
        "too many danmaku events in one frame"
    );
    Ok(())
}

fn expand<R: Read>(input: R, budget: &mut usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    input.take((*budget + 1) as u64).read_to_end(&mut output)?;
    ensure!(output.len() <= *budget, "expanded danmaku exceeds budget");
    *budget -= output.len();
    Ok(output)
}

pub fn bili_packet(operation: u32, version: u16, body: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        body.len() <= MAX_WIRE_BYTES - 16,
        "Bilibili packet too large"
    );
    let mut packet = Vec::with_capacity(16 + body.len());
    packet.extend_from_slice(&((body.len() + 16) as u32).to_be_bytes());
    packet.extend_from_slice(&16_u16.to_be_bytes());
    packet.extend_from_slice(&version.to_be_bytes());
    packet.extend_from_slice(&operation.to_be_bytes());
    packet.extend_from_slice(&1_u32.to_be_bytes());
    packet.extend_from_slice(body);
    Ok(packet)
}

/// Includes concatenated packets and bounded nested zlib/Brotli packets.
pub fn decode_bili(bytes: &[u8]) -> Result<Vec<DanmakuEvent>> {
    Ok(decode_bili_frame(bytes)?.events)
}

#[derive(Default)]
struct BiliBatch {
    events: Vec<DanmakuEvent>,
    heartbeat_ack: bool,
    authenticated: bool,
}

fn decode_bili_frame(bytes: &[u8]) -> Result<BiliBatch> {
    ensure!(
        bytes.len() <= MAX_WIRE_BYTES,
        "Bilibili frame exceeds wire budget"
    );
    let mut output = BiliBatch::default();
    let mut budget = MAX_EXPANDED_BYTES;
    bili_packets(bytes, 0, &mut budget, &mut output)?;
    Ok(output)
}

fn bili_packets(
    mut bytes: &[u8],
    depth: usize,
    budget: &mut usize,
    output: &mut BiliBatch,
) -> Result<()> {
    ensure!(depth <= 4, "danmaku compression nesting exceeds limit");
    while !bytes.is_empty() {
        ensure!(bytes.len() >= 16, "truncated Bilibili packet header");
        let length = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let header = u16::from_be_bytes(bytes[4..6].try_into().unwrap()) as usize;
        let version = u16::from_be_bytes(bytes[6..8].try_into().unwrap());
        let operation = u32::from_be_bytes(bytes[8..12].try_into().unwrap());
        ensure!(
            length >= header && header >= 16 && length <= bytes.len(),
            "invalid Bilibili packet length"
        );
        let payload = &bytes[header..length];
        match (operation, version) {
            (5, 2) => {
                let decoded = expand(ZlibDecoder::new(payload), budget)?;
                bili_packets(&decoded, depth + 1, budget, output)?;
            }
            (5, 3) => {
                let decoded = expand(brotli::Decompressor::new(payload, 4096), budget)?;
                bili_packets(&decoded, depth + 1, budget, output)?;
            }
            (5, 0 | 1) => decode_bili_json(payload, &mut output.events)?,
            (5, _) => bail!("unsupported Bilibili compression version"),
            (3, _) => {
                ensure!(payload.len() >= 4, "B站心跳回执格式不完整");
                output.heartbeat_ack = true;
                // The server can echo the sent heartbeat text outside the
                // response's declared length (blivedm ws_base.py).
                if &bytes[length..] == b"[object Object]" {
                    break;
                }
            }
            (8, _) => {
                let value: Value = serde_json::from_slice(payload)?;
                let code = value["code"]
                    .as_i64()
                    .context("B站弹幕认证回执缺少有效结果码")?;
                ensure!(code == 0, "B站弹幕认证未通过（错误码 {code}）");
                output.authenticated = true;
                output
                    .events
                    .push(DanmakuEvent::Status("B站弹幕已认证，等待新消息".into()));
            }
            _ => {}
        }
        ensure!(
            output.events.len() <= MAX_EVENTS_PER_FRAME,
            "too many danmaku events"
        );
        bytes = &bytes[length..];
    }
    Ok(())
}

pub fn encode_stt(fields: &[(&str, &str)]) -> String {
    let escape = |value: &str| value.replace('@', "@A").replace('/', "@S");
    fields
        .iter()
        .map(|(key, value)| format!("{}@={}/", escape(key), escape(value)))
        .collect()
}

pub fn decode_stt(body: &str) -> Result<BTreeMap<String, String>> {
    ensure!(body.len() <= MAX_WIRE_BYTES, "STT message exceeds budget");
    let mut result = BTreeMap::new();
    for entry in body.split('/').filter(|entry| !entry.is_empty()) {
        ensure!(result.len() < 256, "too many STT fields");
        let Some((key, value)) = entry.split_once("@=") else {
            continue;
        };
        let decode = |part: &str| part.replace("@S", "/").replace("@A", "@");
        result.insert(decode(key), decode(value));
    }
    Ok(result)
}

pub fn douyu_packet(body: &str, server: bool) -> Result<Vec<u8>> {
    ensure!(
        body.len() <= MAX_WIRE_BYTES - 13 && !body.contains('\0'),
        "invalid Douyu payload"
    );
    let length = (body.len() + 9) as u32;
    let mut packet = Vec::with_capacity(length as usize + 4);
    packet.extend_from_slice(&length.to_le_bytes());
    packet.extend_from_slice(&length.to_le_bytes());
    packet.extend_from_slice(&(if server { 690_u16 } else { 689_u16 }).to_le_bytes());
    packet.extend_from_slice(&[0, 0]);
    packet.extend_from_slice(body.as_bytes());
    packet.push(0);
    Ok(packet)
}

#[derive(Default)]
pub struct DouyuDecoder {
    pending: Vec<u8>,
}
#[derive(Default, Debug)]
pub struct DouyuBatch {
    pub events: Vec<DanmakuEvent>,
    pub ping_requested: bool,
    protocol_activity: bool,
    authenticated: bool,
}

impl DouyuDecoder {
    pub fn finish(&self) -> Result<()> {
        ensure!(self.pending.is_empty(), "truncated Douyu frame");
        Ok(())
    }
    /// TCP reads may split or concatenate frames at arbitrary byte positions.
    pub fn push(&mut self, bytes: &[u8]) -> Result<DouyuBatch> {
        ensure!(
            self.pending.len().saturating_add(bytes.len()) <= MAX_WIRE_BYTES,
            "Douyu pending frame exceeds budget"
        );
        self.pending.extend_from_slice(bytes);
        let mut consumed = 0;
        let mut batch = DouyuBatch::default();
        while self.pending.len() - consumed >= 12 {
            let frame = &self.pending[consumed..];
            let length = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
            ensure!(
                length >= 9 && length <= MAX_WIRE_BYTES - 4,
                "invalid Douyu frame length"
            );
            ensure!(frame[..4] == frame[4..8], "Douyu repeated length mismatch");
            ensure!(
                u16::from_le_bytes(frame[8..10].try_into().unwrap()) == 690
                    && frame[10..12] == [0, 0],
                "invalid Douyu frame type"
            );
            if frame.len() < length + 4 {
                break;
            }
            ensure!(frame[length + 3] == 0, "Douyu frame lacks terminator");
            let body = std::str::from_utf8(&frame[12..length + 3])?;
            let fields = decode_stt(body)?;
            batch.protocol_activity |= fields.get("type").is_some_and(|kind| !kind.is_empty());
            match fields.get("type").map(String::as_str) {
                Some("pingreq") => batch.ping_requested = true,
                Some("loginres") => {
                    batch.authenticated = true;
                    batch.events.push(DanmakuEvent::Status(
                        "斗鱼弹幕服务器已连接，等待新消息".into(),
                    ));
                }
                Some("chatmsg") => {
                    if let Some(event) = douyu_message(&fields) {
                        batch.events.push(DanmakuEvent::Message(event));
                    }
                }
                Some("dgb") | Some("uenter") => {
                    let gift = fields.get("type").is_some_and(|s| s == "dgb");
                    let user = limit(fields.get("nn").map(String::as_str).unwrap_or(""));
                    batch.events.push(DanmakuEvent::Live(LiveEvent {
                        source: LiveEventSource {
                            user_id: fields.get("uid").and_then(|s| s.parse().ok()).unwrap_or(0),
                            ..Default::default()
                        },
                        id: limit(fields.get("cid").map(String::as_str).unwrap_or("")),
                        kind: if gift {
                            LiveEventKind::Gift
                        } else {
                            LiveEventKind::Enter
                        },
                        user,
                        text: if gift {
                            limit(fields.get("gn").map(String::as_str).unwrap_or("赠送礼物"))
                        } else {
                            "进入直播间".into()
                        },
                        count: fields
                            .get("gfcnt")
                            .and_then(|s| s.parse::<u32>().ok())
                            .unwrap_or(1)
                            .clamp(1, 999999),
                    }));
                }
                Some("comm_chatmsg") if fields.get("btype").is_some_and(|s| s == "voiceDanmu") => {
                    let nested = fields
                        .get("chatmsg")
                        .map(|s| decode_stt(s))
                        .transpose()?
                        .unwrap_or_default();
                    let value = |key: &str| {
                        nested
                            .get(key)
                            .filter(|s| !s.is_empty())
                            .or_else(|| fields.get(key))
                            .map(String::as_str)
                            .unwrap_or_default()
                    };
                    let n = |key: &str| {
                        fields
                            .get(key)
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(0)
                    };
                    let price_cents = n("cprice").max(n("crealPrice"));
                    let (
                        background_bottom_color,
                        background_color_start,
                        message_font_color,
                        name_color,
                    ) = douyu_super_chat_colors(price_cents);
                    batch.events.push(DanmakuEvent::SuperChat(SuperChat {
                        id: sc_wire_id(fields.get("vrid").map(String::as_str).unwrap_or_default()),
                        user: limit(value("nn")),
                        text: limit(value("txt")),
                        price_cents,
                        duration_secs: if n("cet") == 0 {
                            60
                        } else {
                            n("cet").min(3600) as u32
                        },
                        end_time: None,
                        message_trans: String::new(),
                        face: douyu_face(value("ic")),
                        face_frame: String::new(),
                        user_level: value("level").parse::<u64>().unwrap_or(0).min(600) as u16,
                        guard_level: 0,
                        medal: douyu_medal(value("bnn"), value("bl")),
                        background_color: 0xedf5ff,
                        background_bottom_color,
                        background_color_start,
                        message_font_color,
                        name_color,
                    }));
                }
                _ => {}
            }
            ensure!(
                batch.events.len() <= MAX_EVENTS_PER_FRAME,
                "too many Douyu events in one batch"
            );
            consumed += length + 4;
        }
        self.pending.drain(..consumed);
        Ok(batch)
    }
}

fn douyu_message(fields: &BTreeMap<String, String>) -> Option<DanmakuMessage> {
    let body = fields.get("txt")?;
    if body.is_empty() {
        return None;
    }
    let field = |key: &str| fields.get(key).map(String::as_str).unwrap_or("");
    Some(DanmakuMessage {
        image_url: None,
        id: limit(field("cid")),
        user: limit(field("nn")),
        text: limit(body),
        color: douyu_color(field("col")),
        mode: DanmakuMode::Scroll,
        font_size: 25,
        user_id: field("uid").parse::<u64>().unwrap_or(0),
        user_level: field("level").parse::<u64>().unwrap_or(0).min(600) as u16,
        guard_level: 0,
        medal: douyu_medal(field("bnn"), field("bl")),
        image_width: 0,
        image_height: 0,
        image_large: false,
    })
}

/// Platform chat color index (0 = white). Table cross-checked against the
/// legacy DouyuColor switch and the referenced colour tables.
fn douyu_color(index: &str) -> u32 {
    match index.parse::<u8>().unwrap_or(0) {
        1 => 0xff0000,
        2 => 0x1e87f0,
        3 => 0x7ac84b,
        4 => 0xff7f00,
        5 => 0x9b39f4,
        6 => 0xff69b4,
        _ => 0xffffff,
    }
}

fn douyu_medal(name: &str, level: &str) -> Option<Medal> {
    let name = limit(name);
    if name.is_empty() {
        return None;
    }
    Some(Medal {
        name,
        level: level.parse::<u64>().unwrap_or(0).min(999) as u16,
        color: 0,
    })
}

/// Douyu avatar keys are plain upload names; anything else is rejected rather
/// than pasted into a CDN URL.
fn douyu_face(name: &str) -> String {
    if name.is_empty()
        || name.len() > 256
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return String::new();
    }
    let address = format!("https://apic.douyucdn.cn/upload/{name}_small.jpg");
    crate::images::approved_url(&address)
        .map(|url| url.to_string())
        .unwrap_or_default()
}

/// Local price tiers for Douyu's paid messages (the platform sends no colours).
fn douyu_super_chat_colors(price_cents: u64) -> (u32, u32, u32, u32) {
    let yuan = price_cents / 100;
    if yuan >= 1000 {
        (0x962814, 0x962814, 0x5a140a, 0x781e0a)
    } else if yuan >= 100 {
        (0xbe2850, 0xbe2850, 0x781432, 0xa01e46)
    } else if yuan >= 50 {
        (0xc87814, 0xc87814, 0x824600, 0xaa6414)
    } else {
        (0x292a60, 0xc1c1ff, 0xf5f5ff, 0xe1e1ff)
    }
}

/// Minimal bounded protobuf field view; groups are rejected, unknown fields skipped.
#[derive(Debug)]
struct ProtoField<'a> {
    tag: u32,
    bytes: Option<&'a [u8]>,
    number: Option<u64>,
}

fn varint(bytes: &[u8], cursor: &mut usize) -> Result<u64> {
    let mut value = 0_u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes
            .get(*cursor)
            .ok_or_else(|| anyhow::anyhow!("truncated protobuf varint"))?;
        *cursor += 1;
        ensure!(shift != 63 || byte <= 1, "overflowing protobuf varint");
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    bail!("overflowing protobuf varint")
}

fn proto_fields(bytes: &[u8]) -> Result<Vec<ProtoField<'_>>> {
    let mut cursor = 0;
    let mut fields = Vec::new();
    while cursor < bytes.len() {
        ensure!(fields.len() < 8192, "too many protobuf fields");
        let key = varint(bytes, &mut cursor)?;
        let tag = u32::try_from(key >> 3)?;
        ensure!(tag != 0, "invalid protobuf field zero");
        let start;
        let length;
        match key & 7 {
            0 => {
                let number = varint(bytes, &mut cursor)?;
                fields.push(ProtoField {
                    tag,
                    bytes: None,
                    number: Some(number),
                });
                continue;
            }
            1 => {
                start = cursor;
                length = 8;
            }
            2 => {
                length = usize::try_from(varint(bytes, &mut cursor)?)?;
                start = cursor;
            }
            5 => {
                start = cursor;
                length = 4;
            }
            _ => bail!("unsupported protobuf wire type"),
        }
        cursor = start
            .checked_add(length)
            .ok_or_else(|| anyhow::anyhow!("protobuf length overflow"))?;
        ensure!(cursor <= bytes.len(), "truncated protobuf field");
        fields.push(ProtoField {
            tag,
            bytes: if key & 7 == 2 {
                Some(&bytes[start..cursor])
            } else {
                None
            },
            number: None,
        });
    }
    Ok(fields)
}

fn proto_bytes<'a>(fields: &[ProtoField<'a>], tag: u32) -> Option<&'a [u8]> {
    fields.iter().find(|f| f.tag == tag).and_then(|f| f.bytes)
}

/// Offline Douyin PushFrame/gzip/Response decoder. Live signing/ACK is not enabled.
pub fn decode_douyin(bytes: &[u8]) -> Result<Vec<DanmakuEvent>> {
    ensure!(
        bytes.len() <= MAX_WIRE_BYTES,
        "Douyin frame exceeds wire budget"
    );
    let outer = proto_fields(bytes)?;
    let Some(payload) = proto_bytes(&outer, 8) else {
        return Ok(Vec::new());
    };
    let mut budget = MAX_EXPANDED_BYTES;
    let expanded = if payload.starts_with(&[0x1f, 0x8b]) {
        expand(GzDecoder::new(payload), &mut budget)?
    } else {
        payload.to_vec()
    };
    let response = proto_fields(&expanded)?;
    let mut output = Vec::new();
    for raw in response
        .iter()
        .filter(|f| f.tag == 1)
        .filter_map(|f| f.bytes)
    {
        let message = proto_fields(raw)?;
        if proto_bytes(&message, 1) != Some(b"WebcastChatMessage".as_slice()) {
            continue;
        }
        let Some(payload) = proto_bytes(&message, 2) else {
            continue;
        };
        let chat = proto_fields(payload)?;
        let content = proto_bytes(&chat, 3)
            .map(std::str::from_utf8)
            .transpose()?
            .unwrap_or("");
        let user = proto_bytes(&chat, 2)
            .map(proto_fields)
            .transpose()?
            .unwrap_or_default();
        let nickname = proto_bytes(&user, 3)
            .map(std::str::from_utf8)
            .transpose()?
            .unwrap_or("");
        if !content.is_empty() {
            output.push(DanmakuEvent::Message(DanmakuMessage {
                image_url: None,
                id: String::new(),
                user: limit(nickname),
                text: limit(content),
                color: 0xffffff,
                mode: DanmakuMode::Scroll,
                font_size: 25,
                user_id: 0,
                user_level: 0,
                guard_level: 0,
                medal: None,
                image_width: 0,
                image_height: 0,
                image_large: false,
            }));
        }
        ensure!(
            output.len() <= MAX_EVENTS_PER_FRAME,
            "too many Douyin chat events"
        );
    }
    Ok(output)
}

/// Huya Tars is a separate explicit boundary, with no permissive false support.
pub fn decode_huya(bytes: &[u8]) -> Result<Vec<DanmakuEvent>> {
    ensure!(
        bytes.len() <= MAX_WIRE_BYTES,
        "Huya frame exceeds wire budget"
    );
    bail!("虎牙 Tars 弹幕协议尚未迁移；当前 Rust 版不能接收虎牙弹幕")
}

pub fn decode_frame(platform: Platform, bytes: &[u8]) -> Result<Vec<DanmakuEvent>> {
    match platform {
        Platform::Bili => decode_bili(bytes),
        Platform::Douyu => {
            let mut decoder = DouyuDecoder::default();
            let events = decoder.push(bytes)?.events;
            decoder.finish()?;
            Ok(events)
        }
        // Huya/Douyin live receivers live in dedicated modules; dispatch keeps one
        // public entry point for the overlay and tests.
        Platform::Douyin => crate::danmaku_douyin::decode(bytes),
        Platform::Huya => crate::danmaku_huya::decode(bytes),
    }
}

/// Start on a caller-owned worker thread. Cancellation is polled during receive
/// and backoff; bounded platform handshakes may finish before cancellation returns.
pub fn connect(target: &Target, sender: EventSender, cancellation: Cancellation) -> Result<()> {
    connect_inner(target, sender, cancellation, None)
}

/// Uses only the explicitly chosen credential vault; each request obtains its
/// cookie for its exact destination. The anonymous entry point remains usable.
pub fn connect_authenticated(
    target: &Target,
    sender: EventSender,
    cancellation: Cancellation,
    vault: &CookieVault,
) -> Result<()> {
    connect_with_cookie_source(target, sender, cancellation, Arc::new(vault.clone()))
}

/// Explicit request-scoped source, also usable by offline protocol fixtures.
pub fn connect_with_cookie_source(
    target: &Target,
    sender: EventSender,
    cancellation: Cancellation,
    source: Arc<dyn CookieSource>,
) -> Result<()> {
    connect_inner(target, sender, cancellation, Some(source))
}

fn connect_inner(
    target: &Target,
    sender: EventSender,
    cancellation: Cancellation,
    source: Option<Arc<dyn CookieSource>>,
) -> Result<()> {
    target.validate()?;
    if cancellation.is_cancelled() || sender.receiver_closed() {
        return Ok(());
    }
    // Huya and Douyin own their subscribe/heartbeat/reconnect lifecycle inside
    // their module; Bilibili and Douyu share the retry loop below.
    match target.platform {
        // Huya's public chat transport is anonymous. Do not expose credentials
        // merely because they were imported for the platform's other features.
        Platform::Huya => return crate::danmaku_huya::connect(target, sender, cancellation),
        Platform::Douyin => {
            // The platform-wide Douyin emoji dictionary is resolved in the
            // background exactly like B站's room dictionary: a slow, rejected or
            // unapproved request must never delay or break the WebSocket
            // handshake. A failed spawn is ignored for the same reason.
            let emoticon_source = source.clone();
            let emoticon_cancel = cancellation.clone();
            let emoticon_sender = sender.clone();
            let _ = thread::Builder::new()
                .name("douyin-emoticons".into())
                .spawn(move || {
                    if emoticon_cancel.is_cancelled() || emoticon_sender.receiver_closed() {
                        return;
                    }
                    if let Some(dictionary) = fetch_douyin_emoticons(emoticon_source.as_deref()) {
                        if !emoticon_cancel.is_cancelled() {
                            emoticon_sender.cache_emoticons(dictionary);
                        }
                    }
                });
            return crate::danmaku_douyin::connect_with_cookie_source(
                target,
                sender,
                cancellation,
                source,
            );
        }
        Platform::Douyu => {
            if !cancellation.is_cancelled() {
                sender.cache_emoticons(crate::danmaku_douyu_emoticons::dictionary());
            }
        }
        Platform::Bili => {}
    }
    let mut attempt = 0_u32;
    let mut node_offset = 0_usize;
    while !cancellation.is_cancelled() && !sender.receiver_closed() {
        let mut established = None;
        let result = match target.platform {
            Platform::Bili => bili_once(
                target,
                &sender,
                &cancellation,
                source.clone(),
                node_offset,
                &mut established,
            ),
            Platform::Douyu => douyu_once(target, &sender, &cancellation, &mut established),
            _ => unreachable!(),
        };
        if cancellation.is_cancelled() {
            return Ok(());
        }
        // Keep the concrete cause in the status event so users and the probe can
        // tell TLS/handshake failures from a clean server-side close.
        let status = match &result {
            Ok(()) => "弹幕连接已关闭，正在重试".to_string(),
            Err(error) => format!("弹幕连接中断或认证受阻，正在重试：{error:#}"),
        };
        if emit(&sender, DanmakuEvent::Status(status)) == Delivery::Closed {
            return Ok(());
        }
        node_offset = node_offset.wrapping_add(1);
        attempt = if established.is_some_and(|at: Instant| at.elapsed() >= Duration::from_secs(30))
        {
            1
        } else {
            attempt.saturating_add(1)
        };
        sender.wait_for_retry(&cancellation, Duration::from_secs(1_u64 << attempt.min(5)));
    }
    Ok(())
}

/// Sockets dial fixed platform endpoints. WSS transports additionally verify
/// their TLS hostname; Douyu's anonymous port-8601 protocol is plain TCP and
/// relies on the chosen DNS/proxy route instead. The local TUN fake-IP range
/// (198.18.0.0/15) is permitted for those fixed endpoints, never as a user URL.
pub(crate) fn is_allowed_danmaku_address(address: IpAddr) -> bool {
    if crate::relay::is_public(address) {
        return true;
    }
    match address {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            octets[0] == 198 && (octets[1] & 0xfe) == 18
        }
        IpAddr::V6(_) => false,
    }
}

pub(crate) fn tcp_connect(host: &str, port: u16, cancel: &Cancellation) -> Result<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut addresses =
        crate::network::resolve_addresses_cancellable(host, port, Duration::from_secs(3), || {
            cancel.is_cancelled()
        })?;
    // Try IPv4 first: proxy fake-IP v6 answers can burn the whole connect budget.
    addresses.sort_by_key(|address| !address.is_ipv4());
    addresses.retain(|address| is_allowed_danmaku_address(address.ip()));
    let count = addresses.len().min(8);
    for (index, address) in addresses.into_iter().take(count).enumerate() {
        if cancel.is_cancelled() {
            bail!("cancelled");
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let timeout = (remaining / (count - index) as u32).max(Duration::from_millis(1));
        if let Ok(stream) = TcpStream::connect_timeout(&address, timeout) {
            stream.set_nodelay(true)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;
            return Ok(stream);
        }
    }
    bail!("danmaku endpoint connection failed")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BiliNode<'a> {
    host: &'a str,
    port: u16,
}

impl BiliNode<'_> {
    fn websocket_url(self) -> String {
        if self.port == 443 {
            format!("wss://{}/sub", self.host)
        } else {
            format!("wss://{}:{}/sub", self.host, self.port)
        }
    }

    fn request(
        self,
        source: Option<&dyn CookieSource>,
    ) -> Result<tungstenite::handshake::client::Request> {
        let url = self.websocket_url();
        let mut request = url.as_str().into_client_request()?;
        request
            .headers_mut()
            .insert("Origin", "https://live.bilibili.com".parse()?);
        // Keep stored cookies on the existing standard HTTPS origin. On
        // another TCP port the approved WSS node receives only protocol auth.
        if self.port == 443
            && let Some(cookie) = session::scoped_cookie(source, Platform::Bili, &url)?
        {
            request.headers_mut().insert(
                "Cookie",
                cookie
                    .parse()
                    .map_err(|_| anyhow::anyhow!("B站 WebSocket 凭据格式无效"))?,
            );
        }
        Ok(request)
    }
}

fn bili_nodes(info: &Value) -> Vec<BiliNode<'_>> {
    let mut nodes = Vec::new();
    for entry in info["host_list"].as_array().into_iter().flatten().take(16) {
        let Some(host) = entry["host"].as_str() else {
            continue;
        };
        let port = match entry.get("wss_port") {
            None => Some(443),
            Some(value) => value
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .or_else(|| value.as_str().and_then(|port| port.parse().ok())),
        };
        if let Some(port) = port
            && host.len() <= 253
            && host.ends_with(".bilibili.com")
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            && (port == 443 || (port != 0 && host.ends_with(".chat.bilibili.com")))
        {
            let node = BiliNode { host, port };
            if !nodes.contains(&node) {
                nodes.push(node);
            }
        }
    }
    if nodes.is_empty() {
        nodes.push(BiliNode {
            host: "broadcastlv.chat.bilibili.com",
            port: 443,
        });
    }
    nodes
}

fn ws_timeout(socket: &mut WebSocket<MaybeTlsStream<TcpStream>>, timeout: Duration) -> Result<()> {
    let tcp = match socket.get_mut() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::NativeTls(s) => s.get_mut(),
        _ => bail!("unsupported TLS stream"),
    };
    tcp.set_read_timeout(Some(timeout))?;
    Ok(())
}

fn bili_once(
    target: &Target,
    sender: &EventSender,
    cancel: &Cancellation,
    source: Option<Arc<dyn CookieSource>>,
    node_offset: usize,
    established: &mut Option<Instant>,
) -> Result<()> {
    let (buvid, uid, info, active_source) = if let Some(source) = source {
        let header = session::scoped_cookie(
            Some(source.as_ref()),
            Platform::Bili,
            session::BILI_DANMAKU_INFO_URL,
        )?;
        let buvid = match session::cookie_named(header.as_deref(), "buvid3") {
            Some(value) => value,
            None => crate::platforms::with_cookie_source(
                Platform::Bili,
                source.clone(),
                crate::platforms::bili_anonymous_identity,
            )?,
        };
        let merged: Arc<dyn CookieSource> =
            Arc::new(session::BiliCookieSource::new(source, buvid.clone())?);
        let uid = if session::cookie_named(header.as_deref(), "SESSDATA").is_some() {
            crate::platforms::with_cookie_source(Platform::Bili, merged.clone(), || {
                let verified_uid = crate::platforms::bili_login_uid()?.ok_or_else(|| {
                    anyhow::anyhow!(
                        "B站已导入的登录凭据无法核验；请重新导入包含 API 域作用域的有效凭据"
                    )
                })?;
                session::bili_uid_for_auth(header.as_deref(), Some(verified_uid))
            })?
        } else {
            session::bili_uid_for_auth(header.as_deref(), None)?
        };
        let info = crate::platforms::with_cookie_source(Platform::Bili, merged.clone(), || {
            crate::platforms::bili_danmaku_info(&target.room, None)
        })?;
        (buvid, uid, info, Some(merged))
    } else {
        let buvid = crate::platforms::bili_anonymous_identity()?;
        let cookie = format!("buvid3={buvid}");
        let info = crate::platforms::bili_danmaku_info(&target.room, Some(&cookie))?;
        (buvid, 0, info, None)
    };
    if cancel.is_cancelled() {
        return Ok(());
    }
    let room = info["real_room_id"]
        .as_str()
        .unwrap_or(&target.room)
        .parse::<u64>()?;
    sender.0.bili_room.store(room, Ordering::Release);
    let token = info["token"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing Bilibili danmaku token"))?;
    let nodes = bili_nodes(&info);
    let node = nodes[node_offset % nodes.len()];
    let stream = tcp_connect(node.host, node.port, cancel)?;
    if cancel.is_cancelled() || sender.receiver_closed() {
        return Ok(());
    }
    let request = node.request(active_source.as_deref())?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_WIRE_BYTES))
        .max_frame_size(Some(MAX_WIRE_BYTES));
    let (mut socket, _) = tungstenite::client_tls_with_config(request, stream, Some(config), None)
        .map_err(|_| anyhow::anyhow!("Bilibili WebSocket handshake failed"))?;
    ws_timeout(&mut socket, Duration::from_millis(500))?;
    if cancel.is_cancelled() || sender.receiver_closed() {
        return Ok(());
    }
    let auth = serde_json::to_vec(
        &serde_json::json!({"uid":uid,"roomid":room,"protover":2,"platform":"web","type":2,"buvid":buvid,"key":token}),
    )?;
    // Emoticon dictionaries are resolved in the background: a slow or rejected
    // room-emoticon request must never delay or break the danmaku handshake.
    let emoticon_source = active_source.clone();
    let emoticon_cancel = cancel.clone();
    let emoticon_sender = sender.clone();
    let request = sender.begin_emoticon_request();
    let _ = thread::Builder::new()
        .name("bili-emoticons".into())
        .spawn(move || {
            if emoticon_cancel.is_cancelled() || emoticon_sender.receiver_closed() {
                return;
            }
            if let Some(dictionary) = fetch_bili_emoticons(emoticon_source.as_deref(), room) {
                if !emoticon_cancel.is_cancelled() {
                    emoticon_sender.publish_emoticons(request, dictionary);
                }
            }
        });
    socket.send(Message::Binary(bili_packet(7, 1, &auth)?.into()))?;
    socket.send(Message::Binary(
        bili_packet(2, 1, b"[object Object]")?.into(),
    ))?;
    let mut last_heartbeat = Instant::now();
    let auth_deadline = last_heartbeat + Duration::from_secs(10);
    let mut last_ack = last_heartbeat;
    while !cancel.is_cancelled() && !sender.receiver_closed() {
        if established.is_none() && Instant::now() >= auth_deadline {
            bail!("B站弹幕认证回执超时");
        }
        if last_ack.elapsed() >= Duration::from_secs(70) {
            bail!("B站弹幕连续缺少心跳回执");
        }
        if last_heartbeat.elapsed() >= Duration::from_secs(30) {
            socket.send(Message::Binary(
                bili_packet(2, 1, b"[object Object]")?.into(),
            ))?;
            last_heartbeat = Instant::now();
        }
        match socket.read() {
            Ok(Message::Binary(bytes)) => {
                let batch = decode_bili_frame(&bytes)?;
                if batch.authenticated {
                    established.get_or_insert_with(Instant::now);
                }
                if batch.heartbeat_ack {
                    last_ack = Instant::now();
                }
                for event in batch.events {
                    if emit(sender, event) == Delivery::Closed {
                        return Ok(());
                    }
                }
            }
            Ok(Message::Close(_)) => return Ok(()),
            Ok(Message::Ping(_)) => {
                socket.flush()?;
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => bail!("Bilibili WebSocket closed"),
        }
    }
    let _ = socket.close(None);
    Ok(())
}

/// Detailed GetEmoticons request used by the real acceptance test. Every step
/// keeps its own error context (URL approval, DNS/client, cookie assembly, HTTP
/// status, platform JSON code, parse result) so a failure is diagnosable without
/// exposing cookie values. Only "has a cookie" is reported as a boolean.
fn fetch_bili_emoticons_result(
    source: Option<&dyn CookieSource>,
    room: u64,
) -> Result<rich::EmoticonDictionary> {
    let address = format!(
        "https://api.live.bilibili.com/xlive/web-ucenter/v2/emoticon/GetEmoticons?platform=pc&room_id={room}"
    );
    let approved = crate::network::approved_url(&address, &["api.live.bilibili.com"], &[])
        .context("表情接口地址未通过白名单")?;
    let client = crate::network::client(
        &approved,
        &["api.live.bilibili.com"],
        &[],
        Duration::from_secs(6),
    )
    .context("表情接口客户端/DNS 初始化失败")?;
    let cookie = session::scoped_cookie(source, Platform::Bili, address.as_str())
        .context("表情接口 Cookie 组装失败")?;
    let has_cookie = cookie.as_ref().is_some_and(|value| !value.is_empty());
    let mut request = client
        .get(approved.clone())
        .header("User-Agent", "LiveHubRust/0.2 (+local desktop client)")
        .header("Referer", "https://live.bilibili.com/");
    if let Some(cookie) = cookie {
        request = request.header("Cookie", cookie);
    }
    let response = request.send().map_err(|error| {
        anyhow::anyhow!("表情接口请求失败（已带B站 cookie={has_cookie}）: {error}")
    })?;
    let status = response.status();
    ensure!(
        status.is_success(),
        "表情接口 HTTP {status}（已带B站 cookie={has_cookie}）"
    );
    if response
        .content_length()
        .is_some_and(|length| length > rich::MAX_EMOTICON_JSON_BYTES as u64)
    {
        bail!("表情接口响应超过大小上限");
    }
    let mut bytes = Vec::new();
    response
        .take(rich::MAX_EMOTICON_JSON_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("读取表情接口响应失败")?;
    ensure!(
        bytes.len() <= rich::MAX_EMOTICON_JSON_BYTES,
        "表情接口响应超过大小上限"
    );
    let text = std::str::from_utf8(&bytes).context("表情接口响应不是 UTF-8")?;
    let value: serde_json::Value = serde_json::from_str(text).context("表情接口响应不是 JSON")?;
    if let Some(code) = value["code"].as_i64() {
        ensure!(
            code == 0,
            "表情接口返回 code={code} message={}（room_id={room}，已带B站 cookie={has_cookie}）",
            value["message"].as_str().unwrap_or("")
        );
    }
    let dictionary = rich::parse_bili_emoticons(text).context("表情字典解析失败")?;
    ensure!(
        !dictionary.is_empty(),
        "表情接口返回空字典（room_id={room}）"
    );
    Ok(dictionary)
}

/// Best-effort fetch of the current room's bracketed emoticon dictionary
/// (B站 GetEmoticons). The real room id is required; the display id returns an
/// error, so the caller passes the resolved room. Failures are silent by design
/// and only cost the literal-code images, never the danmaku stream.
fn fetch_bili_emoticons(
    source: Option<&dyn CookieSource>,
    room: u64,
) -> Option<rich::EmoticonDictionary> {
    fetch_bili_emoticons_result(source, room).ok()
}

/// Resolves the display room id to the real room id with the given credential
/// source. Returns the display id as a fallback and a note describing which id
/// was used, so the acceptance test can print what actually happened.
fn resolve_bili_real_room(
    source: Option<std::sync::Arc<dyn CookieSource>>,
    room: u64,
) -> (u64, String) {
    let display = room.to_string();
    let info = match source {
        Some(source) => crate::platforms::with_cookie_source(
            Platform::Bili,
            std::sync::Arc::new(CookieSourceArc(source)),
            || crate::platforms::bili_danmaku_info(&display, None),
        ),
        None => crate::platforms::bili_anonymous_identity().and_then(|buvid| {
            crate::platforms::bili_danmaku_info(&display, Some(&format!("buvid3={buvid}")))
        }),
    };
    match info {
        Ok(info) => match info["real_room_id"]
            .as_str()
            .and_then(|value| value.parse::<u64>().ok())
        {
            Some(real) => (
                real,
                format!("弹幕信息解析真实房间号成功（展示号 {room} → 真实 {real}）"),
            ),
            None => (room, "弹幕信息缺少 real_room_id，回退展示号".to_owned()),
        },
        Err(error) => (room, format!("解析真实房间号失败，回退展示号：{error:#}")),
    }
}

/// Adapter so the owned request-scoped source can be handed to the platform
/// helper, which expects its own Arc value.
struct CookieSourceArc(std::sync::Arc<dyn CookieSource>);
impl CookieSource for CookieSourceArc {
    fn header_for_url(&self, platform: Platform, address: &str) -> Result<Option<String>> {
        self.0.header_for_url(platform, address)
    }
}

/// Authenticated room-emoticon fetch with full diagnostics for the real
/// acceptance test (the API answers -101 without a login cookie).
pub fn fetch_bili_emoticons_authenticated_result(
    source: std::sync::Arc<dyn CookieSource>,
    room: u64,
) -> Result<rich::EmoticonDictionary> {
    let (real, note) = resolve_bili_real_room(Some(source.clone()), room);
    let dictionary = fetch_bili_emoticons_result(Some(source.as_ref()), real)
        .with_context(|| format!("GetEmoticons 失败；{note}"))?;
    Ok(dictionary)
}

pub fn fetch_bili_emoticons_authenticated(
    source: std::sync::Arc<dyn CookieSource>,
    room: u64,
) -> Option<rich::EmoticonDictionary> {
    fetch_bili_emoticons_authenticated_result(source, room).ok()
}

/// Anonymous room-emoticon fetch with diagnostics (normally unavailable because
/// the platform requires a login: code -101).
pub fn fetch_bili_emoticons_anonymous_result(room: u64) -> Result<rich::EmoticonDictionary> {
    let (real, note) = resolve_bili_real_room(None, room);
    fetch_bili_emoticons_result(None, real).with_context(|| format!("GetEmoticons 失败；{note}"))
}

pub fn fetch_bili_emoticons_anonymous(room: u64) -> Option<rich::EmoticonDictionary> {
    fetch_bili_emoticons_anonymous_result(room).ok()
}

/// Detailed Douyin `emoji/list` fetch. The dedicated platform module owns the
/// approved request and bounded parsing; the dictionary is platform-wide, so
/// no room id is involved.
pub fn fetch_douyin_emoticons_result(
    source: Option<&dyn CookieSource>,
) -> Result<rich::EmoticonDictionary> {
    crate::danmaku_douyin::fetch_emoticons_result(source)
}

/// Best-effort Douyin dictionary: failures are silent by design and only cost
/// the literal bracketed codes, never the danmaku stream.
pub fn fetch_douyin_emoticons(
    source: Option<&dyn CookieSource>,
) -> Option<rich::EmoticonDictionary> {
    fetch_douyin_emoticons_result(source).ok()
}

/// Anonymous variant used by the opt-in live acceptance test; the default
/// offline suite never contacts the platform.
pub fn fetch_douyin_emoticons_anonymous_result() -> Result<rich::EmoticonDictionary> {
    fetch_douyin_emoticons_result(None)
}

pub fn fetch_douyin_emoticons_anonymous() -> Option<rich::EmoticonDictionary> {
    fetch_douyin_emoticons_anonymous_result().ok()
}

fn douyu_subscriptions(room: &str) -> Result<[Vec<u8>; 2]> {
    let login = encode_stt(&[("type", "loginreq"), ("roomid", room)]);
    let group = encode_stt(&[("type", "joingroup"), ("gid", "-9999"), ("rid", room)]);
    Ok([douyu_packet(&login, false)?, douyu_packet(&group, false)?])
}

fn douyu_once(
    target: &Target,
    sender: &EventSender,
    cancel: &Cancellation,
    established: &mut Option<Instant>,
) -> Result<()> {
    let room = crate::platforms::douyu_room_id(&target.room)?;
    if cancel.is_cancelled() || sender.receiver_closed() {
        return Ok(());
    }
    let mut stream = tcp_connect("danmuproxy.douyu.com", 8601, cancel)?;
    if cancel.is_cancelled() || sender.receiver_closed() {
        return Ok(());
    }
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    for frame in douyu_subscriptions(&room)? {
        stream.write_all(&frame)?;
    }
    let mut decoder = DouyuDecoder::default();
    let mut buffer = [0; 8192];
    let heartbeat = douyu_packet("type@=mrkl/", false)?;
    let mut last_heartbeat = Instant::now();
    let auth_deadline = last_heartbeat + Duration::from_secs(12);
    let mut last_activity = last_heartbeat;
    while !cancel.is_cancelled() && !sender.receiver_closed() {
        if established.is_none() && Instant::now() >= auth_deadline {
            bail!("斗鱼弹幕登录回执超时");
        }
        if last_activity.elapsed() >= Duration::from_secs(95) {
            bail!("斗鱼弹幕长时间没有有效的协议回应");
        }
        if last_heartbeat.elapsed() >= Duration::from_secs(40) {
            stream.write_all(&heartbeat)?;
            last_heartbeat = Instant::now();
        }
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                let batch = decoder.push(&buffer[..count])?;
                if batch.authenticated {
                    established.get_or_insert_with(Instant::now);
                }
                if batch.protocol_activity {
                    last_activity = Instant::now();
                }
                if batch.ping_requested {
                    stream.write_all(&heartbeat)?;
                }
                for event in batch.events {
                    if emit(sender, event) == Delivery::Closed {
                        return Ok(());
                    }
                }
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => bail!("Douyu TCP closed"),
        }
    }
    Ok(())
}

/// One flying danmaku as the scheduler knows it: geometry in scheduler points.
/// Painted independently of the window: the overlay only converts positions into
/// egui points, so this type stays unit-testable and offline.
#[derive(Debug, Clone)]
pub struct FlyingDanmaku {
    pub message: DanmakuMessage,
    pub lane: usize,
    pub y: f32,
    /// Painted height; a large image emoticon may occupy several text rows.
    pub height: f32,
    pub width: f32,
    /// Per-message glyph scale (crowded-screen shrink / merged growth); 1.0 is
    /// the configured size.
    pub scale: f32,
    pub start: f64,
    /// Horizontal speed in points per second (always positive; the direction
    /// comes from the message mode). Fixed messages keep 0.
    pub speed: f32,
    pub viewport_width: f32,
    /// Duration of one full crossing at the speed this item was placed with.
    pub duration: f64,
}

impl FlyingDanmaku {
    pub fn x(&self, now: f64) -> f32 {
        let elapsed = (now - self.start).max(0.0) as f32;
        match self.message.mode {
            DanmakuMode::Scroll => self.viewport_width - elapsed * self.speed,
            DanmakuMode::Reverse => elapsed * self.speed - self.width,
            DanmakuMode::Top | DanmakuMode::Bottom => (self.viewport_width - self.width) / 2.0,
        }
    }

    /// Whether the flight is still visible; fixed messages expire on time.
    pub fn visible(&self, now: f64) -> bool {
        match self.message.mode {
            DanmakuMode::Scroll => self.x(now) + self.width > 0.0,
            DanmakuMode::Reverse => self.x(now) < self.viewport_width,
            DanmakuMode::Top | DanmakuMode::Bottom => now - self.start < FIXED_LIFETIME_SECS,
        }
    }

    /// Fraction of the flight already completed (0 = just entering the right
    /// edge, 1 = fully gone). The legacy renderer preserves this fraction when
    /// the picture is resized, so running messages keep their pace instead of
    /// jumping back to the entrance.
    pub fn progress(&self, now: f64) -> f32 {
        if !now.is_finite() || !self.start.is_finite() {
            return 0.0;
        }
        let elapsed = (now - self.start).max(0.0);
        let duration = match self.message.mode {
            DanmakuMode::Scroll | DanmakuMode::Reverse => self.duration.max(0.01),
            DanmakuMode::Top | DanmakuMode::Bottom => FIXED_LIFETIME_SECS,
        };
        (elapsed / duration).clamp(0.0, 1.0) as f32
    }
}

/// Track height for one row, measured the way the legacy renderer measured it:
/// the real text box (glyph height plus stroke padding) wins over the colour
/// emoji box. The line-gap percentage is applied on top of the rounded value.
pub fn track_height_points(font_size: f32, line_gap_percent: u16) -> f32 {
    let font = if font_size.is_finite() {
        font_size.clamp(6.0, 128.0)
    } else {
        25.0
    };
    let text_box = font * 1.33 + 6.0;
    let emoji_box = font * 1.18 + 6.0;
    let base = text_box.max(emoji_box).ceil();
    base * (f32::from(line_gap_percent.clamp(60, 250)) / 100.0)
}

/// Cross-screen duration for one speed percentage. The legacy renderer crosses
/// the screen in a fixed duration (8 s at 100%, clamped to at least 2 s); a
/// fixed pixel speed makes long messages feel sluggish.
pub fn crossing_duration_secs(speed_percent: u16) -> f64 {
    let percent = f64::from(speed_percent.clamp(25, 400)) / 100.0;
    (8.0 / percent).clamp(2.0, 32.0)
}

pub struct LaneScheduler {
    width: f32,
    height: f32,
    font_size: f32,
    base_line_height: f32,
    line_height: f32,
    line_gap_percent: u16,
    duration: f64,
    /// Horizontal clearance kept between two messages whose paths overlap.
    gap: f32,
    active: Vec<FlyingDanmaku>,
    max_active: usize,
    reserved_bands: Vec<(f32, f32)>,
    /// Bands only fixed messages avoid (legacy paid-message reserved band).
    fixed_reserved_bands: Vec<(f32, f32)>,
    /// Real paid-message card rectangle (y0, y1, x0, x1 in scheduler points).
    /// Fixed messages avoid it only when their centred row actually crosses it,
    /// matching the legacy HitsSc path check instead of blocking whole lanes.
    fixed_obstacle: Option<(f32, f32, f32, f32)>,
    top_zone_percent: u8,
    bottom_zone_percent: u8,
    max_fixed_per_mode: u8,
}

impl LaneScheduler {
    /// Constructs a scheduler where one message crosses the viewport in
    /// duration_secs seconds. The overlay derives the duration from the speed
    /// percentage; tests can pass 8.0 for the legacy standard.
    pub fn new(width: f32, height: f32, font_size: f32, duration_secs: f32) -> Self {
        let font_size = if font_size.is_finite() {
            font_size.clamp(6.0, 128.0)
        } else {
            25.0
        };
        let base_line_height = track_height_points(font_size, 100);
        Self {
            width: width.max(1.0),
            height: height.max(1.0),
            font_size,
            base_line_height,
            line_height: base_line_height,
            line_gap_percent: 100,
            duration: if duration_secs.is_finite() {
                f64::from(duration_secs).clamp(2.0, 32.0)
            } else {
                8.0
            },
            gap: 14.0,
            active: Vec::new(),
            max_active: 300,
            reserved_bands: Vec::new(),
            fixed_reserved_bands: Vec::new(),
            fixed_obstacle: None,
            top_zone_percent: 40,
            bottom_zone_percent: 40,
            max_fixed_per_mode: 6,
        }
    }

    /// Updates the glyph size used for row metrics (font-size changes re-lay the
    /// layer through take_active + push_measured_progress).
    pub fn set_font(&mut self, font_size: f32) {
        if !font_size.is_finite() {
            return;
        }
        self.font_size = font_size.clamp(6.0, 128.0);
        self.base_line_height = track_height_points(self.font_size, 100);
        self.line_height = self.base_line_height * f32::from(self.line_gap_percent) / 100.0;
    }

    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    /// Sets the cross-screen duration (from the speed percentage).
    pub fn set_duration(&mut self, duration_secs: f32) {
        if duration_secs.is_finite() {
            self.duration = f64::from(duration_secs).clamp(2.0, 32.0);
        }
    }

    pub fn duration(&self) -> f64 {
        self.duration
    }

    /// Updates the viewport geometry without touching the running messages.
    /// Needed when only the glyph size changed (the caller then re-measures and
    /// re-places through take_active/push_measured_progress): without this the
    /// scheduler would keep its construction-time width (640) and every new
    /// message would enter from the middle of a wider window instead of its
    /// right edge.
    pub fn set_viewport(&mut self, width: f32, height: f32) {
        if width.is_finite() && width > 0.0 {
            self.width = width.max(1.0);
        }
        if height.is_finite() && height > 0.0 {
            self.height = height.max(1.0);
        }
    }

    pub fn viewport(&self) -> (f32, f32) {
        (self.width, self.height)
    }

    /// Clearance between two overlapping flights, in points.
    pub fn set_gap(&mut self, gap: f32) {
        if gap.is_finite() {
            self.gap = gap.clamp(0.0, 64.0);
        }
    }

    /// Independent fixed-message zones and per-mode limits, mirroring the
    /// legacy TopFixedZonePercent / BottomFixedZonePercent / MaxFixedPerMode.
    /// A zero per-mode limit means unlimited.
    pub fn set_fixed_layout(
        &mut self,
        top_zone_percent: u8,
        bottom_zone_percent: u8,
        max_fixed_per_mode: u8,
    ) {
        self.top_zone_percent = top_zone_percent.clamp(10, 100);
        self.bottom_zone_percent = bottom_zone_percent.clamp(10, 100);
        self.max_fixed_per_mode = max_fixed_per_mode.min(60);
    }

    /// Line spacing percentage around the base line height (60-250). The caller
    /// re-lays the active items (the legacy renderer also re-places them).
    pub fn set_line_gap_percent(&mut self, percent: u16) {
        self.line_gap_percent = percent.clamp(60, 250);
        self.line_height = self.base_line_height * f32::from(self.line_gap_percent) / 100.0;
    }

    /// Bands (top, bottom in scheduler points) that no danmaku lane may use.
    pub fn set_reserved_bands(&mut self, mut bands: Vec<(f32, f32)>) {
        bands.retain(|(top, bottom)| top.is_finite() && bottom.is_finite() && bottom > top);
        bands.sort_by(|left, right| left.0.total_cmp(&right.0));
        if bands != self.reserved_bands {
            self.reserved_bands = bands;
        }
    }

    pub fn reserved_bands(&self) -> &[(f32, f32)] {
        &self.reserved_bands
    }

    /// Sets/clears the paid-message card rectangle that fixed messages avoid
    /// when their centred row crosses it. None when no SC card is painted.
    pub fn set_fixed_obstacle(&mut self, obstacle: Option<(f32, f32, f32, f32)>) {
        self.fixed_obstacle = obstacle.filter(|(y0, y1, x0, x1)| {
            y0.is_finite()
                && y1.is_finite()
                && x0.is_finite()
                && x1.is_finite()
                && y1 > y0
                && x1 > x0
        });
    }

    /// Bands only fixed messages avoid (paid-message card area).
    pub fn set_fixed_reserved_bands(&mut self, mut bands: Vec<(f32, f32)>) {
        bands.retain(|(top, bottom)| top.is_finite() && bottom.is_finite() && bottom > top);
        bands.sort_by(|left, right| left.0.total_cmp(&right.0));
        if bands != self.fixed_reserved_bands {
            self.fixed_reserved_bands = bands;
        }
    }

    fn lane_y_span(&self, lane: usize, rows: usize, mode: DanmakuMode) -> f32 {
        if mode == DanmakuMode::Bottom {
            self.height - (lane + rows) as f32 * self.line_height
        } else {
            lane as f32 * self.line_height
        }
    }

    fn lane_reserved_span(&self, top: f32, height: f32) -> bool {
        let bottom = top + height;
        self.reserved_bands
            .iter()
            .any(|(band_top, band_bottom)| top < *band_bottom && bottom > *band_top)
    }

    fn fixed_lane_reserved_span(&self, top: f32, height: f32) -> bool {
        let bottom = top + height;
        self.fixed_reserved_bands
            .iter()
            .any(|(band_top, band_bottom)| top < *band_bottom && bottom > *band_top)
    }

    fn zone_lanes(&self, mode: DanmakuMode) -> usize {
        let full = (self.height / self.line_height).floor().max(1.0) as usize;
        let percent = match mode {
            DanmakuMode::Top => self.top_zone_percent,
            DanmakuMode::Bottom => self.bottom_zone_percent,
            DanmakuMode::Scroll | DanmakuMode::Reverse => 100,
        };
        let zone = ((self.height * f32::from(percent) / 100.0) / self.line_height)
            .floor()
            .max(1.0) as usize;
        zone.min(full).max(1)
    }

    /// Number of one-row tracks that fit the current area (legacy trackCount).
    pub fn track_count(&self) -> usize {
        (self.height / self.line_height).floor().max(1.0) as usize
    }

    fn fixed_count(&self, mode: DanmakuMode) -> usize {
        self.active
            .iter()
            .filter(|item| item.message.mode == mode)
            .count()
    }

    fn fixed_limit_reached(&self, mode: DanmakuMode) -> bool {
        if !matches!(mode, DanmakuMode::Top | DanmakuMode::Bottom) {
            return false;
        }
        self.max_fixed_per_mode > 0
            && self.fixed_count(mode) >= usize::from(self.max_fixed_per_mode)
    }

    pub fn line_height(&self) -> f32 {
        self.line_height
    }

    pub fn active(&self) -> &[FlyingDanmaku] {
        &self.active
    }

    #[cfg(feature = "gui")]
    pub(crate) fn retain_messages(&mut self, keep: impl Fn(&DanmakuMessage) -> bool) {
        self.active.retain(|item| keep(&item.message));
    }

    /// Removes and returns every active item so the caller can re-measure and
    /// re-place them at a new font size (legacy ApplyConfig + Resize path).
    pub fn take_active(&mut self) -> Vec<FlyingDanmaku> {
        std::mem::take(&mut self.active)
    }

    pub fn set_capacity(&mut self, capacity: usize) {
        self.max_active = capacity.clamp(1, 500);
        if self.active.len() > self.max_active {
            let keep = self.max_active;
            self.active.truncate(keep);
        }
    }

    pub fn advance(&mut self, now: f64) {
        self.active.retain(|item| item.visible(now));
    }

    fn speed_for(&self, width: f32) -> f32 {
        let width = if width.is_finite() {
            width.max(1.0)
        } else {
            1.0
        };
        ((self.width + width) / self.duration.max(0.01) as f32).clamp(1.0, 20_000.0)
    }

    fn remaining(&self, item: &FlyingDanmaku, now: f64) -> f32 {
        match item.message.mode {
            DanmakuMode::Scroll => ((item.x(now) + item.width) / item.speed.max(1.0)).max(0.0),
            DanmakuMode::Reverse => ((self.width - item.x(now)) / item.speed.max(1.0)).max(0.0),
            DanmakuMode::Top | DanmakuMode::Bottom => {
                ((item.start + FIXED_LIFETIME_SECS - now).max(0.0)) as f32
            }
        }
    }

    fn signed_velocity(item: &FlyingDanmaku) -> f32 {
        match item.message.mode {
            DanmakuMode::Scroll => -item.speed,
            DanmakuMode::Reverse => item.speed,
            DanmakuMode::Top | DanmakuMode::Bottom => 0.0,
        }
    }

    /// Full-flight path intersection (legacy PathsOverlap): two messages may
    /// share a track only if their positions stay clear of each other for as
    /// long as both are on screen.
    fn paths_overlap(
        &self,
        candidate: &FlyingDanmaku,
        other: &FlyingDanmaku,
        seconds: f32,
        now: f64,
    ) -> bool {
        // Sample both flights at the current instant: comparing their entry
        // positions would make every newly placed message look clear of the
        // message already on that lane.
        let start = candidate.x(now) - other.x(now);
        // Separation changes by (candidate velocity - other velocity), matching
        // the legacy PathsOverlap where X -= Speed*dt for leftward motion.
        let relative = Self::signed_velocity(candidate) - Self::signed_velocity(other);
        let end = start + relative * seconds.max(0.0);
        let gap = self.gap;
        !(start.min(end) >= other.width + gap || start.max(end) + candidate.width + gap <= 0.0)
    }

    fn can_place(&self, candidate: &FlyingDanmaku, y: f32, now: f64) -> bool {
        if y < -0.5 || y + candidate.height > self.height + 0.5 {
            return false;
        }
        let fixed = matches!(
            candidate.message.mode,
            DanmakuMode::Top | DanmakuMode::Bottom
        );
        if fixed {
            // Legacy CanPlace: a fixed message wider than the picture is
            // refused (the caller converts it to a scrolling one instead).
            if candidate.width > self.width {
                return false;
            }
            if candidate.message.mode == DanmakuMode::Top
                && y + candidate.height > self.height * f32::from(self.top_zone_percent) / 100.0
            {
                return false;
            }
            if candidate.message.mode == DanmakuMode::Bottom
                && y < self.height * (1.0 - f32::from(self.bottom_zone_percent) / 100.0)
            {
                return false;
            }
            if self.max_fixed_per_mode > 0
                && self.fixed_count(candidate.message.mode) >= usize::from(self.max_fixed_per_mode)
            {
                return false;
            }
            if self.lane_reserved_span(y, candidate.height) {
                return false;
            }
            // Legacy HitsSc: a fixed (centred) message avoids the paid cards only
            // when its own row rectangle intersects them. Blocking the whole
            // vertical band rejected every centred top/bottom message whenever a
            // card stack was on screen.
            if let Some((top, bottom, left, right)) = self.fixed_obstacle {
                if y < bottom && y + candidate.height > top {
                    let x0 = (self.width - candidate.width) / 2.0;
                    let x1 = x0 + candidate.width;
                    if x0 < right && x1 > left {
                        return false;
                    }
                }
            }
        } else if self.lane_reserved_span(y, candidate.height) {
            return false;
        }
        let life = self.remaining(candidate, now);
        for other in &self.active {
            if y >= other.y + other.height || y + candidate.height <= other.y {
                continue;
            }
            let other_life = self.remaining(other, now);
            let seconds = life.min(other_life).max(0.0);
            if self.paths_overlap(candidate, other, seconds, now) {
                return false;
            }
        }
        true
    }

    /// Re-fits every active message into the new viewport without discarding it
    /// and without resetting its flight: the legacy renderer keeps the completed
    /// fraction of each flight, recomputes the speed for the new width and tries
    /// to keep each message on its previous track.
    pub fn refit(&mut self, width: f32, height: f32, now: f64) {
        let previous = std::mem::take(&mut self.active);
        self.width = if width.is_finite() {
            width.max(1.0)
        } else {
            1.0
        };
        self.height = if height.is_finite() {
            height.max(1.0)
        } else {
            1.0
        };
        for item in previous {
            let fixed = matches!(item.message.mode, DanmakuMode::Top | DanmakuMode::Bottom);
            let rows = ((item.height / self.line_height).round() as usize).clamp(1, 8);
            let progress = item.progress(now);
            let start = if fixed {
                item.start
            } else {
                now - f64::from(progress) * self.duration
            };
            let _ = self.place_at(
                item.message,
                item.width,
                rows,
                item.scale,
                start,
                now,
                Some(item.lane),
            );
        }
    }

    fn truncate_message(message: &mut DanmakuMessage) {
        message.text = limit(&message.text);
        message.user = limit(&message.user);
    }

    pub fn push(&mut self, message: DanmakuMessage, now: f64) -> Option<FlyingDanmaku> {
        let approximate = message
            .text
            .chars()
            .map(|c| if c.is_ascii() { 0.6 } else { 1.0 })
            .sum::<f32>()
            * self.line_height
            / 1.35
            + 8.0;
        self.push_measured(message, approximate, now)
    }

    pub fn push_measured(
        &mut self,
        message: DanmakuMessage,
        measured_width: f32,
        now: f64,
    ) -> Option<FlyingDanmaku> {
        self.push_measured_rows(message, measured_width, 1, now)
    }

    /// Places one message that needs rows stacked text rows. A large image
    /// emoticon asks for more than one row so neighbouring lanes stay clear.
    pub fn push_measured_rows(
        &mut self,
        message: DanmakuMessage,
        measured_width: f32,
        rows: usize,
        now: f64,
    ) -> Option<FlyingDanmaku> {
        self.place_at(message, measured_width, rows, 1.0, now, now, None)
    }

    /// Places one message with an explicit flight start time.
    pub fn push_measured_at(
        &mut self,
        message: DanmakuMessage,
        measured_width: f32,
        rows: usize,
        start: f64,
        now: f64,
    ) -> Option<FlyingDanmaku> {
        self.place_at(message, measured_width, rows, 1.0, start, now, None)
    }

    /// Places one message with an explicit per-message glyph scale.
    pub fn push_measured_scaled(
        &mut self,
        message: DanmakuMessage,
        measured_width: f32,
        rows: usize,
        scale: f32,
        now: f64,
    ) -> Option<FlyingDanmaku> {
        self.place_at(message, measured_width, rows, scale, now, now, None)
    }

    /// Re-places one already-running message at a completed-flight fraction.
    /// Used when the font size or DPI changes: the message keeps its progress
    /// and keeps its previous track whenever that track still fits.
    pub fn push_measured_progress(
        &mut self,
        message: DanmakuMessage,
        measured_width: f32,
        rows: usize,
        scale: f32,
        progress: f32,
        preferred_lane: Option<usize>,
        now: f64,
    ) -> Option<FlyingDanmaku> {
        let fixed = matches!(message.mode, DanmakuMode::Top | DanmakuMode::Bottom);
        let duration = if fixed {
            FIXED_LIFETIME_SECS
        } else {
            self.duration
        };
        let progress = if progress.is_finite() {
            progress.clamp(0.0, 1.2)
        } else {
            0.0
        };
        let start = now - f64::from(progress) * duration;
        self.place_at(
            message,
            measured_width,
            rows,
            scale,
            start,
            now,
            preferred_lane,
        )
    }

    fn place_at(
        &mut self,
        mut message: DanmakuMessage,
        measured_width: f32,
        rows: usize,
        scale: f32,
        start: f64,
        now: f64,
        preferred_lane: Option<usize>,
    ) -> Option<FlyingDanmaku> {
        if !now.is_finite()
            || !start.is_finite()
            || !measured_width.is_finite()
            || measured_width <= 0.0
        {
            return None;
        }
        self.advance(now);
        if self.active.len() >= self.max_active {
            return None;
        }
        if self.fixed_limit_reached(message.mode) {
            return None;
        }
        Self::truncate_message(&mut message);
        let width = measured_width.min(16384.0);
        let rows = rows.clamp(1, 8);
        let height = self.line_height * rows as f32;
        let fixed = matches!(message.mode, DanmakuMode::Top | DanmakuMode::Bottom);
        let speed = if fixed { 0.0 } else { self.speed_for(width) };
        let scale = if scale.is_finite() {
            scale.clamp(0.3, 1.8)
        } else {
            1.0
        };
        let mut candidate = FlyingDanmaku {
            message,
            lane: 0,
            y: 0.0,
            height,
            width,
            scale,
            start,
            speed,
            viewport_width: self.width,
            duration: if fixed {
                FIXED_LIFETIME_SECS
            } else {
                self.duration
            },
        };
        let lanes = self.zone_lanes(candidate.message.mode);
        if let Some(lane) = preferred_lane {
            if lane < lanes {
                let y = self.lane_y_span(lane, rows, candidate.message.mode);
                if self.can_place(&candidate, y, now) {
                    candidate.lane = lane;
                    candidate.y = y;
                    self.active.push(candidate.clone());
                    return Some(candidate);
                }
            }
        }
        for lane in 0..lanes {
            let y = self.lane_y_span(lane, rows, candidate.message.mode);
            if self.can_place(&candidate, y, now) {
                candidate.lane = lane;
                candidate.y = y;
                self.active.push(candidate.clone());
                return Some(candidate);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn douyu_sc_uses_outer_fields_only_when_inner_fields_are_missing() {
        for (nested, expected) in [("", "outer"), ("txt@=inner/", "inner"), ("txt@=/", "outer")] {
            let body = encode_stt(&[
                ("type", "comm_chatmsg"),
                ("btype", "voiceDanmu"),
                ("vrid", "0"),
                ("txt", "outer"),
                ("nn", "name"),
                ("chatmsg", nested),
            ]);
            let frame = douyu_packet(&body, true).unwrap();
            let mut decoder = DouyuDecoder::default();
            assert!(decoder.push(&frame[..13]).unwrap().events.is_empty());
            let batch = decoder.push(&frame[13..]).unwrap();
            let [DanmakuEvent::SuperChat(card)] = batch.events.as_slice() else {
                panic!("expected one paid message");
            };
            assert_eq!(card.text, expected);
            assert_eq!(card.user, "name");
            assert!(card.id.is_empty());
        }
    }

    #[test]
    fn bili_invalid_delete_ids_do_not_displace_valid_sc_events() {
        let mut events = Vec::new();
        for id in ["0", "00042"] {
            decode_bili_value(
                serde_json::json!({"cmd":"SUPER_CHAT_MESSAGE",
                "data":{"id":id,"message":"synthetic"}}),
                &mut events,
            )
            .unwrap();
        }
        let [
            DanmakuEvent::SuperChat(first),
            DanmakuEvent::SuperChat(second),
        ] = events.as_slice()
        else {
            panic!("expected both paid messages");
        };
        assert!(first.id.is_empty());
        assert_eq!(first.duration_secs, 60);
        assert_eq!(second.id, "42");
        let mut ids = vec![Value::Null; MAX_EVENTS_PER_FRAME];
        ids.extend(
            serde_json::json!([0, -5, "bad", [], "00042", 42, "84"])
                .as_array()
                .unwrap()
                .iter()
                .cloned(),
        );
        decode_bili_value(
            serde_json::json!({"cmd":"SUPER_CHAT_MESSAGE_DELETE",
            "data":{"ids":ids}}),
            &mut events,
        )
        .unwrap();
        assert!(
            matches!(&events[2..], [DanmakuEvent::DeleteSuperChat(a), DanmakuEvent::DeleteSuperChat(b)] if a == "42" && b == "84")
        );
    }

    #[test]
    fn douyu_login_and_group_use_the_same_resolved_room() {
        let [login, group] = douyu_subscriptions("12345").unwrap();
        let fields = |frame: &[u8]| {
            decode_stt(std::str::from_utf8(&frame[12..frame.len() - 1]).unwrap()).unwrap()
        };
        let login = fields(&login);
        let group = fields(&group);
        assert_eq!(login["type"], "loginreq");
        assert_eq!(login["roomid"], "12345");
        assert_eq!(group["type"], "joingroup");
        assert_eq!(group["rid"], login["roomid"]);
        assert_eq!(group["gid"], "-9999");
    }

    #[test]
    fn active_sc_requires_real_ids_and_valid_intervals() {
        let body = serde_json::json!({"code":0,"data":{"list":[
            {"id":"42","message":"active","time":20,"start_time":100,"end_time":160},
            {"id":12,"start_time":2,"end_time":1},
            {"message":"missing id","start_time":100,"end_time":160},
            {"id":13,"message":"bad","start_time":1,"end_time":99999}
        ]}});
        let rows = super::active_super_chats(body);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "42");
        assert_eq!((rows[0].duration_secs, rows[0].end_time), (60, Some(160)));
        assert!(super::active_super_chats(serde_json::json!({"code":-1})).is_empty());
        assert!(super::bounded_channel(2).1.refresh_sc().is_none());
    }

    use super::*;

    #[test]
    fn bili_sc_live_push_uses_valid_intervals_and_bounds_malformed_times() {
        for (start, end, expected) in [
            ("100", "160", (60, Some(160))),
            ("bad", "160", (40, None)),
            ("160", "100", (40, None)),
            ("1", "18446744073709551615", (40, None)),
        ] {
            let mut events = Vec::new();
            decode_bili_value(
                serde_json::json!({"cmd":"SUPER_CHAT_MESSAGE","data":{
                    "id": 42,"message":"synthetic","time":40,"start_time": start, "end_time": end
                }}),
                &mut events,
            )
            .unwrap();
            let DanmakuEvent::SuperChat(card) = &events[0] else {
                panic!("missing card")
            };
            assert_eq!((card.duration_secs, card.end_time), expected);
        }
    }

    #[test]
    fn emoticon_snapshots_are_isolated_by_connection_and_replaced_by_generation() {
        let (sender, receiver) = bounded_channel(4);
        let (other_sender, other_receiver) = bounded_channel(4);
        let mut dictionary = rich::EmoticonDictionary::new();
        assert!(dictionary.add("[微笑]", "https://p3.douyinpic.com/a.webp"));
        sender.cache_emoticons(dictionary);
        let (version, cached) = receiver.emoticons_after(0).expect("cached dictionary");
        assert_eq!(version, 1);
        assert_eq!(
            cached.get("[微笑]"),
            Some("https://p3.douyinpic.com/a.webp")
        );
        assert!(other_receiver.emoticons_after(0).is_none());
        sender.cache_emoticons(rich::EmoticonDictionary::new());
        other_sender.cache_emoticons(crate::danmaku_huya::emoticon_dictionary());
        assert!(receiver.emoticons_after(version).is_none());
        assert_eq!(receiver.emoticons_after(0).unwrap().1, cached);
        assert!(
            other_receiver
                .emoticons_after(0)
                .unwrap()
                .1
                .get("[笑哭]")
                .is_some()
        );
        let mut replacement = rich::EmoticonDictionary::new();
        assert!(replacement.add("[微笑]", "https://p9.douyinpic.com/b.webp"));
        sender.cache_emoticons(replacement);
        let (new_version, updated) = receiver.emoticons_after(version).unwrap();
        assert_eq!(new_version, version + 1);
        assert_eq!(
            updated.get("[微笑]"),
            Some("https://p9.douyinpic.com/b.webp")
        );
    }

    #[test]
    fn reconnect_emoticons_cannot_be_replaced_by_a_late_previous_response() {
        let (sender, receiver) = bounded_channel(4);
        let make = |url| {
            let mut dictionary = rich::EmoticonDictionary::new();
            assert!(dictionary.add("[微笑]", url));
            dictionary
        };
        let first = sender.begin_emoticon_request();
        let second = sender.begin_emoticon_request();
        let newest = make("https://p9.douyinpic.com/b.webp");
        sender.publish_emoticons(second, newest.clone());
        sender.publish_emoticons(first, make("https://p3.douyinpic.com/a.webp"));
        assert_eq!(receiver.emoticons_after(0), Some((second, newest)));
        assert!(receiver.emoticons_after(second).is_none());
    }

    fn chat(text: &str) -> DanmakuEvent {
        DanmakuEvent::Message(DanmakuMessage {
            image_url: None,
            id: text.into(),
            user: "合成观众".into(),
            text: text.into(),
            mode: DanmakuMode::Scroll,
            color: 0xff_ffff,
            font_size: 25,
            user_id: 1,
            user_level: 0,
            guard_level: 0,
            medal: None,
            image_width: 0,
            image_height: 0,
            image_large: false,
        })
    }

    /// Queue pressure must never sacrifice paid/control events for ordinary
    /// chat: the overlay's single inbox carries SC cards and deletes too.
    #[test]
    fn chat_pressure_preserves_newest_chat_and_control_events() {
        let (sender, receiver) = bounded_channel(2);
        assert_eq!(emit(&sender, chat("a")), Delivery::Sent);
        assert_eq!(emit(&sender, chat("b")), Delivery::Sent);
        // Drop the oldest ordinary chat under a live flood.
        assert_eq!(emit(&sender, chat("c")), Delivery::Sent);
        // A control event makes room by evicting the oldest chat message instead.
        assert_eq!(
            emit(&sender, DanmakuEvent::DeleteSuperChat("sc-1".into())),
            Delivery::Sent
        );
        assert_eq!(receiver.dropped_count(), 2);
        match receiver.try_recv() {
            Ok(DanmakuEvent::Message(message)) => assert_eq!(message.id, "c"),
            other => panic!("expected the surviving chat message, got {other:?}"),
        }
        assert!(matches!(
            receiver.try_recv(),
            Ok(DanmakuEvent::DeleteSuperChat(id)) if id == "sc-1"
        ));
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn display_cutoff_skips_only_expired_ordinary_chat() {
        let (sender, receiver) = bounded_channel(6);
        let paid: DanmakuEvent = serde_json::from_value(serde_json::json!({
            "SuperChat": {
                "id":"sc-keep", "user":"synthetic", "text":"paid",
                "price_cents":100, "duration_secs":60
            }
        }))
        .unwrap();
        let delete = DanmakuEvent::DeleteSuperChat("sc-old".into());
        for event in [chat("old"), paid.clone(), delete.clone(), chat("fresh")] {
            sender.try_send(event).unwrap();
        }
        let cutoff = Instant::now() + Duration::from_secs(1);
        sender.0.state.lock().unwrap().queue.back_mut().unwrap().0 = cutoff;
        for expected in [paid, delete, chat("fresh")] {
            let (arrived, event) = receiver.try_recv_since(Some(cutoff)).unwrap();
            assert_eq!(event, expected);
            if matches!(event, DanmakuEvent::Message(_)) {
                assert_eq!(arrived, cutoff);
            }
        }
        assert_eq!(receiver.dropped_count(), 1);
        sender.try_send(chat("raw")).unwrap();
        assert_eq!(receiver.try_recv().unwrap(), chat("raw"));
    }

    #[test]
    fn paid_and_delete_bypass_a_flood_without_reordering_each_other() {
        let (sender, receiver) = bounded_channel(1024);
        for _ in 0..1022 {
            sender.try_send(chat("ordinary")).unwrap();
        }
        let paid: DanmakuEvent = serde_json::from_value(serde_json::json!({
            "SuperChat": {
                "id":"sc-priority", "user":"synthetic", "text":"paid",
                "price_cents": 100, "duration_secs": 60
            }
        }))
        .unwrap();
        let delete = DanmakuEvent::DeleteSuperChat("sc-priority".into());
        sender.try_send(paid.clone()).unwrap();
        sender.try_send(delete.clone()).unwrap();
        let cutoff = Instant::now().checked_sub(Duration::from_secs(5));
        for expected in [paid, delete, chat("ordinary")] {
            let (_, actual) = receiver.try_recv_since(cutoff).unwrap();
            assert_eq!(actual, expected);
        }
        assert_eq!(receiver.dropped_count(), 0);
        assert_eq!(sender.0.state.lock().unwrap().paid_queued, 0);
    }

    #[test]
    fn full_status_queue_keeps_the_newest_status() {
        let (sender, receiver) = bounded_channel(1);
        let delete = DanmakuEvent::DeleteSuperChat("preserve".into());
        assert_eq!(emit(&sender, delete.clone()), Delivery::Sent);
        assert_eq!(
            emit(&sender, DanmakuEvent::Status("previous".into())),
            Delivery::Sent
        );
        assert_eq!(
            emit(&sender, DanmakuEvent::Status("current".into())),
            Delivery::Sent
        );
        assert_eq!(
            receiver.try_recv().unwrap(),
            DanmakuEvent::Status("current".into())
        );
        assert_eq!(receiver.try_recv().unwrap(), delete);
        assert_eq!(receiver.dropped_count(), 1);
    }

    #[test]
    fn bili_discovery_preserves_multiple_approved_candidates() {
        let info = serde_json::json!({
            "host_list": [
                {"host": "first.chat.bilibili.com", "wss_port": 443},
                {"host": "invalid.example.invalid", "wss_port": 443},
                {"host": "nonstandard.chat.bilibili.com", "wss_port": 8443},
                {"host": "wrong-service.api.bilibili.com", "wss_port": 8443},
                {"host": "invalid-port.chat.bilibili.com", "wss_port": 0},
                {"host": "first.chat.bilibili.com"},
                {"host": "backup.chat.bilibili.com", "wss_port": 443}
            ]
        });
        let nodes = bili_nodes(&info);
        let urls: Vec<_> = nodes.iter().map(|node| node.websocket_url()).collect();
        assert_eq!(
            urls,
            [
                "wss://first.chat.bilibili.com/sub",
                "wss://nonstandard.chat.bilibili.com:8443/sub",
                "wss://backup.chat.bilibili.com/sub",
            ]
        );
        struct SyntheticCookie;
        impl CookieSource for SyntheticCookie {
            fn header_for_url(&self, _: Platform, address: &str) -> Result<Option<String>> {
                assert_eq!(address, "https://first.chat.bilibili.com/sub");
                Ok(Some("synthetic=fixture".into()))
            }
        }
        assert!(
            nodes[0]
                .request(Some(&SyntheticCookie))
                .unwrap()
                .headers()
                .contains_key("Cookie")
        );
        assert!(
            !nodes[1]
                .request(Some(&SyntheticCookie))
                .unwrap()
                .headers()
                .contains_key("Cookie")
        );
        let mut packet = bili_packet(3, 1, &[0, 0, 0, 42]).unwrap();
        packet.extend_from_slice(b"[object Object]");
        let batch = decode_bili_frame(&packet).unwrap();
        assert!(batch.heartbeat_ack);
        assert!(batch.events.is_empty());
    }

    #[test]
    fn delete_evicts_chat_before_paid_messages_regardless_of_arrival_order() {
        let paid: DanmakuEvent = serde_json::from_value(serde_json::json!({
            "SuperChat": {
                "id": "sc-keep", "user": "synthetic", "text": "paid",
                "price_cents": 100, "duration_secs": 60
            }
        }))
        .unwrap();
        for paid_first in [true, false] {
            let (sender, receiver) = bounded_channel(2);
            let events = if paid_first {
                [paid.clone(), chat("discard")]
            } else {
                [chat("discard"), paid.clone()]
            };
            for event in events {
                assert_eq!(emit(&sender, event), Delivery::Sent);
            }
            assert_eq!(
                emit(&sender, DanmakuEvent::DeleteSuperChat("sc-other".into())),
                Delivery::Sent
            );
            assert_eq!(receiver.try_recv().unwrap(), paid);
            assert_eq!(
                receiver.try_recv().unwrap(),
                DanmakuEvent::DeleteSuperChat("sc-other".into())
            );
            assert_eq!(receiver.dropped_count(), 1);
        }
    }

    #[test]
    fn pressure_preserves_control_before_chat_and_oldest_same_priority_order() {
        let (sender, receiver) = bounded_channel(2);
        for event in [
            DanmakuEvent::Status("keep".into()),
            chat("old"),
            chat("new"),
        ] {
            assert_eq!(emit(&sender, event), Delivery::Sent);
        }
        assert_eq!(
            emit(&sender, DanmakuEvent::DeleteSuperChat("sc".into())),
            Delivery::Sent
        );
        assert_eq!(
            receiver.try_recv().unwrap(),
            DanmakuEvent::Status("keep".into())
        );
        assert_eq!(receiver.try_recv().unwrap(), chat("new"));
        assert_eq!(
            receiver.try_recv().unwrap(),
            DanmakuEvent::DeleteSuperChat("sc".into())
        );
    }

    #[test]
    fn event_channel_closes_only_after_every_sender_and_receiver_drop() {
        let (sender, receiver) = bounded_channel(4);
        let clone = sender.clone();
        drop(sender);
        // One sender (the clone) is still alive: no data, but not disconnected.
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        drop(clone);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));

        // Dropping the receiver closes producers immediately, even with room.
        let (sender, receiver) = bounded_channel(4);
        assert!(!sender.receiver_closed());
        drop(receiver);
        assert!(sender.receiver_closed());
        assert_eq!(emit(&sender, chat("x")), Delivery::Closed);
    }

    #[test]
    fn recv_timeout_waits_bounded_and_receives_queued_events() {
        let (sender, receiver) = bounded_channel(4);
        assert!(matches!(
            receiver.recv_timeout(Duration::from_millis(5)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert_eq!(emit(&sender, chat("queued")), Delivery::Sent);
        assert!(matches!(
            receiver.recv_timeout(Duration::from_millis(50)),
            Ok(DanmakuEvent::Message(_))
        ));
        drop(sender);
        assert!(matches!(
            receiver.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
}
