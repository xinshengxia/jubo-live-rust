//! Favorite organization, launch policy, and the room settings editor.
//! Keep drafts in the workbench; all disk writes go through the store worker.
use super::*;
use crate::core::room_profiles::{
    self, RoomChat, RoomEdit, RoomEnhancement, RoomPlayback, RoomProfile,
};
use badges::Badge;
use std::collections::VecDeque;
use std::time::Instant;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Profiles {
    pub entries: BTreeMap<String, RoomProfile>,
    pub groups: BTreeSet<String>,
    pub broken: bool,
    reminders: BTreeSet<String>,
}

impl Profiles {
    pub(super) fn from_store(store: &Store) -> Self {
        let Ok(entries) = room_profiles::load(store) else {
            // Do not block launching, reading or recovering an older state.
            return Self {
                broken: true,
                ..Default::default()
            };
        };
        let mut book = Self {
            entries,
            ..Default::default()
        };
        if book.entries.is_empty() {
            return book;
        }
        for favorite in store.favorites() {
            let key = badges::room_key(&favorite.target);
            let Some(item) = book.entries.get(&key) else {
                continue;
            };
            if !item.group.is_empty() {
                book.groups.insert(item.group.clone());
            }
            if item.notify {
                book.reminders.insert(key);
            }
        }
        book
    }

    pub(super) fn get(&self, target: &Target) -> Option<&RoomProfile> {
        if self.entries.is_empty() {
            return None;
        }
        self.entries.get(&badges::room_key(target))
    }

    pub(super) fn has_reminders(&self) -> bool {
        !self.reminders.is_empty()
    }

    pub(super) fn reminder_keys(&self) -> impl ExactSizeIterator<Item = &String> + Clone {
        self.reminders.iter()
    }
}

pub(super) struct FavoriteView {
    /// None combines all four sites. Independent of lookup and recent history.
    pub platform: Option<Platform>,
    /// Set by a card or recalled session, cleared as soon as the user types.
    pub filled_platform: Option<Platform>,
    pub live_only: bool,
    pub starred_only: bool,
    pub search: String,
    pub group: Option<String>,
    pub filter_focused: bool,
    pub filtered_checks: Vec<usize>,
    pub pending_count: usize,
    pub explicit_quality: Option<Quality>,
    pub expand_short_options: bool,
    editor: Option<RoomEditor>,
    notes: VecDeque<(Favorite, Instant)>,
    last_alert: BTreeMap<String, Instant>,
    observed: BTreeMap<String, Badge>,
    request_attention: bool,
    focused: Option<bool>,
    incoming: Option<Receiver<Profiles>>,
}

impl Default for FavoriteView {
    fn default() -> Self {
        Self {
            platform: None,
            filled_platform: None,
            live_only: false,
            starred_only: false,
            search: String::new(),
            group: None,
            filter_focused: false,
            filtered_checks: Vec::new(),
            pending_count: 0,
            explicit_quality: None,
            expand_short_options: false,
            editor: None,
            notes: VecDeque::new(),
            last_alert: BTreeMap::new(),
            observed: BTreeMap::new(),
            request_attention: false,
            focused: None,
            incoming: None,
        }
    }
}

impl FavoriteView {
    pub(super) fn wants_polling(&self) -> bool {
        self.live_only && !self.filtered_checks.is_empty()
    }

    pub(super) fn editing(&self) -> bool {
        self.editor.is_some()
    }

    pub(super) fn close_editor(&mut self) {
        self.editor = None;
        self.filter_focused = false;
        self.filtered_checks.clear();
    }

    pub(super) fn save_result(&mut self, result: Result<(), String>) {
        if let Some(editor) = &mut self.editor
            && editor.saving
        {
            if let Err(message) = result {
                editor.saving = false;
                editor.error = Some(message);
            } else {
                self.editor = None;
            }
        }
    }

    pub(super) fn refreshed(&mut self, book: &Profiles) {
        // Any storage acknowledgement is newer than the outstanding read.
        self.incoming = None;
        self.observed.retain(|key, _| book.reminders.contains(key));
        self.last_alert
            .retain(|key, _| book.reminders.contains(key));
        self.filtered_checks.clear();
    }

    pub(super) fn matches(
        &self,
        entry: &Favorite,
        profile: Option<&RoomProfile>,
        query: &str,
    ) -> bool {
        if self.starred_only && !profile.is_some_and(|p| p.starred) {
            return false;
        }
        let group = profile.map_or("", |p| p.group.as_str());
        if self
            .group
            .as_deref()
            .is_some_and(|selected| selected != group)
        {
            return false;
        }
        query.is_empty()
            || entry.name.to_lowercase().contains(query)
            || entry
                .target
                .to_string()
                .to_ascii_lowercase()
                .contains(query)
            || entry.target.platform.label().to_lowercase().contains(query)
            || group.to_lowercase().contains(query)
    }
}

type Devices = Vec<(String, String)>;

struct RoomEditor {
    edit: RoomEdit,
    saving: bool,
    error: Option<String>,
    devices: Devices,
    devices_rx: Option<Receiver<Result<Devices, String>>>,
    devices_message: Option<String>,
}

impl Launcher {
    /// Read on a background worker after returning from another launcher.
    /// Do not replace an open draft, or a newer result from the store worker.
    pub(super) fn refresh_room_profiles(&mut self, context: &egui::Context) {
        if self.shot_mode || !self.badge_networking {
            return;
        }
        let view = &mut self.favorite_view;
        let focused = context.input(|input| input.focused);
        let returned = view.focused.replace(focused) == Some(false) && focused;
        if self.storage_pending > 0 || view.editing() {
            view.incoming = None;
            return;
        }
        if returned {
            let (send, recv) = mpsc::sync_channel(1);
            let root = self.snapshot.root.clone();
            let ctx = context.clone();
            if self.file_jobs.submit(move || {
                if let Ok(store) = Store::open(root) {
                    let _ = send.send(Profiles::from_store(&store));
                }
                ctx.request_repaint();
            }) {
                view.incoming = Some(recv);
            }
        }
        let Some(reply) = &view.incoming else {
            return;
        };
        match reply.try_recv() {
            Ok(book) => {
                view.refreshed(&book);
                self.snapshot.room_profiles = Arc::new(book);
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => view.incoming = None,
        }
    }

    /// Common entry point for favorites, recent rooms, lookup and multi-view.
    /// Explicitly selected players outrank the saved player preference.
    pub(super) fn room_launch(
        &self,
        target: Target,
        fallback: Player,
        force_player: Option<Player>,
    ) -> (Target, Player, Settings) {
        let settings = self.launch_settings();
        if let Some(profile) = self.snapshot.room_profiles.get(&target) {
            profile.playback.apply(
                target,
                fallback,
                force_player,
                settings,
                &self.snapshot.settings,
            )
        } else {
            (target, force_player.unwrap_or(fallback), settings)
        }
    }

    fn panel_quality(&self, mut target: Target) -> Target {
        // Keep an imported favorite's own fallback until a person explicitly
        // chooses a quality on the launch card or player page. Reopening an
        // existing session or a saved multi-view uses its own launch snapshot.
        target.quality = self
            .favorite_view
            .explicit_quality
            .unwrap_or(target.quality);
        target
    }

    pub(super) fn start_room(
        &mut self,
        target: Target,
        fallback: Player,
        force_player: Option<Player>,
        context: &egui::Context,
    ) {
        let (target, player, settings) =
            self.room_launch(self.panel_quality(target), fallback, force_player);
        self.start_playback_with(target, player, settings, context);
    }

    pub(super) fn open_room_settings(&mut self, entry: Favorite) {
        if self.favorite_view.editing() {
            return;
        }
        let before = self
            .snapshot
            .room_profiles
            .get(&entry.target)
            .cloned()
            .unwrap_or_default();
        let was_favorite = self.snapshot.favorites.contains(&entry);
        self.favorite_view.editor = Some(RoomEditor {
            edit: RoomEdit {
                favorite: entry,
                was_favorite,
                draft: before.clone(),
                before,
            },
            saving: false,
            error: None,
            devices: Vec::new(),
            devices_rx: None,
            devices_message: None,
        });
    }

    pub(super) fn room_settings_dialog(&mut self, context: &egui::Context) {
        let Some(mut editor) = self.favorite_view.editor.take() else {
            return;
        };
        editor.poll_devices();
        let mut close = false;
        let (mut save, mut preview, mut reload) = (false, false, false);
        let broken = self.snapshot.room_profiles.broken;
        let modal = egui::Modal::new(egui::Id::new("favorite-room-profile")).show(context, |ui| {
            let screen = context.content_rect().size();
            ui.set_width((screen.x - 64.0).clamp(290.0, 446.0));
            ui.heading("房间设置");
            let room = &editor.edit.favorite;
            ui.add(
                egui::Label::new(format!(
                    "{} · {} · {}",
                    room.target.platform.label(),
                    room.name,
                    room.target.room
                ))
                .truncate(),
            )
            .on_hover_text(&room.name);
            ui.separator();
            if broken {
                ui.colored_label(
                    self.palette().danger,
                    "房间设置文件不可读，已保留原件。当前使用首页选项。",
                );
                if ui.button("重新读取").clicked() {
                    self.send_store(StoreAction::Refresh);
                    close = true;
                }
            } else {
                let busy = editor.saving || self.storage_pending > 0;
                egui::ScrollArea::vertical()
                    .id_salt("favorite-room-fields")
                    .max_height((screen.y - 212.0).max(140.0))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add_enabled_ui(!busy, |ui| {
                            reload = editor.fields(ui, self);
                        });
                    });
                if let Some(message) = &editor.error {
                    ui.colored_label(self.palette().danger, message);
                }
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    let pal = self.palette();
                    save = ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(
                                RichText::new(if editor.saving {
                                    "保存中…"
                                } else {
                                    "保存"
                                })
                                .color(pal.on_accent),
                            )
                            .fill(pal.accent)
                            .min_size(egui::vec2(78.0, 31.0)),
                        )
                        .clicked();
                    preview = ui
                        .add_enabled(!busy, egui::Button::new("仅这次播放"))
                        .on_hover_text("用这里的播放选项立即打开。所有改动均不保存。")
                        .clicked();
                    close = ui
                        .add_enabled(!editor.saving, egui::Button::new("取消"))
                        .clicked();
                });
            }
        });
        if (modal.should_close() || close) && !editor.saving {
            return;
        }
        if reload {
            editor.load_devices(self, context);
        }
        if (preview || save) && !editor.saving && !broken {
            editor.edit.draft.group = editor.edit.draft.group.trim().to_owned();
            if !editor.edit.still_current(&self.snapshot.favorites) {
                editor.error = Some("收藏已变更或移除，请取消后重新选择。".into());
            } else if let Err(error) = editor.edit.draft.validate() {
                editor.error = Some(error.to_string());
            } else if preview {
                let (target, player, settings) = editor.edit.draft.playback.apply(
                    self.panel_quality(editor.edit.favorite.target),
                    Player::Mpv,
                    None,
                    self.launch_settings(),
                    &self.snapshot.settings,
                );
                self.set_launch_target(&target);
                self.start_playback_with(target, player, settings, context);
                return;
            } else if self.send_store(StoreAction::SaveRoom(Box::new(editor.edit.clone()))) {
                editor.saving = true;
                editor.error = None;
            } else {
                editor.error = Some("保存队列不可用，设置尚未写入。".into());
            }
        }
        self.favorite_view.editor = Some(editor);
    }

    /// Only alert on a transition observed in this run. Initial live and
    /// unknown states are quiet. No browser, OS popup, or audio is started.
    pub(super) fn room_notice(&mut self, key: &str, after: Badge) {
        if !self.snapshot.room_profiles.reminders.contains(key) {
            return;
        }
        let view = &mut self.favorite_view;
        let before = view.observed.insert(key.to_owned(), after);
        if after != Badge::Live || !matches!(before, Some(Badge::Offline | Badge::Replay)) {
            return;
        }
        let now = Instant::now();
        let gap = Duration::from_secs(300);
        view.last_alert
            .retain(|_, at| now.duration_since(*at) < gap);
        if view.last_alert.contains_key(key) {
            return;
        }
        if let Some(favorite) = self
            .snapshot
            .favorites
            .iter()
            .find(|entry| badges::room_key(&entry.target) == key)
        {
            if view.notes.len() == 8 {
                view.notes.pop_front();
            }
            view.request_attention |= view.notes.is_empty();
            view.notes.push_back((favorite.clone(), now));
            view.last_alert.insert(key.to_owned(), now);
        }
    }

    pub(super) fn show_room_notice(&mut self, context: &egui::Context) {
        let view = &mut self.favorite_view;
        view.notes.retain(|(entry, at)| {
            at.elapsed() < Duration::from_secs(25)
                && self
                    .snapshot
                    .room_profiles
                    .reminders
                    .contains(&badges::room_key(&entry.target))
                && self.badges.get(&badges::room_key(&entry.target)) == Some(&Badge::Live)
        });
        let Some((entry, _)) = view.notes.front().cloned() else {
            return;
        };
        if std::mem::take(&mut view.request_attention) && self.badge_networking && !self.shot_mode {
            context.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
        }
        let mut selected = false;
        let mut dismissed = false;
        egui::Area::new(egui::Id::new("room-live-notice"))
            .anchor(egui::Align2::RIGHT_BOTTOM, [-14.0, -48.0])
            .order(egui::Order::Foreground)
            .movable(false)
            .show(context, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(280.0);
                    ui.add(
                        egui::Label::new(format!(
                            "{} · {} 开播了",
                            entry.target.platform.label(),
                            entry.name
                        ))
                        .truncate(),
                    );
                    ui.horizontal(|ui| {
                        selected = ui.button("查看房间").clicked();
                        dismissed = ui.button("知道了").clicked();
                        if view.notes.len() > 1 {
                            ui.weak(format!("另有 {} 条", view.notes.len() - 1));
                        }
                    });
                });
            });
        context.request_repaint_after(Duration::from_secs(1));
        if selected || dismissed {
            view.notes.pop_front();
        }
        if selected {
            self.favorite_view.search.clear();
            self.favorite_view.group = None;
            self.favorite_view.starred_only = false;
            self.fill_room(&entry.name, &entry.target);
        }
    }
}

fn option<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    title: &str,
    value: &mut Option<T>,
    choices: &[(T, &str)],
) {
    let current = choices
        .iter()
        .find(|(item, _)| Some(*item) == *value)
        .map_or("跟随首页", |(_, label)| *label);
    ui.label(title);
    egui::ComboBox::from_id_salt(title)
        .selected_text(current)
        .width(174.0)
        .show_ui(ui, |ui| {
            ui.selectable_value(value, None, "跟随首页");
            for &(item, label) in choices {
                ui.selectable_value(value, Some(item), label);
            }
        });
    ui.end_row();
}

impl RoomEditor {
    fn load_devices(&mut self, app: &Launcher, context: &egui::Context) {
        #[cfg(windows)]
        {
            let Ok(path) = playback::find_player(Player::Mpv, &app.snapshot.settings) else {
                self.devices_message = Some("请先到播放器页配置 mpv。".to_owned());
                return;
            };
            let (sender, receiver) = mpsc::sync_channel(1);
            let ctx = context.clone();
            if app.file_jobs.submit(move || {
                let result = crate::mpv_audio::list_devices(&path)
                    .map_err(|_| "读取失败，请检查 mpv 和音频设备后重试。".to_owned());
                let _ = sender.send(result);
                ctx.request_repaint();
            }) {
                self.devices_rx = Some(receiver);
                self.devices_message = None;
            } else {
                self.devices_message = Some("正在处理其他文件，请稍后重试。".to_owned());
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (app, context);
            self.devices_message = Some("设备选择仅适用于 Windows。".to_owned());
        }
    }

    fn poll_devices(&mut self) {
        let Some(rx) = &self.devices_rx else { return };
        match rx.try_recv() {
            Ok(Ok(devices)) => self.devices = devices,
            Ok(Err(message)) => self.devices_message = Some(message),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.devices_message = Some("枚举设备已取消。".to_owned())
            }
            Err(mpsc::TryRecvError::Empty) => return,
        }
        self.devices_rx = None;
    }

    fn fields(&mut self, ui: &mut egui::Ui, app: &Launcher) -> bool {
        let draft = &mut self.edit.draft;
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut draft.starred, "特别关注（置顶）");
            ui.checkbox(&mut draft.notify, "开播提醒").on_hover_text(
                "聚播运行时在应用内提醒。从下播或重播转为直播才触发，5 分钟内去重。",
            );
        });
        if !self.edit.was_favorite {
            ui.small("可先保存播放偏好。关注、分组和开播提醒在加入收藏后生效。");
        }
        ui.horizontal(|ui| {
            ui.label("分组");
            ui.add(
                egui::TextEdit::singleline(&mut draft.group)
                    .desired_width((ui.available_width() - 108.0).max(96.0))
                    .char_limit(room_profiles::GROUP_LIMIT)
                    .hint_text("留空为未分组"),
            );
            egui::ComboBox::from_id_salt("room-group-selection")
                .width(88.0)
                .selected_text("选已有组")
                .height(180.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut draft.group, String::new(), "未分组");
                    for name in &app.snapshot.room_profiles.groups {
                        ui.selectable_value(&mut draft.group, name.clone(), name);
                    }
                });
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong("播放偏好");
            if ui
                .button("恢复全局播放设置")
                .on_hover_text("保留特别关注、开播提醒和分组，保存后生效。")
                .clicked()
            {
                draft.playback = RoomPlayback::default();
            }
        });
        let play = &mut draft.playback;
        let mut refresh = false;
        egui::Grid::new("favorite-room-playback")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                option(
                    ui,
                    "播放器",
                    &mut play.player,
                    &[(Player::Mpv, "mpv"), (Player::PotPlayer, "PotPlayer")],
                );
                option(
                    ui,
                    "画质",
                    &mut play.quality,
                    &[
                        (Quality::Best, "原画优先"),
                        (Quality::High, "高画质"),
                        (Quality::Low, "流畅"),
                    ],
                );
                option(
                    ui,
                    "弹幕",
                    &mut play.danmaku,
                    &[
                        (RoomChat::On, "开启"),
                        (RoomChat::Off, "关闭"),
                        (RoomChat::Master, "跟随弹幕总开关"),
                    ],
                );
                option(
                    ui,
                    "SC 样式",
                    &mut play.sc_mode,
                    &[
                        (ScMode::Full, "完整卡片"),
                        (ScMode::Compact, "紧凑模式"),
                        (ScMode::Badge, "角标模式"),
                        (ScMode::Off, "关闭"),
                    ],
                );
                option(
                    ui,
                    "mpv 缓冲",
                    &mut play.buffer,
                    &BufferMode::ALL.map(|mode| (mode, mode.label())),
                );
                option(
                    ui,
                    "mpv 增强",
                    &mut play.enhancement,
                    &[
                        (RoomEnhancement::Off, "无"),
                        (RoomEnhancement::Light, "轻度"),
                        (RoomEnhancement::High, "高质量"),
                        (RoomEnhancement::Economical, "多开省资源"),
                    ],
                );
                ui.label("mpv 输出");
                ui.horizontal(|ui| {
                    let label = match &play.audio_device {
                        None => "跟随首页",
                        Some(id) => self
                            .devices
                            .iter()
                            .find(|(item, _)| item.eq_ignore_ascii_case(id))
                            .map_or(
                                if self.devices.is_empty() {
                                    "已指定（读取可查看）"
                                } else {
                                    "设备不在线"
                                },
                                |(_, label)| label.as_str(),
                            ),
                    };
                    egui::ComboBox::from_id_salt("room-output")
                        .width(174.0)
                        .truncate()
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut play.audio_device, None, "跟随首页");
                            for (index, (id, label)) in self.devices.iter().enumerate() {
                                ui.selectable_value(
                                    &mut play.audio_device,
                                    Some(id.clone()),
                                    format!("{} · {}", index + 1, label),
                                );
                            }
                        });
                    refresh = ui
                        .add_enabled(
                            self.devices_rx.is_none(),
                            egui::Button::new(if self.devices_rx.is_some() {
                                "读取中"
                            } else {
                                "读取设备"
                            }),
                        )
                        .clicked();
                });
                ui.end_row();
            });
        if let Some(message) = &self.devices_message {
            ui.colored_label(app.palette().danger, message);
        }
        if play.audio_device.is_some() {
            ui.small("指定设备离线时沿用首页输出。冲突时保留已有的 mpv 高级输出参数。");
        }
        if play.buffer == Some(BufferMode::FollowLive) {
            ui.small("本房间使用 mpv 中转时可自动追赶，可能跳过几秒画面或短暂加速。");
        }
        let (target, player, settings) = play.apply(
            app.panel_quality(self.edit.favorite.target.clone()),
            Player::Mpv,
            None,
            app.launch_settings(),
            &app.snapshot.settings,
        );
        let summary = format!(
            "{} · {} · {}{}",
            if player == Player::Mpv {
                "mpv"
            } else {
                "PotPlayer"
            },
            match target.quality {
                Quality::Best => "原画优先",
                Quality::High => "高画质",
                Quality::Low => "流畅",
            },
            if settings.auto_start && settings.overlay.enabled {
                "弹幕开启"
            } else {
                "弹幕关闭"
            },
            if player == Player::Mpv {
                format!(" · {}", settings.playback.buffer_mode.label())
            } else {
                String::new()
            }
        );
        ui.label(summary);
        ui.small("双击或回车按偏好播放。临时沿用首页选项可先恢复全局，再点「仅这次播放」。");
        refresh
    }
}
