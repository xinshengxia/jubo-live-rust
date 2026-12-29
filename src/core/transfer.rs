//! Cross-edition transfers use an allowlist. They never serialize a store or a
//! RoomProfile directly (either can contain local paths and device identifiers).
use super::room_profiles::{RoomChat, RoomEnhancement, RoomProfile};
use super::*;
use serde_json::{Value, json};

const FORMAT: &str = "jubo-live-transfer";

#[derive(Clone, Copy, Default)]
pub struct Options {
    pub groups: bool,
    pub reminders: bool,
    pub playback: bool,
    pub history: bool,
}

impl Options {
    pub fn preferences() -> Self {
        Self {
            groups: true,
            reminders: true,
            playback: true,
            history: false,
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct PortableRoom {
    #[serde(skip_serializing_if = "Option::is_none")]
    starred: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notify: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    player: Option<Player>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    buffer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    danmaku: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sc_mode: Option<ScMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    enhancement: Option<RoomEnhancement>,
}

impl PortableRoom {
    fn encode(room: &RoomProfile, target: &Target, options: Options) -> Self {
        let mut out = Self::default();
        if options.groups {
            out.group = (!room.group.is_empty()).then(|| room.group.clone());
            out.starred = room.starred.then_some(true);
        }
        out.notify = (options.reminders && room.notify).then_some(true);
        if options.playback {
            let player = &room.playback;
            out.player = player.player;
            out.quality = player
                .quality
                .or_else(|| (target.quality != Quality::Best).then_some(target.quality))
                .map(|q| {
                    match q {
                        Quality::Best => "best",
                        Quality::High => "high",
                        Quality::Low => "smooth",
                    }
                    .into()
                });
            out.buffer = player.buffer.map(|v| {
                match v {
                    BufferMode::LowLatency => "low",
                    BufferMode::Stable => "stable",
                    BufferMode::FollowLive => "follow",
                }
                .into()
            });
            out.danmaku = player.danmaku.map(|v| {
                match v {
                    RoomChat::On => "on",
                    RoomChat::Off => "off",
                    RoomChat::Master => "auto",
                }
                .into()
            });
            out.sc_mode = player.sc_mode;
            out.enhancement = player.enhancement;
        }
        out
    }

    fn apply(&self, mut room: RoomProfile, options: Options) -> Result<RoomProfile> {
        if options.groups {
            if let Some(group) = &self.group {
                ensure!(!group.is_empty(), "迁移分组不能为空");
                room.group.clone_from(group);
            }
            if let Some(starred) = self.starred {
                room.starred = starred;
            }
        }
        if options.reminders
            && let Some(notify) = self.notify
        {
            room.notify = notify;
        }
        if options.playback {
            let playback = &mut room.playback;
            if let Some(value) = &self.quality {
                playback.quality = Some(match value.as_str() {
                    "best" => Quality::Best,
                    "high" => Quality::High,
                    "smooth" => Quality::Low,
                    _ => bail!("迁移文件中包含无法识别的画质"),
                });
            }
            if let Some(value) = &self.buffer {
                playback.buffer = Some(match value.as_str() {
                    "low" => BufferMode::LowLatency,
                    "stable" => BufferMode::Stable,
                    "follow" => BufferMode::FollowLive,
                    _ => bail!("迁移文件中包含无法识别的缓冲设置"),
                });
            }
            if let Some(value) = &self.danmaku {
                playback.danmaku = Some(match value.as_str() {
                    "on" => RoomChat::On,
                    "off" => RoomChat::Off,
                    "auto" => RoomChat::Master,
                    _ => bail!("迁移文件中包含无法识别的弹幕设置"),
                });
            }
            playback.player = self.player.or(playback.player);
            playback.sc_mode = self.sc_mode.or(playback.sc_mode);
            playback.enhancement = self.enhancement.or(playback.enhancement);
        }
        room.validate()?;
        Ok(room)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    format: String,
    version: u32,
    favorites: Vec<LegacyFavorite>,
    rooms: BTreeMap<String, PortableRoom>,
}

pub struct Preview {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub duplicate: usize,
    pub invalid: usize,
    pub histories: usize,
    pub profiles: usize,
    pub changes: Vec<(String, String, String)>,
    before: Vec<Favorite>,
    incoming: Vec<Favorite>,
    rooms: BTreeMap<String, PortableRoom>,
    original_rooms: BTreeMap<String, RoomProfile>,
    history: Value,
}

impl Preview {
    pub fn favorite_count(&self) -> usize {
        self.incoming.len()
    }
    pub fn summary(&self) -> String {
        format!(
            "新增 {} · 覆盖 {} · 相同 {} · 重复 {} · 无效 {}",
            self.added, self.updated, self.unchanged, self.duplicate, self.invalid
        )
    }
}

impl Store {
    pub fn export_transfer(&self, options: Options) -> Result<String> {
        let _lock = StoreLock::acquire(&self.root)?;
        let state = read_state(&self.root)?;
        ensure!(!state.favorites.is_empty(), "没有可迁移的收藏");
        let profiles = room_profiles::load(self)?;
        let mut rows = Vec::new();
        let mut rooms = BTreeMap::new();
        for item in state.favorites {
            let key = item.target.to_string();
            rows.push(json!({"name":item.name, "room":key}));
            let portable = PortableRoom::encode(
                profiles.get(&key).unwrap_or(&RoomProfile::default()),
                &item.target,
                options,
            );
            let value = serde_json::to_value(portable)?;
            if value != json!({}) {
                rooms.insert(key, value);
            }
        }
        let mut text = serde_json::to_string_pretty(
            &json!({"format":FORMAT, "version":1, "favorites":rows, "rooms":rooms}),
        )?;
        text.push('\n');
        ensure!(text.len() as u64 <= MAX_IMPORT_BYTES, "迁移文件超过 16 MiB");
        Ok(text)
    }

    /// Create a read-only plan. Imported history is deliberately separate and
    /// remains unparsed until the user selects it. Never reload the chosen file
    /// behind the confirmation dialog.
    pub fn preview_favorites(&self, json: &str) -> Result<Preview> {
        ensure!(json.len() as u64 <= MAX_IMPORT_BYTES, "导入文件超过 16 MiB");
        let mut value: Value = serde_json::from_str(json).context("请选择有效的收藏 JSON")?;
        let mut invalid = 0;
        let mut rooms = BTreeMap::new();
        let mut history = json!([]);
        let entries = if value.get("format") == Some(&Value::String(FORMAT.to_owned())) {
            let bundle: Bundle =
                serde_json::from_value(value).context("迁移文件包含不兼容字段，未写入数据")?;
            ensure!(
                bundle.format == FORMAT && bundle.version == 1,
                "不支持此迁移文件版本"
            );
            ensure!(
                bundle.favorites.len() <= FAVORITES_LIMIT && bundle.rooms.len() <= FAVORITES_LIMIT,
                "迁移数量超过上限"
            );
            let mut rows = Vec::new();
            for row in bundle.favorites {
                let target = Target::parse(&row.room)?;
                ensure!(row.room == target.to_string(), "迁移房间需要明确的平台前缀");
                rows.push(Favorite {
                    name: normalized_name(row.name)?,
                    target,
                });
            }
            rooms = bundle.rooms;
            rows
        } else {
            // "history"/"favorites" may be legitimate names in a legacy string map.
            let structured = ["favorites", "history"]
                .iter()
                .any(|key| value.get(*key).is_some_and(|v| !v.is_string()));
            if structured {
                let root = value.as_object_mut().context("无法识别收藏格式")?;
                ensure!(
                    root.keys()
                        .all(|k| matches!(k.as_str(), "history" | "favorites")),
                    "请使用收藏导出或迁移文件，勿选择应用配置"
                );
                history = root.remove("history").unwrap_or_else(|| json!([]));
                ensure!(history.is_array(), "请通过原版历史入口单独导入播放历史");
                value = root.remove("favorites").unwrap_or_else(|| json!([]));
                ensure!(value.is_array(), "收藏必须是列表");
            }
            parse_legacy_favorites(value, &mut invalid)?
        };
        let mut positions = BTreeMap::new();
        let mut incoming = Vec::new();
        let mut duplicate = 0;
        for entry in entries {
            let key = entry.target.to_string();
            if let Some(&pos) = positions.get(&key) {
                incoming[pos] = entry;
                duplicate += 1;
            } else {
                positions.insert(key, incoming.len());
                incoming.push(entry);
            }
        }
        for (key, patch) in &rooms {
            ensure!(positions.contains_key(key), "迁移文件包含未收藏房间的设置");
            patch.apply(RoomProfile::default(), Options::preferences())?;
        }
        let _lock = StoreLock::acquire(&self.root)?;
        let before = read_state(&self.root)?.favorites;
        let original_rooms = if rooms.is_empty() {
            BTreeMap::new()
        } else {
            room_profiles::load(self)?
        };
        let current: BTreeMap<_, _> = before
            .iter()
            .map(|entry| (entry.target.to_string(), entry))
            .collect();
        let (mut added, mut updated, mut unchanged) = (0, 0, 0);
        let mut changes = Vec::new();
        for item in &incoming {
            match current.get(&item.target.to_string()) {
                None => added += 1,
                Some(old) if *old == item => unchanged += 1,
                Some(old) => {
                    updated += 1;
                    changes.push((item.target.to_string(), old.name.clone(), item.name.clone()));
                }
            }
        }
        ensure!(
            before.len() + added <= FAVORITES_LIMIT,
            "合并后收藏超过 10000 条，未写入"
        );
        let histories = history.as_array().map_or(0, Vec::len);
        ensure!(
            !incoming.is_empty() || histories > 0,
            "文件中没有收藏，未写入"
        );
        Ok(Preview {
            added,
            updated,
            unchanged,
            duplicate,
            invalid,
            histories,
            profiles: rooms.len(),
            changes,
            before,
            incoming,
            rooms,
            original_rooms,
            history,
        })
    }

    pub fn apply_favorites(&mut self, preview: Preview, options: Options) -> Result<ImportSummary> {
        ensure!(
            !preview.incoming.is_empty() || (options.history && preview.histories > 0),
            "文件仅含观看历史，请单独选择导入历史"
        );
        let history = if options.history {
            let mut rows = serde_json::from_value::<Vec<HistoryEntry>>(preview.history)
                .context("历史格式不兼容，请取消勾选历史后重试")?;
            for entry in &mut rows {
                entry.name = normalized_name(std::mem::take(&mut entry.name))?;
                validate_history(entry)?;
            }
            rows
        } else {
            Vec::new()
        };
        reject_link(&self.root)?;
        let _lock = StoreLock::acquire(&self.root)?;
        let mut state = read_state(&self.root)?;
        ensure!(
            state.favorites == preview.before,
            "收藏已变化，请重新导入以刷新预览"
        );
        let previous = state.clone();
        let mut positions: BTreeMap<_, _> = state
            .favorites
            .iter()
            .enumerate()
            .map(|(i, r)| (r.target.to_string(), i))
            .collect();
        for entry in preview.incoming {
            let key = entry.target.to_string();
            if let Some(&i) = positions.get(&key) {
                state.favorites[i] = entry;
            } else {
                positions.insert(key, state.favorites.len());
                state.favorites.push(entry);
            }
        }
        let mut summary = ImportSummary {
            favorites_added: preview.added,
            favorites_updated: preview.updated,
            favorites_skipped: preview.invalid + preview.unchanged + preview.duplicate,
            ..Default::default()
        };
        for row in history {
            if state.history.len() >= HISTORY_LIMIT
                || state
                    .history
                    .iter()
                    .any(|h| same_room(&row.target, &h.target))
            {
                summary.history_skipped += 1;
            } else {
                state.history.push(row);
                summary.history_added += 1;
            }
        }
        let mut pending = None;
        if !preview.rooms.is_empty() && (options.groups || options.playback || options.reminders) {
            let mut merged = room_profiles::load(self)?;
            ensure!(
                merged == preview.original_rooms,
                "房间偏好已变化，请重新导入以刷新预览"
            );
            for (key, patch) in preview.rooms {
                let existing = merged.remove(&key).unwrap_or_default();
                let room = patch.apply(existing, options)?;
                if room != RoomProfile::default() {
                    merged.insert(key, room);
                }
            }
            if merged != preview.original_rooms {
                pending = Some(room_profiles::encode_rooms(merged)?);
            }
        }
        state.validate()?;
        let changed = previous.favorites != state.favorites || summary.history_added > 0;
        // Each file is atomic. Write favorites first, then preferences. After
        // interruption reapplying the same bundle safely resumes just the latter.
        if changed {
            atomic_write_state(&self.root, &state)?;
        }
        if let Some(bytes) = pending
            && let Err(err) = room_profiles::commit_rooms(self, &bytes)
        {
            if changed {
                atomic_write_state(&self.root, &previous)
                    .context("收藏已导入，偏好未完成，请重新导入同一文件")?;
            }
            return Err(err).context("无法保存偏好，未更改原收藏");
        }
        self.state = state;
        Ok(summary)
    }
}
