//! Local-only per-room preferences. Keep the original state schema and
//! favorites export unchanged so a rollback can still open the same store.
use super::*;

const FILE: &str = "room-preferences.json";
const BYTE_LIMIT: u64 = 12 * 1024 * 1024;
pub(crate) const GROUP_LIMIT: usize = 24;

pub(crate) fn valid_wasapi_id(id: &str) -> bool {
    id.strip_prefix("wasapi/{")
        .and_then(|part| part.strip_suffix('}'))
        .is_some_and(|value| value.len() == 36 && uuid::Uuid::parse_str(value).is_ok())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RoomChat {
    On,
    Off,
    Master,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum RoomEnhancement {
    Off,
    Light,
    High,
    Economical,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct RoomPlayback {
    pub player: Option<Player>,
    pub quality: Option<Quality>,
    pub buffer: Option<BufferMode>,
    pub danmaku: Option<RoomChat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sc_mode: Option<ScMode>,
    pub enhancement: Option<RoomEnhancement>,
    /// An enumerated endpoint only. Never accept arbitrary command-line flags.
    pub audio_device: Option<String>,
}

impl RoomPlayback {
    pub(crate) fn apply(
        &self,
        mut target: Target,
        fallback: Player,
        explicit: Option<Player>,
        mut settings: Settings,
        master: &Settings,
    ) -> (Target, Player, Settings) {
        let player = explicit.or(self.player).unwrap_or(fallback);
        if let Some(quality) = self.quality {
            target.quality = quality;
        }
        settings.overlay.room_sc_mode = self.sc_mode;
        if let Some(mode) = self.danmaku {
            if mode == RoomChat::Master {
                settings.overlay.enabled = master.overlay.enabled;
                settings.auto_start = master.auto_start;
            } else {
                settings.overlay.enabled = mode == RoomChat::On;
                settings.auto_start = mode == RoomChat::On;
            }
        }
        // Keep mpv overrides in the launch snapshot even if the user starts
        // PotPlayer, so switching back to mpv can reuse them. PotPlayer does
        // not consume the mpv-only fields.
        if let Some(buffer) = self.buffer {
            settings.playback.buffer_mode = buffer;
        }
        if let Some(enhancement) = self.enhancement {
            settings.playback.enhancement = match enhancement {
                RoomEnhancement::Off | RoomEnhancement::Economical => Enhancement::Off,
                RoomEnhancement::Light => Enhancement::Light,
                RoomEnhancement::High => Enhancement::High,
            };
            settings.playback.economical_render = enhancement == RoomEnhancement::Economical;
        }
        settings.playback.room_audio_device = self.audio_device.clone();
        (target, player, settings)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct RoomProfile {
    pub starred: bool,
    pub notify: bool,
    pub group: String,
    pub playback: RoomPlayback,
}

impl RoomProfile {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.group.trim() == self.group
                && self.group.chars().count() <= GROUP_LIMIT
                && !self.group.chars().any(char::is_control),
            "分组名称最多 24 个字，不能包含控制字符或首尾空白。"
        );
        if let Some(id) = &self.playback.audio_device {
            ensure!(valid_wasapi_id(id), "音频设备格式无效。");
        }
        Ok(())
    }

    fn merge(&self, before: &Self, mut current: Self) -> Result<Self> {
        // Rebase independent edits; reject conflicting changes to the same
        // field. Saving a new group must not revert another window's quality.
        macro_rules! merge {
            ($($field:ident).+) => {
                if self.$($field).+ != before.$($field).+ {
                    ensure!(
                        current.$($field).+ == before.$($field).+
                            || current.$($field).+ == self.$($field).+,
                        "其他窗口已更改同一选项，请取消后重新打开房间设置。"
                    );
                    current.$($field).+ = self.$($field).+.clone();
                }
            };
        }
        merge!(group);
        merge!(starred);
        merge!(notify);
        merge!(playback.player);
        merge!(playback.quality);
        merge!(playback.buffer);
        merge!(playback.danmaku);
        merge!(playback.sc_mode);
        merge!(playback.enhancement);
        merge!(playback.audio_device);
        current.validate()?;
        Ok(current)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RoomEdit {
    pub favorite: Favorite,
    pub was_favorite: bool,
    pub before: RoomProfile,
    pub draft: RoomProfile,
}

impl RoomEdit {
    pub(crate) fn still_current(&self, favorites: &[Favorite]) -> bool {
        let entry = favorites
            .iter()
            .find(|item| same_room(&item.target, &self.favorite.target));
        entry == self.was_favorite.then_some(&self.favorite)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileFile {
    schema: u32,
    rooms: BTreeMap<String, RoomProfile>,
}

fn read(root: &Path) -> Result<ProfileFile> {
    let path = root.join(FILE);
    reject_link(&path)?;
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProfileFile {
                schema: 1,
                rooms: BTreeMap::new(),
            });
        }
        Err(e) => return Err(e).context("无法读取房间设置。"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= BYTE_LIMIT,
        "房间设置文件异常。"
    );
    let mut bytes = Vec::new();
    file.take(BYTE_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= BYTE_LIMIT, "房间设置文件过大。");
    let profiles: ProfileFile = serde_json::from_slice(&bytes).context("房间设置格式无效。")?;
    ensure!(
        profiles.schema == 1 && profiles.rooms.len() <= FAVORITES_LIMIT,
        "无法识别此版本的房间设置。"
    );
    for (key, profile) in &profiles.rooms {
        let target = Target::parse(key)?;
        ensure!(target.to_string() == *key, "无效的房间设置标识。");
        profile.validate()?;
    }
    Ok(profiles)
}

/// Room settings also apply to typed room IDs. The workbench schedules
/// alerts and displays groups only for active favorites.
pub(super) fn encode_rooms(rooms: BTreeMap<String, RoomProfile>) -> Result<Vec<u8>> {
    ensure!(rooms.len() <= FAVORITES_LIMIT, "房间设置已达上限");
    let bytes = serde_json::to_vec(&ProfileFile { schema: 1, rooms })?;
    ensure!(bytes.len() as u64 <= BYTE_LIMIT, "房间设置超出大小限制");
    Ok(bytes)
}

pub(super) fn commit_rooms(store: &Store, bytes: &[u8]) -> Result<()> {
    write_atomic_file(&store.root().join(FILE), bytes)
}

pub(crate) fn load(store: &Store) -> Result<BTreeMap<String, RoomProfile>> {
    Ok(read(store.root())?.rooms)
}

impl Store {
    pub(crate) fn save_room_profile(&mut self, edit: RoomEdit) -> Result<()> {
        reject_link(&self.root)?;
        let _lock = StoreLock::acquire(&self.root)?;
        self.state = read_state(&self.root)?;
        ensure!(
            edit.still_current(self.favorites()),
            "收藏已变更或移除，请重新选择房间。"
        );
        edit.favorite.target.validate()?;
        edit.draft.validate()?;
        let key = edit.favorite.target.to_string();
        let mut data = read(self.root())?;
        let current = data.rooms.remove(&key).unwrap_or_default();
        let profile = edit.draft.merge(&edit.before, current)?;
        if profile != RoomProfile::default() {
            data.rooms.insert(key, profile);
        }
        ensure!(
            data.rooms.len() <= FAVORITES_LIMIT,
            "房间设置已达上限，请先重置不用的房间。"
        );
        let bytes = serde_json::to_vec(&data)?;
        ensure!(bytes.len() as u64 <= BYTE_LIMIT, "房间设置超出大小限制。");
        write_atomic_file(&self.root.join(FILE), &bytes).context("无法保存房间设置，已保留原文件。")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> (tempfile::TempDir, Store, RoomEdit) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("data")).unwrap();
        store
            .add_favorite("示例".into(), Target::new(Platform::Huya, "123").unwrap())
            .unwrap();
        let edit = RoomEdit {
            favorite: store.favorites()[0].clone(),
            was_favorite: true,
            before: RoomProfile::default(),
            draft: RoomProfile::default(),
        };
        (dir, store, edit)
    }

    #[test]
    fn room_sc_legacy_sidecar_roundtrips_without_writing_global_state() {
        let (_dir, mut store, mut edit) = room();
        let path = store.root().join(FILE);
        let state = store.root().join(STATE_FILE);
        let original = fs::read(&state).unwrap();
        fs::write(
            &path,
            r#"{"schema":1,"rooms":{"huya:123":{"starred":true,"playback":{"player":"mpv"}}}}"#,
        )
        .unwrap();
        edit.before = load(&store).unwrap()["huya:123"].clone();
        assert_eq!(edit.before.playback.sc_mode, None);
        edit.draft = edit.before.clone();
        for mode in [
            Some(ScMode::Compact),
            Some(ScMode::Badge),
            Some(ScMode::Off),
            None,
        ] {
            edit.draft.playback.sc_mode = mode;
            store.save_room_profile(edit.clone()).unwrap();
            edit.before = load(&store).unwrap()["huya:123"].clone();
            assert!(edit.before.starred);
            assert_eq!(edit.before.playback.player, Some(Player::Mpv));
            assert_eq!(edit.before.playback.sc_mode, mode);
            assert_eq!(fs::read(&state).unwrap(), original);
        }
        assert!(!fs::read_to_string(&path).unwrap().contains("sc_mode"));
    }

    #[test]
    fn room_edits_preserve_legacy_state_and_merge_independent_fields() {
        let (_dir, mut store, original) = room();
        let root = store.root().to_owned();
        let mut other = Store::open(root.clone()).unwrap();
        let state = fs::read(root.join(STATE_FILE)).unwrap();
        assert!(load(&store).unwrap().is_empty());
        assert!(!root.join(FILE).exists());
        let mut first = original.clone();
        first.draft.starred = true;
        first.draft.playback.quality = Some(Quality::High);
        store.save_room_profile(first).unwrap();
        let mut second = original.clone();
        second.draft.group = "比赛".into();
        second.draft.playback.danmaku = Some(RoomChat::Off);
        other.save_room_profile(second).unwrap();
        let joined = &load(&store).unwrap()["huya:123"];
        assert!(joined.starred && joined.group == "比赛");
        assert_eq!(joined.playback.quality, Some(Quality::High));
        assert_eq!(joined.playback.danmaku, Some(RoomChat::Off));
        let mut conflict = original.clone();
        conflict.draft.playback.quality = Some(Quality::Low);
        assert!(store.save_room_profile(conflict).is_err());
        assert_eq!(load(&store).unwrap()["huya:123"], *joined);
        assert_eq!(fs::read(root.join(STATE_FILE)).unwrap(), state);
        let mut reset = original.clone();
        reset.before = joined.clone();
        reset.draft = joined.clone();
        reset.draft.playback = RoomPlayback::default();
        store.save_room_profile(reset).unwrap();
        let saved = load(&Store::open(root).unwrap()).unwrap();
        assert_eq!(saved["huya:123"].playback, RoomPlayback::default());
        assert!(saved["huya:123"].starred && saved["huya:123"].group == "比赛");
        store.remove_favorite(Platform::Huya, "123").unwrap();
        assert_eq!(load(&store).unwrap(), saved);
        assert!(other.save_room_profile(original.clone()).is_err());
        store.restore_favorite_if_absent(original.favorite).unwrap();
        assert_eq!(load(&store).unwrap(), saved);
    }

    #[test]
    fn malformed_profiles_never_overwrite_the_source_or_block_legacy_store() {
        let (_dir, mut store, mut edit) = room();
        let path = store.root().join(FILE);
        for source in [
            "{",
            r#"{"schema":2,"rooms":{}}"#,
            r#"{"schema":1,"rooms":{"huya:123":{"unknown":true}}}"#,
        ] {
            fs::write(&path, source).unwrap();
            assert!(load(&store).is_err());
            assert!(store.save_room_profile(edit.clone()).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), source);
            assert_eq!(
                Store::open(store.root().to_owned())
                    .unwrap()
                    .favorites()
                    .len(),
                1
            );
        }
        fs::remove_file(&path).unwrap();
        edit.draft.group = "x".repeat(25);
        assert!(store.save_room_profile(edit.clone()).is_err());
        edit.draft.group.clear();
        edit.draft.playback.audio_device = Some("--no-config".into());
        assert!(store.save_room_profile(edit).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn explicit_player_overrides_saved_choice_while_settings_stay_local() {
        let (_, _, edit) = room();
        let playback = RoomPlayback {
            player: Some(Player::PotPlayer),
            quality: Some(Quality::Low),
            buffer: Some(BufferMode::FollowLive),
            danmaku: Some(RoomChat::On),
            sc_mode: Some(ScMode::Badge),
            enhancement: Some(RoomEnhancement::Light),
            audio_device: Some("wasapi/{00000000-0000-0000-0000-000000000001}".into()),
        };
        let mut global = Settings::default();
        global.auto_start = false;
        global.playback.economical_render = true;
        let target = edit.favorite.target;
        let (_, player, _) =
            playback.apply(target.clone(), Player::Mpv, None, global.clone(), &global);
        assert_eq!(player, Player::PotPlayer);
        let (room, player, local) = playback.apply(
            target.clone(),
            Player::Mpv,
            Some(Player::Mpv),
            global.clone(),
            &global,
        );
        assert_eq!(player, Player::Mpv);
        assert_eq!(room.quality, Quality::Low);
        assert_eq!(local.playback.buffer_mode, BufferMode::FollowLive);
        assert!(local.overlay.enabled && local.auto_start);
        assert_eq!(local.overlay.room_sc_mode, Some(ScMode::Badge));
        assert_eq!(local.overlay.sc_mode, global.overlay.sc_mode);
        assert!(
            !serde_json::to_string(&local)
                .unwrap()
                .contains("room_sc_mode")
        );
        assert_eq!(local.playback.enhancement, Enhancement::Light);
        assert!(!local.playback.economical_render);
        assert_eq!(local.playback.room_audio_device, playback.audio_device);
        assert!(!serde_json::to_string(&local).unwrap().contains("wasapi/"));
        assert!(!global.auto_start && global.playback.economical_render);
        assert_eq!(target.quality, Quality::Best);
        let preferred = RoomPlayback {
            enhancement: Some(RoomEnhancement::Economical),
            danmaku: Some(RoomChat::Master),
            ..Default::default()
        };
        let (_, _, opts) = preferred.apply(target, Player::Mpv, None, local, &global);
        assert!(opts.playback.economical_render);
        assert!(!opts.auto_start);
        assert_eq!(opts.overlay.enabled, global.overlay.enabled);
    }
}
