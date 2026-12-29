//! 我的收藏 page: the original launch card, the 3-column room card grid and the
//! "正在观看 / 最近打开" column.
//!
//! Geometry follows LayoutWorkbenchFavorites / WorkbenchRoomBrowser from the C#
//! workbench. The launch card is a compressed version of the Rust preview's old
//! "开始看直播" page, so no separate play page is needed.

use super::*;
use crate::core::{BufferMode, Player, Quality, ScMode, Settings};
use crate::sessions::SessionPhase;

const CARD_HEIGHT: f32 = 142.0;
const CARD_COVER: f32 = 58.0;
const CARD_INSET: f32 = 2.0;
const CARD_GAP: f32 = 10.0;
const CARD_RADIUS: f32 = 11.0;
const CARD_INNER: f32 = 10.0;
const HOME_SIDE_WIDTH: f32 = 992.0;
const HOME_STACK_HEIGHT: f32 = 190.0;

const SC_ITEMS: [&str; 4] = ["完整卡片", "紧凑模式", "角标模式", "关闭"];

fn favorites_heading(platform: Platform, count: usize, tight: bool) -> String {
    if tight {
        format!("{} · {count} 个收藏", platform.label())
    } else {
        format!("{} 收藏 {count} 个 · 本地收藏", platform.label())
    }
}

impl Launcher {
    pub(super) fn change_quick_sc(&mut self, mode: ScMode) {
        if mode != self.overlay_draft.sc_mode && self.send_store(StoreAction::SaveScMode(mode)) {
            self.quick_sc_pending = Some(mode);
            self.overlay_draft.sc_mode = mode;
        }
    }

    /// Launch settings for this playback: the two "本次" overrides (buffer,
    /// danmaku on/off) are applied on top of the saved preferences.
    pub(crate) fn launch_settings(&self) -> Settings {
        let mut settings = self.snapshot.settings.clone();
        settings.playback.buffer_mode = self.launch_buffer_mode();
        settings.playback.enhancement = self.playback_draft.enhancement;
        settings.playback.economical_render = self.launch_economical;
        settings.playback.pot_resume = self.launch_pot_resume;
        settings.overlay.sc_mode = self.overlay_draft.sc_mode;
        match self.launch_danmaku {
            1 => {
                settings.auto_start = true;
                settings.overlay.enabled = true;
            }
            2 => settings.overlay.enabled = false,
            _ => {}
        }
        settings
    }

    fn launch_with(&mut self, player: Option<Player>, context: &egui::Context) {
        if self.start_favorite_share(context) {
            return;
        }
        match self.current_target() {
            Ok(target) => self.start_room(target, Player::Mpv, player, context),
            Err(error) => {
                let message =
                    room_input_hint(&self.room_input, self.platform, &format!("{error:#}"));
                self.set_status(message, true);
            }
        }
    }

    fn fill_favorite(&mut self, entry: &Favorite) {
        let original = self.platform;
        self.fill_room(&entry.name, &entry.target);
        if self.favorite_view.platform.is_none() && original != entry.target.platform {
            // In the aggregate grid keep the user's default for the next bare
            // number. The platform prefix binds the currently selected room.
            self.platform = original;
            self.room_input = entry.target.to_string();
        }
    }

    fn select_favorite_platform(&mut self, selected: Option<Platform>) {
        self.favorite_view.platform = selected;
        if let Some(platform) = selected {
            // Never reinterpret an auto-filled room on a different site. A
            // hand-entered number, on the other hand, can be retargeted.
            if self
                .favorite_view
                .filled_platform
                .is_some_and(|source| source != platform)
            {
                self.favorite_view.filled_platform = None;
                self.favorite_selected = None;
                self.room_input.clear();
            }
            if self.platform != platform {
                self.cancel_favorite_share();
                self.platform = platform;
            }
        }
    }

    fn cancel_newest_launch(&mut self) {
        let cancellable = self
            .sessions
            .snapshots()
            .iter()
            .find(|session| session.phase.can_cancel())
            .map(|session| session.id.clone());
        if let Some(id) = cancellable {
            match self.sessions.cancel_start(&id) {
                Ok(()) => self.set_status("正在取消启动…", false),
                Err(error) => self.set_status(error.to_string(), true),
            }
        } else {
            self.set_status("当前没有可取消的启动。", false);
        }
    }

    /// "格式说明" dialog: the full room-input help, opened from the launch card.
    /// A centred dialog is used because the footer status line was both far from
    /// the click target and identical to text the user may already have seen.
    pub(super) fn format_help_dialog(&mut self, context: &egui::Context) {
        if !self.format_help_open {
            return;
        }
        let mut close = false;
        egui::Window::new("房间输入格式说明")
            .id(egui::Id::new("favorites-format-help"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_width(560.0)
            .show(context, |ui| {
                ui.set_max_width(560.0);
                ui.label(RichText::new(room_format_help_text()).size(13.0));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("关闭").clicked() {
                        close = true;
                    }
                });
                if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
            });
        if close {
            self.format_help_open = false;
        }
    }

    pub(super) fn favorites_page(
        &mut self,
        ui: &mut Ui,
        host: Rect,
        context: &egui::Context,
        pal: &Pal,
    ) {
        if let Some(mut entry) = self.favorite_editor.take() {
            let mut finished = false;
            egui::Window::new("加入收藏")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(context, |ui| {
                    ui.label(format!("{} 的收藏名称", entry.target));
                    ui.text_edit_singleline(&mut entry.name);
                    let valid = !entry.name.trim().is_empty()
                        && entry.name.trim().chars().count() <= 256
                        && !entry.name.trim().chars().any(char::is_control);
                    ui.horizontal(|ui| {
                        if ui.add_enabled(valid, egui::Button::new("保存")).clicked() {
                            self.send_store(StoreAction::AddFavorite(
                                entry.name.trim().to_owned(),
                                entry.target.clone(),
                            ));
                            finished = true;
                        }
                        if ui.button("取消").clicked()
                            || ui.input(|i| i.key_pressed(egui::Key::Escape))
                        {
                            finished = true;
                        }
                    });
                });
            if !finished {
                self.favorite_editor = Some(entry);
            }
        }
        // Deletion is a two-step action: the dialog defaults to cancel (Escape and
        // the first button both cancel) and a successful delete leaves a short
        // undo entry instead of making the user re-enter the room.
        if let Some(entry) = self.favorite_delete_confirm.clone() {
            let mut cancel = false;
            egui::Window::new("删除收藏确认")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(context, |ui| {
                    ui.label(format!(
                        "确认删除“{}”？此操作不会停止正在播放的会话。",
                        entry.name
                    ));
                    let escape = ui.input(|input| input.key_pressed(egui::Key::Escape));
                    ui.horizontal(|ui| {
                        if ui.button("取消（默认）").clicked() {
                            cancel = true;
                        }
                        if ui
                            .add_enabled(self.storage_pending == 0, egui::Button::new("确认删除"))
                            .clicked()
                            && !escape
                            && self.send_store(StoreAction::RemoveFavorite(entry.clone()))
                        {
                            self.set_status("正在移除收藏…", false);
                            cancel = true;
                        }
                    });
                    if escape {
                        cancel = true;
                    }
                });
            if cancel {
                self.favorite_delete_confirm = None;
            }
        }
        if let Some((entry, removed_at)) = self.favorite_undo.clone() {
            if removed_at.elapsed() < std::time::Duration::from_secs(20) {
                egui::Window::new("已删除收藏")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::RIGHT_BOTTOM, egui::Vec2::new(-18.0, -18.0))
                    .show(context, |ui| {
                        ui.label(format!("已删除“{}”。", entry.name));
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    self.storage_pending == 0,
                                    egui::Button::new("撤销删除"),
                                )
                                .clicked()
                                && self.send_store(StoreAction::RestoreFavorite(entry.clone()))
                            {
                                self.set_status("正在恢复收藏…", false);
                            }
                            if ui.button("关闭").clicked() {
                                self.favorite_undo = None;
                            }
                        });
                    });
                // Keep the undo window's auto-expiry visible without a busy loop.
                context.request_repaint_after(std::time::Duration::from_millis(500));
            } else {
                self.favorite_undo = None;
            }
        }

        let compact = host.height() < 570.0 || host.width() < 810.0;
        if compact || host.width() < HOME_SIDE_WIDTH {
            let mut area = child(ui, host);
            scroll_area(&mut area, "favorites-page", |ui| {
                let page =
                    Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), host.height()));
                let bottom = self.favorites_body(ui, page, context, pal, compact);
                ui.allocate_space(vec2(page.width(), bottom - page.top()));
            });
        } else {
            self.favorites_body(ui, host, context, pal, false);
        }
    }

    fn favorites_body(
        &mut self,
        ui: &mut Ui,
        host: Rect,
        context: &egui::Context,
        pal: &Pal,
        short: bool,
    ) -> f32 {
        let width = host.width();
        let height = host.height();
        let pad = 16.0;
        let gap = 8.0;
        let inner = width - pad * 2.0;
        let mut y = 8.0;
        // ---- launch card -------------------------------------------------
        let tab_gap = if inner < 700.0 { 3.0 } else { 6.0 };
        let tab_count = (Platform::ALL.len() + 1) as f32;
        let gaps = (tab_count - 1.0) * tab_gap;
        let tab_width = ((inner - 198.0 - gaps) / tab_count).clamp(40.0, 72.0);
        let launch_origin = host.min;
        // The card is taller than the first rows, so its background is painted
        // first: the launch card height is deterministic (copied from the C#
        // LayoutWorkbenchFavorites maths) and every child paints on top.
        let compact_options = height < 470.0;
        let folded = compact_options && !self.favorite_view.expand_short_options;
        let launch_height = launch_card_height(inner, compact_guess(inner), folded);
        let launch_card = Rect::from_min_size(launch_origin, vec2(width, launch_height));
        rounded(ui.painter(), launch_card, 10.0, pal.card);
        rounded_stroke(
            ui.painter(),
            launch_card,
            10.0,
            Stroke::new(1.0_f32, pal.border),
        );
        let strip_rect = Rect::from_min_size(
            launch_origin + vec2(pad - 3.0, y - 3.0),
            vec2(tab_count * tab_width + gaps + 6.0, 36.0),
        );
        rounded(ui.painter(), strip_rect, 9.0, pal.hover);
        let mut tabs_x = pad;
        let selected = self.favorite_view.platform;
        for scope in std::iter::once(None).chain(Platform::ALL.map(Some)) {
            let pill_rect =
                Rect::from_min_size(launch_origin + vec2(tabs_x, y), vec2(tab_width, 30.0));
            let response = pill(
                ui,
                pill_rect,
                scope.map_or("全部", Platform::label),
                selected == scope,
                pal,
                true,
            );
            if clicked_in_place(&response) && scope != selected {
                self.select_favorite_platform(scope);
                context.request_repaint();
            }
            if scope.is_none() {
                response.on_hover_text(format!(
                    "显示四个平台的收藏。只输房号时使用{}，链接自动识别平台。",
                    self.platform.label()
                ));
            }
            tabs_x += tab_width + tab_gap;
        }
        let help_rect = Rect::from_min_size(
            launch_origin + vec2(width - pad - 88.0, y),
            vec2(88.0, 30.0),
        );
        let room_rect = Rect::from_min_size(help_rect.min - vec2(98.0, 0.0), vec2(92.0, 30.0));
        let input_target = self.current_target().ok();
        let hint_left = strip_rect.right() + 12.0;
        let hint_width = room_rect.left() - hint_left - gap;
        if hint_width >= 134.0 {
            let text = if self.is_favorite_share() {
                "分享链接将自动识别平台".to_owned()
            } else if let Some(target) = &input_target
                && target.platform != self.platform
            {
                format!("已识别为{}房间", target.platform.label())
            } else if input_target.is_some() && self.favorite_view.platform.is_none() {
                format!("按{}房号打开", self.platform.label())
            } else {
                String::new()
            };
            hint(
                ui,
                Rect::from_min_size(pos2(hint_left, room_rect.top()), vec2(hint_width, 30.0)),
                &text,
                pal,
            );
        }
        if button(
            ui,
            room_rect,
            "房间设置",
            Btn::Secondary,
            pal,
            input_target.is_some(),
        )
        .on_hover_text("输入有效房间号或先选中收藏，可在此设置默认播放器和画质。")
        .clicked()
            && let Some(target) = input_target
        {
            let entry = self
                .snapshot
                .favorites
                .iter()
                .find(|entry| crate::core::same_room(&entry.target, &target))
                .cloned()
                .unwrap_or_else(|| Favorite {
                    name: "未收藏".into(),
                    target,
                });
            self.open_room_settings(entry);
            context.request_repaint();
        }
        // The footer status line is easy to miss from the launch card, so a
        // click opens the full help dialog instead of only writing one line.
        if link(ui, help_rect, "格式说明", pal)
            .on_hover_text("查看支持的房间号 / 链接 / 平台:房间写法")
            .clicked()
        {
            self.format_help_open = true;
        }
        y += 30.0 + 8.0;
        let compact = inner < 700.0;
        let input_rect;
        let mpv_rect;
        let pot_rect;
        let cancel_rect;
        let cancel_width = 88.0;
        if !compact {
            let pot_width = 160.0;
            let mpv_width = 155.0;
            let input_width = (inner - mpv_width - pot_width - cancel_width - gap * 3.0).max(120.0);
            input_rect = Rect::from_min_size(launch_origin + vec2(pad, y), vec2(input_width, 38.0));
            mpv_rect = Rect::from_min_size(
                pos2(input_rect.right() + gap, input_rect.top()),
                vec2(mpv_width, 38.0),
            );
            pot_rect = Rect::from_min_size(
                pos2(mpv_rect.right() + gap, input_rect.top()),
                vec2(pot_width, 38.0),
            );
            cancel_rect = Rect::from_min_size(
                pos2(pot_rect.right() + gap, input_rect.top()),
                vec2(cancel_width, 38.0),
            );
            y += 38.0 + 10.0;
        } else {
            input_rect = Rect::from_min_size(launch_origin + vec2(pad, y), vec2(inner, 36.0));
            y += 36.0 + 6.0;
            let play_width = ((inner - gap * 2.0 - cancel_width) / 2.0).max(110.0);
            mpv_rect = Rect::from_min_size(launch_origin + vec2(pad, y), vec2(play_width, 32.0));
            pot_rect = Rect::from_min_size(
                pos2(mpv_rect.right() + gap, mpv_rect.top()),
                vec2(play_width, 32.0),
            );
            cancel_rect = Rect::from_min_size(
                pos2(pot_rect.right() + gap, mpv_rect.top()),
                vec2(cancel_width, 32.0),
            );
            y += 32.0 + 10.0;
        }
        let input_response = workbench_input(
            ui,
            input_rect,
            &mut self.room_input,
            &format!(
                "房间号（默认{}）、直播链接或分享文案",
                self.platform.label()
            ),
            pal,
            true,
        );
        if input_response.changed() {
            self.cancel_favorite_share();
            self.favorite_view.filled_platform = None;
            self.favorite_selected = None;
        }
        if !folded {
            let labels = ["画质：", "mpv 缓冲：", "弹幕：", "SC：", "画质增强"];
            let scopes = ["本次", "本次", "本次", "保存 / 实时", "保存 / mpv"];
            let columns = if inner >= 680.0 {
                5
            } else if inner >= 420.0 {
                3
            } else {
                2
            };
            let column_gap = 10.0;
            let cell = (inner - column_gap * (columns as f32 - 1.0)) / columns as f32;
            let label_height = 14.0;
            let combo_height = 27.0;
            let mut combos: Vec<(Rect, Rect, Rect)> = Vec::new();
            for index in 0..5 {
                let row = index / columns;
                let column = index % columns;
                let left = pad + column as f32 * (cell + column_gap);
                let top = y + row as f32 * (label_height + 3.0 + combo_height + 8.0);
                let scope_font = font(10.0);
                let scope_width =
                    (cell / 2.0).min(measure(ui.painter(), scopes[index], &scope_font) + 4.0);
                let scope_rect = Rect::from_min_size(
                    launch_origin + vec2(left + cell - scope_width, top),
                    vec2(scope_width, label_height),
                );
                let label_rect = Rect::from_min_size(
                    launch_origin + vec2(left, top),
                    vec2((cell - scope_width - 4.0).max(40.0), label_height),
                );
                field_label(ui, label_rect, labels[index], None, pal);
                text_in(
                    ui.painter(),
                    scope_rect,
                    scopes[index],
                    scope_font,
                    pal.text_secondary,
                    Align2::RIGHT_CENTER,
                );
                let combo_rect = Rect::from_min_size(
                    launch_origin + vec2(left, top + label_height + 3.0),
                    vec2(cell, combo_height),
                );
                combos.push((label_rect, combo_rect, scope_rect));
            }
            let rows = 5_usize.div_ceil(columns);
            y +=
                rows as f32 * (label_height + 3.0 + combo_height) + (rows as f32 - 1.0) * 8.0 + 6.0;
            // Quality / buffer / danmaku / SC / enhancement dropdowns.
            let mut quality = match self.quality {
                Quality::Best => 0,
                Quality::High => 1,
                Quality::Low => 2,
            };
            if dropdown(
                ui,
                combos[0].1,
                "launch-quality",
                &mut quality,
                &QUALITY_ITEMS,
                pal,
            )
            .changed()
            {
                self.quality = [Quality::Best, Quality::High, Quality::Low][quality];
                self.favorite_view.explicit_quality = Some(self.quality);
            }
            let mut buffer = self.launch_buffer_mode().index();
            if dropdown(
                ui,
                combos[1].1,
                "launch-buffer",
                &mut buffer,
                &BufferMode::ALL.map(BufferMode::label),
                pal,
            )
            .on_hover_text(BufferMode::HELP)
            .changed()
            {
                self.launch_buffer = Some(BufferMode::ALL[buffer]);
            }
            let mut danmaku = self.launch_danmaku.min(2) as usize;
            if dropdown(
                ui,
                combos[2].1,
                "launch-danmaku",
                &mut danmaku,
                &DANMAKU_ITEMS,
                pal,
            )
            .changed()
            {
                self.launch_danmaku = danmaku.min(2) as u8;
            }
            let sc_items = SC_ITEMS;
            let mut sc = match self.overlay_draft.sc_mode {
                ScMode::Full => 0,
                ScMode::Compact => 1,
                ScMode::Badge => 2,
                ScMode::Off => 3,
            };
            if dropdown(ui, combos[3].1, "launch-sc", &mut sc, &sc_items, pal).changed() {
                let mode = [ScMode::Full, ScMode::Compact, ScMode::Badge, ScMode::Off][sc];
                self.change_quick_sc(mode);
            }
            self.enhancement_dropdown(ui, combos[4].1, "launch-enhance", pal);
        }
        let note_height = 24.0_f32.max(18.0);
        let mut hint_rect = Rect::from_min_size(
            launch_origin + vec2(pad, y),
            vec2((inner - 140.0).max(100.0), note_height),
        );
        if compact_options {
            let toggle = Rect::from_min_size(hint_rect.min, vec2(114.0, note_height));
            if button(
                ui,
                toggle,
                if folded {
                    "展开播放选项"
                } else {
                    "收起播放选项"
                },
                Btn::Secondary,
                pal,
                true,
            )
            .clicked()
            {
                self.favorite_view.expand_short_options = folded;
                context.request_repaint();
            }
            hint_rect.min.x += 122.0;
        }
        if self.snapshot.settings.mpv.is_none() && self.snapshot.settings.potplayer.is_none() {
            let browse = Rect::from_min_size(hint_rect.min, vec2(118.0, note_height));
            let detect = browse.translate(vec2(126.0, 0.0));
            if link(ui, browse, "选择播放器…", pal).clicked() {
                self.show_page(Page::Players);
            }
            if link(ui, detect, "自动查找播放器", pal).clicked() {
                self.show_page(Page::Players);
                self.player_edit = Player::Mpv;
                self.discover_tool(file_dialog::ToolKind::Mpv, context);
                if self.tool_choices.is_empty()
                    && !self.tool_setup_busy
                    && self.storage_pending == 0
                {
                    self.player_edit = Player::PotPlayer;
                    self.discover_tool(file_dialog::ToolKind::PotPlayer, context);
                }
            }
        } else {
            let room = self
                .current_target()
                .ok()
                .and_then(|t| self.snapshot.room_profiles.get(&t))
                .filter(|p| p.playback != Default::default());
            hint(
                ui,
                hint_rect,
                if room.is_some() {
                    "房间偏好优先，可在房间设置中调整。"
                } else if compact_options {
                    "画质、缓冲、弹幕和增强"
                } else if self.launch_buffer == Some(BufferMode::FollowLive) {
                    "跟紧直播时，mpv 中转可跳过旧画面或短暂加速。"
                } else if self.launch_economical {
                    "mpv 多开省资源仅本次运行有效。"
                } else {
                    "画质、缓冲、弹幕用于本次播放。SC 和增强会保存。"
                },
                pal,
            );
            let settings_rect = Rect::from_min_size(
                launch_origin + vec2(width - pad - 104.0, y + (note_height - 24.0) / 2.0),
                vec2(104.0, 24.0),
            );
            if link(ui, settings_rect, "弹幕设置…", pal).clicked() {
                self.show_page(Page::Danmaku);
            }
        }
        let launch_bottom = y + note_height + 8.0;
        debug_assert!((launch_bottom - launch_height).abs() < 0.5);
        // Launch buttons (painted after the card so they stay visible).
        let enter_pot = self.current_target().ok().is_some_and(|target| {
            self.snapshot
                .room_profiles
                .get(&target)
                .is_some_and(|p| p.playback.player == Some(Player::PotPlayer))
        });
        if button(
            ui,
            mpv_rect,
            if self.is_favorite_share() {
                "解析分享（回车）"
            } else if enter_pot || self.current_target().is_err() {
                "用 mpv 打开"
            } else {
                "用 mpv 打开（回车）"
            },
            Btn::Primary,
            pal,
            self.storage_pending == 0,
        )
        .clicked()
        {
            self.launch_with(Some(Player::Mpv), context);
        }
        if button(
            ui,
            pot_rect,
            if enter_pot {
                "PotPlayer（回车）"
            } else {
                "用 PotPlayer 打开"
            },
            Btn::Secondary,
            pal,
            self.storage_pending == 0,
        )
        .clicked()
        {
            self.launch_with(Some(Player::PotPlayer), context);
        }
        if button(
            ui,
            cancel_rect,
            "取消启动",
            Btn::Secondary,
            pal,
            self.playing,
        )
        .clicked()
        {
            self.cancel_newest_launch();
        }
        // ---- favourites section header ----------------------------------
        y = launch_bottom + 12.0;
        self.favorite_filters(
            ui,
            Rect::from_min_size(host.min + vec2(0.0, y + 36.0), vec2(width, 30.0)),
            pal,
        );
        let platform_favorites = self.filtered_favorite_indices();
        // Four toolbar buttons need a compact row on the narrow window, so the
        // action row geometry is computed before the heading is drawn.
        let tight = width < 760.0;
        let action_width = if tight { 80.0 } else { 104.0 };
        let action_gap = 6.0;
        let action_span = action_width * 4.0 + action_gap * 3.0;
        let first_action = width - action_span;
        let heading = if let Some(platform) = self.favorite_view.platform {
            favorites_heading(platform, platform_favorites.len(), tight)
        } else {
            format!("全部 · {} 个收藏", platform_favorites.len())
        };
        section_header(
            ui,
            Rect::from_min_size(
                host.min + vec2(0.0, y),
                vec2((first_action - 10.0).max(80.0), 30.0),
            ),
            &heading,
            pal,
        );
        // Import / export sit next to the favourite actions like the original
        // data page; both use the native file dialogs.
        let import_rect =
            Rect::from_min_size(host.min + vec2(first_action, y), vec2(action_width, 30.0));
        if button(
            ui,
            import_rect,
            if tight { "导入" } else { "导入收藏" },
            Btn::Secondary,
            pal,
            self.storage_pending == 0,
        )
        .clicked()
        {
            self.import_favorites_dialog();
        }
        let export_rect = Rect::from_min_size(
            host.min + vec2(first_action + action_width + action_gap, y),
            vec2(action_width, 30.0),
        );
        if button(
            ui,
            export_rect,
            if tight { "导出" } else { "导出收藏" },
            Btn::Secondary,
            pal,
            !self.favorites_export_pending
                && (!self.snapshot.favorites.is_empty() || self.storage_pending > 0),
        )
        .clicked()
        {
            self.transfer = Some(crate::gui::transfer::Dialog::Export(
                crate::core::transfer::Options::preferences(),
            ));
        }
        let add_rect = Rect::from_min_size(
            host.min + vec2(first_action + (action_width + action_gap) * 2.0, y),
            vec2(action_width, 30.0),
        );
        if button(
            ui,
            add_rect,
            "加入收藏",
            Btn::Secondary,
            pal,
            self.storage_pending == 0,
        )
        .clicked()
        {
            if !self.start_favorite_share(context) {
                self.add_current_favorite();
            }
        }
        let del_rect = Rect::from_min_size(
            host.min + vec2(first_action + (action_width + action_gap) * 3.0, y),
            vec2(action_width, 30.0),
        );
        let delete_enabled = self
            .favorite_selected
            .is_some_and(|index| platform_favorites.contains(&index));
        if button(
            ui,
            del_rect,
            "删除收藏",
            Btn::Secondary,
            pal,
            delete_enabled && self.storage_pending == 0,
        )
        .clicked()
            && let Some(index) = self.favorite_selected
            && let Some(entry) = self.snapshot.favorites.get(index).cloned()
        {
            self.favorite_delete_confirm = Some(entry);
        }
        y += 2.0 * (30.0 + 6.0);
        // ---- grid + home column -----------------------------------------
        let wide_tail = width >= HOME_SIDE_WIDTH;
        let home_width = if wide_tail {
            320.0_f32.min((inner / 4.0).max(280.0))
        } else {
            width
        };
        let browser_width = if wide_tail {
            width - home_width - 16.0
        } else {
            width
        };
        let hint_line = 18.0;
        let mut browser_height = CARD_INSET * 2.0 + CARD_HEIGHT;
        let available = height - y - 4.0 - hint_line - 4.0;
        if short {
            browser_height = available.clamp(96.0, 260.0);
        } else if !wide_tail {
            // Keep the stacked recent list reachable when the window is tall
            // enough for cards but too narrow for a second column.
            browser_height = browser_height.max(available - HOME_STACK_HEIGHT - 6.0);
        } else {
            browser_height = browser_height.max(available);
        }
        let browser_rect =
            Rect::from_min_size(host.min + vec2(0.0, y), vec2(browser_width, browser_height));
        if self.favorite_grid(ui, browser_rect, context, pal, &platform_favorites, short)
            && (short || !wide_tail)
        {
            // The stacked layout has a second, outer scroll area.
            ui.scroll_to_rect(browser_rect, None);
        }
        let hint_top = browser_rect.bottom() + 4.0;
        let favorites_hint = Rect::from_min_size(
            host.min + vec2(0.0, hint_top - host.min.y),
            vec2(browser_width, hint_line),
        );
        hint(
            ui,
            favorites_hint,
            if self.snapshot.room_profiles.broken {
                "房间设置文件无法读取，暂用首页选项。请点卡片「设置」重试。"
            } else if self.snapshot.favorites.len() > badges::BADGE_MAX_TRACKED {
                "收藏较多，优先刷新可见房间和开播提醒。搜索可缩小范围。"
            } else if browser_width < 610.0 {
                "双击按房间偏好打开。右键或点设置可编辑。"
            } else {
                "双击按房间偏好打开，Shift+回车用 PotPlayer。右键或点设置可编辑。"
            },
            pal,
        );
        let home_top = if wide_tail {
            y
        } else {
            favorites_hint.bottom() + 10.0 - host.min.y
        };
        let home_rect = Rect::from_min_size(
            host.min + vec2(if wide_tail { width - home_width } else { 0.0 }, home_top),
            vec2(
                home_width,
                if wide_tail {
                    browser_height
                } else {
                    HOME_STACK_HEIGHT
                },
            ),
        );
        self.home_band(ui, home_rect, context, pal);
        // ---- keyboard shortcuts -----------------------------------------
        // Use the saved player on Enter. Shift+Enter explicitly chooses PotPlayer.
        if ui.input(|input| input.key_pressed(egui::Key::Escape))
            && !self.favorite_shortcuts_blocked(context)
        {
            self.favorite_selected = None;
        }
        if let Some(shift) = ui.input(fresh_enter_shift)
            && !self.favorite_shortcuts_blocked(context)
            && (input_response.has_focus() || !context.egui_wants_keyboard_input())
            && (input_response.has_focus()
                || self
                    .favorite_selected
                    .is_none_or(|i| platform_favorites.contains(&i)))
        {
            self.launch_with(shift.then_some(Player::PotPlayer), context);
        }
        home_rect.bottom().max(favorites_hint.bottom())
    }

    fn favorite_shortcuts_blocked(&self, context: &egui::Context) -> bool {
        self.page != Page::Favorites
            || self.transfer.is_some()
            || egui::Popup::is_any_open(context)
            || self.favorite_delete_confirm.is_some()
            || self.favorite_editor.is_some()
            || self.favorite_view.editing()
            || self.favorite_view.filter_focused
            || self.format_help_open
            || self.favorite_share.is_some()
            || self.player_setup_for_room.is_some()
    }

    /// Resolve arrow keys against the sorted, visible grid before handling Enter.
    fn navigate_favorites(
        &mut self,
        ui: &Ui,
        favorites: &[usize],
        columns: usize,
    ) -> Option<usize> {
        if favorites.is_empty()
            || ui.ctx().egui_wants_keyboard_input()
            || self.favorite_shortcuts_blocked(ui.ctx())
        {
            return None;
        }
        let arrows = ui.input(room_arrows);
        if arrows.is_empty() {
            return None;
        }
        let mut current = self
            .favorite_selected
            .and_then(|selected| favorites.iter().position(|&index| index == selected));
        for direction in arrows {
            current = Some(current.map_or(0, |position| match direction {
                egui::Key::ArrowUp => position.saturating_sub(columns),
                egui::Key::ArrowDown => (position + columns).min(favorites.len() - 1),
                egui::Key::ArrowLeft => position.saturating_sub(1),
                _ => (position + 1).min(favorites.len() - 1),
            }));
        }
        let position = current?;
        let entry = self.snapshot.favorites[favorites[position]].clone();
        self.fill_favorite(&entry);
        Some(position)
    }

    /// 3-column card grid (WorkbenchRoomBrowser with Cards=true).
    fn favorite_grid(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        context: &egui::Context,
        pal: &Pal,
        favorites: &[usize],
        compact_rows: bool,
    ) -> bool {
        let painter = ui.painter();
        rounded(painter, rect, 0.0, pal.surface);
        let mut area = child(ui, rect);
        let mut action: Option<(usize, Option<Player>)> = None;
        let mut configure = None;
        let watching: BTreeSet<String> = self
            .sessions
            .snapshots()
            .into_iter()
            .filter(|session| session.phase == SessionPhase::Playing)
            .map(|session| badges::room_key(&session.target))
            .collect();
        let mut reveal = None;
        let grid_id = self
            .favorite_view
            .platform
            .map_or("favorites-grid", Platform::label);
        scroll_area(&mut area, grid_id, |ui| {
            let client_width = ui.available_width();
            let inset = CARD_INSET;
            let gap = CARD_GAP;
            let available = (client_width - inset * 2.0).max(1.0);
            let columns = if compact_rows {
                1
            } else if available >= 660.0 {
                3
            } else if available >= 420.0 {
                2
            } else {
                1
            };
            reveal = self.navigate_favorites(ui, favorites, columns);
            // The entire set remains navigable. Build widgets for the viewport
            // plus one adjacent row on each side for keyboard focus traversal.
            let rows = favorites.len().div_ceil(columns);
            let origin = ui.cursor().min;
            let (offset, height, pitch) = if compact_rows {
                (0.0, 32.0, 36.0)
            } else {
                (inset, CARD_HEIGHT, CARD_HEIGHT + gap)
            };
            let row_at = |y: f32| ((y - origin.y - offset) / pitch).floor().max(0.0) as usize;
            let first = row_at(ui.clip_rect().top()).saturating_sub(1).min(rows);
            let end = row_at(ui.clip_rect().bottom())
                .saturating_add(2)
                .clamp(first, rows);
            let row_rect = |row: usize| {
                Rect::from_min_size(
                    origin + vec2(0.0, offset + row as f32 * pitch),
                    vec2(client_width, height),
                )
            };
            if let Some(position) = reveal {
                ui.scroll_to_rect(row_rect(position / columns), None);
            }
            if compact_rows && !favorites.is_empty() {
                for position in first..end {
                    let index = favorites[position];
                    let entry = self.snapshot.favorites[index].clone();
                    let (name, target) = (&entry.name, &entry.target);
                    let rect = row_rect(position);
                    if ui.is_rect_visible(rect) {
                        self.track_visible_badge(target);
                    }
                    let id = ui
                        .id()
                        .with(("favorite-row", target.platform, &target.room));
                    let active = watching.contains(&badges::room_key(target));
                    let starred = self
                        .snapshot
                        .room_profiles
                        .get(target)
                        .is_some_and(|p| p.starred);
                    let state = if active {
                        "观看中"
                    } else {
                        self.badge_label(target).unwrap_or("待确认")
                    };
                    let updated = self.favorite_update_text(target);
                    let mut row = ui.new_child(egui::UiBuilder::new().id(id).max_rect(rect));
                    row.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let selected = self.favorite_selected == Some(index);
                        let response = ui.add_sized(
                            [(available - 232.0).max(48.0), 32.0],
                            egui::Button::selectable(
                                selected,
                                format!(
                                    "{}{name} · {} · {state}  {updated}",
                                    if starred { "★ " } else { "" },
                                    target.platform.label()
                                ),
                            )
                            .truncate(),
                        );
                        if let Some(note) =
                            self.badge_notes.get(&crate::gui::badges::room_key(target))
                        {
                            note.show(&response);
                        } else if response.hovered() {
                            response
                                .clone()
                                .on_hover_text(self.room_short_description(&entry, active));
                        }
                        if response.gained_focus() {
                            response.scroll_to_me(None);
                        }
                        let clicked = clicked_in_place(&response);
                        if clicked {
                            self.fill_favorite(&entry);
                        }
                        let mpv = ui.button("mpv");
                        if clicked_in_place(&mpv) {
                            action = Some((index, Some(Player::Mpv)));
                        } else if clicked && response.double_clicked() {
                            action = Some((index, None));
                        }
                        if clicked_in_place(&ui.button("PotPlayer")) {
                            action = Some((index, Some(Player::PotPlayer)));
                        }
                        let settings = ui.button("设置").on_hover_text("房间设置");
                        if clicked_in_place(&settings)
                            || (response.secondary_clicked() && response.hovered())
                        {
                            configure = Some(entry.clone());
                        }
                    });
                }
                ui.allocate_space(vec2(client_width, rows as f32 * pitch));
                return;
            }
            let card_width = ((available - (columns as f32 - 1.0) * gap) / columns as f32).max(1.0);
            let content_height = if rows == 0 {
                0.0
            } else {
                inset * 2.0 + rows as f32 * CARD_HEIGHT + (rows as f32 - 1.0) * gap
            };
            if favorites.is_empty() {
                let filtered = !self.snapshot.favorites.is_empty();
                let pending = self.favorite_view.pending_count;
                let waiting = format!("还有 {pending} 个房间状态待确认，核实后会自动显示。");
                empty_state(
                    ui,
                    Rect::from_min_size(origin, vec2(client_width, 120.0)),
                    if filtered {
                        "暂无匹配的收藏"
                    } else {
                        "还没有收藏"
                    },
                    if filtered && self.favorite_view.live_only && pending > 0 {
                        &waiting
                    } else if filtered && self.favorite_view.platform.is_some() {
                        "点上方「全部」查看其他平台，或调整筛选条件。"
                    } else if filtered {
                        "换个分组或放宽筛选条件，查询中的房间会自动更新。"
                    } else {
                        "输入房间号后可加入收藏。"
                    },
                    pal,
                );
                if filtered {
                    let area = Rect::from_min_size(
                        origin + vec2((client_width - 108.0) * 0.5, 94.0),
                        vec2(108.0, 30.0),
                    );
                    if button(ui, area, "清除筛选", Btn::Secondary, pal, true).clicked() {
                        let view = &mut self.favorite_view;
                        view.group = None;
                        view.search.clear();
                        view.starred_only = false;
                        view.live_only = false;
                        view.platform = None;
                    }
                    ui.allocate_space(vec2(client_width, 128.0));
                }
            }
            for position in first * columns..(end * columns).min(favorites.len()) {
                let favorite_index = favorites[position];
                let entry = self.snapshot.favorites[favorite_index].clone();
                let (name, target) = (&entry.name, &entry.target);
                let row = position / columns;
                let column = position % columns;
                let card = Rect::from_min_size(
                    origin
                        + vec2(
                            inset + column as f32 * (card_width + gap),
                            inset + row as f32 * (CARD_HEIGHT + gap),
                        ),
                    vec2(card_width, CARD_HEIGHT),
                );
                let id = ui
                    .id()
                    .with(("favorite-card", target.platform, &target.room));
                let response = ui.interact(card, id, Sense::click());
                if response.gained_focus() {
                    response.scroll_to_me(None);
                }
                let selected = self.favorite_selected == Some(favorite_index);
                let active = watching.contains(&badges::room_key(target));
                let badge = if active {
                    Some("观看中")
                } else {
                    self.badge_label(target)
                };
                if let Some(note) = self.badge_notes.get(&crate::gui::badges::room_key(target)) {
                    note.show(&response);
                } else if response.hovered() {
                    response
                        .clone()
                        .on_hover_text(self.room_short_description(&entry, active));
                }
                let texture = if ui.is_rect_visible(card) {
                    self.track_visible_badge(target);
                    self.avatar_texture(ui.ctx(), target.platform, &target.room, 36.0)
                } else {
                    None
                };
                self.paint_room_card(
                    ui,
                    card,
                    name,
                    target,
                    badge,
                    texture,
                    selected,
                    response.hovered(),
                    pal,
                );
                // Action buttons inside the card.
                let button_width = ((card_width - CARD_INNER * 2.0 - 8.0) / 2.0).max(1.0);
                let button_top = card.bottom() - CARD_INNER - 30.0;
                let mpv = Rect::from_min_size(
                    pos2(card.left() + CARD_INNER, button_top),
                    vec2(button_width, 30.0),
                );
                let pot = Rect::from_min_size(
                    pos2(mpv.right() + 8.0, button_top),
                    vec2(button_width, 30.0),
                );
                let choose = Rect::from_min_size(
                    pos2(
                        card.right() - CARD_INNER - 52.0,
                        card.top() + CARD_COVER - 3.0 - 22.0,
                    ),
                    vec2(52.0, 22.0),
                );
                let mpv_button = ui
                    .interact(mpv, id.with("mpv"), Sense::click())
                    .on_hover_text("用 mpv 打开");
                let pot_button = ui
                    .interact(pot, id.with("pot"), Sense::click())
                    .on_hover_text("用 PotPlayer 打开");
                let choose_button = ui
                    .interact(choose, id.with("choose"), Sense::click())
                    .on_hover_text("房间设置 · 特别关注、开播提醒与播放偏好");
                self.paint_card_button(ui, mpv, "mpv", true, pal, selected, mpv_button.hovered());
                self.paint_card_button(
                    ui,
                    pot,
                    "PotPlayer",
                    false,
                    pal,
                    selected,
                    pot_button.hovered(),
                );
                // Room preferences are per platform and room, not a row index.
                let choose_fill = if selected { pal.selection } else { pal.card };
                rounded(ui.painter(), choose, 6.0, choose_fill);
                rounded_stroke(
                    ui.painter(),
                    choose,
                    6.0,
                    Stroke::new(
                        1.0_f32,
                        if selected {
                            pal.selection_border
                        } else {
                            pal.border
                        },
                    ),
                );
                text_in(
                    ui.painter(),
                    choose,
                    "设置",
                    font(11.0),
                    if selected {
                        pal.selection_text
                    } else {
                        pal.text
                    },
                    Align2::CENTER_CENTER,
                );
                for button in [&mpv_button, &pot_button, &choose_button] {
                    focus_outline(ui, button, 6.0, pal);
                    if button.gained_focus() {
                        response.scroll_to_me(None);
                    }
                }
                focus_outline(ui, &response, CARD_RADIUS, pal);
                let clicked = clicked_in_place(&response);
                if clicked_in_place(&mpv_button) {
                    action = Some((favorite_index, Some(Player::Mpv)));
                } else if clicked_in_place(&pot_button) {
                    action = Some((favorite_index, Some(Player::PotPlayer)));
                } else if clicked_in_place(&choose_button)
                    || (response.secondary_clicked() && response.hovered())
                {
                    configure = Some(entry);
                } else if clicked && response.double_clicked() {
                    action = Some((favorite_index, None));
                } else if clicked {
                    self.fill_favorite(&entry);
                }
            }
            if content_height > 0.0 {
                ui.allocate_space(vec2(client_width, content_height));
            }
        });
        if let Some(entry) = configure {
            self.open_room_settings(entry);
            context.request_repaint();
        } else if let Some((index, player)) = action
            && let Some(target) = self
                .snapshot
                .favorites
                .get(index)
                .map(|entry| entry.target.clone())
        {
            // A failed or cancelled launch should leave Enter pointing at the
            // highlighted room, including its saved quality.
            self.fill_favorite(&self.snapshot.favorites[index].clone());
            self.start_room(target, Player::Mpv, player, context);
        }
        reveal.is_some()
    }

    fn paint_room_card(
        &self,
        ui: &mut Ui,
        card: Rect,
        name: &str,
        target: &Target,
        badge: Option<&str>,
        texture: Option<egui::TextureHandle>,
        selected: bool,
        hovered: bool,
        pal: &Pal,
    ) {
        let painter = ui.painter();
        let box_rect = card.shrink(0.5);
        rounded(
            painter,
            box_rect,
            CARD_RADIUS,
            if selected {
                pal.selection_soft
            } else {
                pal.card
            },
        );
        // Cover gradient: blend(accent, card, .55) -> blend(accent, card, .88).
        let accent = pal.platform(target.platform);
        let tone = if selected {
            pal.selection_soft
        } else {
            pal.card
        };
        let cover = Rect::from_min_size(box_rect.min, vec2(box_rect.width(), CARD_COVER));
        gradient_cover(
            painter,
            cover,
            CARD_RADIUS,
            blend(accent, tone, 0.55),
            blend(accent, tone, 0.88),
        );
        if !selected {
            rounded_stroke(
                painter,
                box_rect,
                CARD_RADIUS,
                Stroke::new(
                    1.0_f32,
                    if hovered {
                        pal.border_hover
                    } else {
                        pal.border
                    },
                ),
            );
        }
        // Avatar 36px at (14,14).
        let avatar_rect = Rect::from_min_size(card.min + vec2(14.0, 14.0), Vec2::splat(36.0));
        avatar(painter, avatar_rect, texture.as_ref(), name, pal);
        // Live state pill: 22px high, right aligned, dot + label.
        if let Some(state) = badge.map(str::trim).filter(|state| !state.is_empty()) {
            let live = matches!(state, "[播]" | "直播中" | "观看中");
            let text = match state {
                "[播]" => "直播中",
                "[休]" | "未开播" => "已下播",
                "[重播]" => "重播中",
                other => other,
            };
            let state_font = font(10.5);
            let text_width = measure(painter, text, &state_font);
            let pill_width = (text_width + 24.0)
                .max(52.0)
                .min((card.width() - CARD_INNER * 2.0 - 52.0).max(40.0));
            let state_rect = Rect::from_min_size(
                pos2(card.right() - 9.0 - pill_width, card.top() + 6.0),
                vec2(pill_width, 22.0),
            );
            rounded(painter, state_rect, 5.0, pal.card);
            let color = if live {
                pal.success
            } else {
                pal.text_secondary
            };
            painter.circle_filled(
                pos2(state_rect.left() + 10.5, state_rect.center().y),
                2.5,
                color,
            );
            text_in(
                painter,
                Rect::from_min_max(
                    pos2(state_rect.left() + 16.0, state_rect.top()),
                    state_rect.max,
                ),
                text,
                state_font,
                color,
                Align2::LEFT_CENTER,
            );
        }
        let profile = self.snapshot.room_profiles.get(target);
        let starred = profile.is_some_and(|p| p.starred);
        let group = profile.map_or("", |p| p.group.as_str());
        let badge_width = badge
            .map(|s| (measure(painter, s, &font(10.5)) + 24.0).max(52.0))
            .unwrap_or(0.0);
        let left = card.left() + 57.0;
        let top_width = (card.right() - 18.0 - badge_width - left).max(1.0);
        let flag = if starred { "★ " } else { "" };
        let caption = if group.is_empty() {
            if starred {
                "★ 关注".to_owned()
            } else {
                String::new()
            }
        } else {
            format!("{flag}{group}")
        };
        let mut tag = Rect::from_min_size(pos2(left, card.top() + 6.0), vec2(top_width, 22.0));
        if starred {
            tag.set_width(top_width.min(measure(painter, &caption, &font(10.0)) + 12.0));
            rounded(painter, tag, 5.0, pal.selection);
            tag = tag.shrink2(vec2(5.0, 0.0));
        }
        if !caption.is_empty() {
            let mut job = egui::text::LayoutJob::simple_singleline(
                caption,
                font(10.0),
                if starred {
                    pal.selection_text
                } else {
                    pal.text
                },
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(tag.width().max(1.0));
            let galley = painter.layout_job(job);
            painter.with_clip_rect(tag).galley(
                pos2(tag.left(), tag.center().y - galley.size().y / 2.0),
                galley,
                pal.text,
            );
        }
        text_in(
            painter,
            Rect::from_min_size(
                pos2(left, card.top() + 32.0),
                vec2((card.width() - 125.0).max(1.0), 22.0),
            ),
            self.favorite_update_text(target),
            font(10.0),
            pal.text_secondary,
            Align2::LEFT_CENTER,
        );
        if selected {
            let badge_rect = Rect::from_min_size(card.min + vec2(40.0, 42.0), Vec2::splat(14.0));
            painter.circle_filled(badge_rect.center(), 7.0, pal.selection);
            draw_glyph(
                painter,
                badge_rect.shrink(2.5),
                Glyph::Check,
                pal.selection_text,
                1.6,
            );
        }
        let body_top = card.top() + CARD_COVER;
        text_in(
            painter,
            Rect::from_min_size(
                pos2(card.left() + CARD_INNER, body_top + 4.0),
                vec2((card.width() - CARD_INNER * 2.0).max(0.0), 20.0),
            ),
            name,
            bold(13.0),
            pal.text,
            Align2::LEFT_CENTER,
        );
        text_in(
            painter,
            Rect::from_min_size(
                pos2(card.left() + CARD_INNER, body_top + 25.0),
                vec2((card.width() - CARD_INNER * 2.0).max(0.0), 17.0),
            ),
            format!("{} · {}", target.platform.label(), target.room),
            font(11.0),
            pal.text_secondary,
            Align2::LEFT_CENTER,
        );
        // Paint the selection ring last: the cover gradient and the inner pills
        // otherwise cover its top/right halves (the incomplete orange frame).
        if selected {
            rounded_stroke(
                painter,
                box_rect,
                CARD_RADIUS,
                Stroke::new(2.0_f32, pal.selection_border),
            );
        }
    }

    fn paint_card_button(
        &self,
        ui: &mut Ui,
        rect: Rect,
        text: &str,
        play_icon: bool,
        pal: &Pal,
        _selected: bool,
        hovered: bool,
    ) {
        let painter = ui.painter();
        let fill = if hovered { pal.hover } else { pal.card };
        rounded(painter, rect, 6.0, fill);
        rounded_stroke(
            painter,
            rect,
            6.0,
            Stroke::new(
                1.0_f32,
                if hovered {
                    pal.border_hover
                } else {
                    pal.border
                },
            ),
        );
        // The original card open buttons keep the normal text colour even when
        // the card itself is selected (only the card fill/border/check change).
        let color = pal.text;
        if play_icon {
            let icon = Rect::from_center_size(
                pos2(
                    rect.center().x - measure(painter, text, &font(11.0)) / 2.0 - 10.0,
                    rect.center().y,
                ),
                Vec2::splat(9.0),
            );
            draw_glyph(painter, icon, Glyph::Play, color, 1.0);
            text_in(
                painter,
                rect.translate(vec2(5.0, 0.0)),
                text,
                font(11.0),
                color,
                Align2::CENTER_CENTER,
            );
        } else {
            text_in(
                painter,
                rect,
                text,
                font(11.0),
                color,
                Align2::CENTER_CENTER,
            );
        }
    }

    /// "正在观看 / 最近打开": header row with the all-sessions link and a scroll
    /// list of session rows (original LayoutWorkbenchHomeBand).
    fn home_band(&mut self, ui: &mut Ui, rect: Rect, context: &egui::Context, pal: &Pal) {
        let sessions_width = 100.0_f32.min((rect.width() / 3.0).max(76.0));
        draw_glyph(
            ui.painter(),
            Rect::from_min_size(rect.min + vec2(0.0, 3.0), Vec2::splat(16.0)),
            Glyph::MonitorPlay,
            pal.text_secondary,
            1.2,
        );
        text_in(
            ui.painter(),
            Rect::from_min_size(
                rect.min + vec2(22.0, 0.0),
                vec2((rect.width() - sessions_width - 26.0).max(80.0), 20.0),
            ),
            "正在观看 / 最近打开",
            bold(14.0),
            pal.text,
            Align2::LEFT_CENTER,
        );
        let all_rect = Rect::from_min_size(
            rect.min + vec2(rect.width() - sessions_width, -2.0),
            vec2(sessions_width, 24.0),
        );
        if link(ui, all_rect, "全部会话 →", pal).clicked() {
            self.show_page(Page::Sessions);
        }
        let card_top = rect.top() + 25.0;
        let compact_card = rect.width() < 420.0;
        let card_height = if compact_card { 94.0 } else { 64.0 };
        let list_rect = Rect::from_min_size(
            pos2(rect.left(), card_top),
            vec2(rect.width(), (rect.height() - 25.0).max(card_height)),
        );
        let mut reopen_session: Option<String> = None;
        let mut reopen_history: Option<Target> = None;
        let snapshots = super::sessions::home_sessions(self.sessions.snapshots());
        let mut area = child(ui, list_rect);
        scroll_area(&mut area, "home-session-list", |ui| {
            let mut rows = Vec::new();
            let mut seen_rooms = BTreeSet::new();
            for session in snapshots.iter().take(24) {
                seen_rooms.insert((session.target.platform, session.target.room.as_str()));
                let (player, buffer) = self.session_labels(session);
                let phase = session.phase;
                rows.push((
                    session.title.clone(),
                    format!(
                        "{} · {} · {}",
                        player,
                        quality_label(session.target.quality),
                        buffer
                    ),
                    phase.label().to_owned(),
                    phase == SessionPhase::Playing,
                    Some(session.id.clone()),
                    session.target.clone(),
                ));
            }
            for entry in self.snapshot.history.iter() {
                // Deduplicate by room identity, not by display name: two rooms can
                // share the same title and the name check could also let the same
                // room appear twice (legacy used Platform:Room).
                if rows.len() == 24 {
                    break;
                }
                if !seen_rooms.insert((entry.target.platform, entry.target.room.as_str())) {
                    continue;
                }
                rows.push((
                    entry.name.clone(),
                    format!("{} · {}", entry.target.platform.label(), entry.target.room),
                    format!("最近 · {}", history_time(entry)),
                    false,
                    None,
                    entry.target.clone(),
                ));
            }
            if rows.is_empty() {
                let empty_card =
                    Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 94.0));
                rounded(ui.painter(), empty_card, 10.0, pal.card);
                rounded_stroke(
                    ui.painter(),
                    empty_card,
                    10.0,
                    Stroke::new(1.0_f32, pal.border),
                );
                avatar(
                    ui.painter(),
                    Rect::from_min_size(empty_card.min + vec2(12.0, 8.0), Vec2::splat(32.0)),
                    None,
                    "主",
                    pal,
                );
                text_in(
                    ui.painter(),
                    Rect::from_min_size(
                        empty_card.min + vec2(54.0, 8.0),
                        vec2(empty_card.width() - 64.0, 19.0),
                    ),
                    "暂无播放记录",
                    bold(13.0),
                    pal.text,
                    Align2::LEFT_CENTER,
                );
                text_in(
                    ui.painter(),
                    Rect::from_min_size(
                        empty_card.min + vec2(54.0, 27.0),
                        vec2(empty_card.width() - 64.0, 17.0),
                    ),
                    "打开房间后，这里保留最近播放。",
                    font(11.0),
                    pal.text_secondary,
                    Align2::LEFT_CENTER,
                );
                ui.allocate_space(vec2(ui.available_width(), 94.0));
                return;
            }
            for (name, meta, room, active, session_id, target) in rows {
                // Allocate the row before painting. A ScrollArea can only scroll
                // what the layout reports; painting at a computed offset without
                // allocating kept the content height near zero, so the overflowing
                // list had no scrollbar and the wheel did nothing (user report).
                let row_rect = ui
                    .allocate_exact_size(
                        vec2(ui.available_width(), card_height + 8.0),
                        Sense::hover(),
                    )
                    .0;
                let card = Rect::from_min_size(row_rect.min, vec2(row_rect.width(), card_height));
                let id = ui
                    .id()
                    .with(("home-session", &session_id, target.platform, &target.room));
                let response = ui.interact(card, id, Sense::hover());
                let texture = if ui.is_rect_visible(card) {
                    self.avatar_texture(ui.ctx(), target.platform, &target.room, 32.0)
                } else {
                    None
                };
                rounded(ui.painter(), card, 10.0, pal.card);
                rounded_stroke(
                    ui.painter(),
                    card,
                    10.0,
                    Stroke::new(
                        1.0_f32,
                        if response.hovered() {
                            pal.border_hover
                        } else {
                            pal.border
                        },
                    ),
                );
                let card_pad = 12.0;
                let avatar_size = 32.0;
                let reopen_rect = if compact_card {
                    avatar(
                        ui.painter(),
                        Rect::from_min_size(
                            card.min + vec2(card_pad, 8.0),
                            Vec2::splat(avatar_size),
                        ),
                        texture.as_ref(),
                        &name,
                        pal,
                    );
                    let text_left = card_pad + avatar_size + 10.0;
                    text_in(
                        ui.painter(),
                        Rect::from_min_size(
                            card.min + vec2(text_left, 7.0),
                            vec2(card.width() - text_left - 10.0, 19.0),
                        ),
                        &name,
                        bold(13.0),
                        pal.text,
                        Align2::LEFT_CENTER,
                    );
                    text_in(
                        ui.painter(),
                        Rect::from_min_size(
                            card.min + vec2(text_left, 26.0),
                            vec2(card.width() - text_left - 10.0, 17.0),
                        ),
                        &meta,
                        font(11.0),
                        pal.text_secondary,
                        Align2::LEFT_CENTER,
                    );
                    let state = room;
                    let state_color = if active {
                        pal.success
                    } else {
                        pal.text_secondary
                    };
                    ui.painter().circle_filled(
                        pos2(card.left() + card_pad + 3.0, card.top() + 55.0),
                        2.5,
                        state_color,
                    );
                    text_in(
                        ui.painter(),
                        Rect::from_min_size(
                            card.min + vec2(card_pad + 10.0, 46.0),
                            vec2(card.width() - card_pad * 2.0 - 10.0, 18.0),
                        ),
                        &state,
                        font(11.0),
                        state_color,
                        Align2::LEFT_CENTER,
                    );
                    let reopen_width = (card.width() / 3.0).min(84.0);
                    Rect::from_min_size(
                        pos2(card.right() - card_pad - reopen_width, card.top() + 66.0),
                        vec2(reopen_width, 24.0),
                    )
                } else {
                    avatar(
                        ui.painter(),
                        Rect::from_min_size(
                            card.min + vec2(card_pad, (card_height - avatar_size) / 2.0),
                            Vec2::splat(avatar_size),
                        ),
                        texture.as_ref(),
                        &name,
                        pal,
                    );
                    let text_left = card_pad + avatar_size + 10.0;
                    let state_width = (measure(ui.painter(), &room, &font(10.5)) + 16.0)
                        .clamp(96.0, card.width() / 3.0);
                    let reopen_width = (card.width() / 4.0).min(92.0);
                    let state_left = card.right() - card_pad - reopen_width - 10.0 - state_width;
                    let text_width = state_left - card.left() - text_left - 10.0;
                    text_in(
                        ui.painter(),
                        Rect::from_min_size(
                            card.min + vec2(text_left, 9.0),
                            vec2(text_width, 19.0),
                        ),
                        &name,
                        bold(13.0),
                        pal.text,
                        Align2::LEFT_CENTER,
                    );
                    text_in(
                        ui.painter(),
                        Rect::from_min_size(
                            card.min + vec2(text_left, 29.0),
                            vec2(text_width, 17.0),
                        ),
                        &meta,
                        font(11.0),
                        pal.text_secondary,
                        Align2::LEFT_CENTER,
                    );
                    let state_color = if active {
                        pal.success
                    } else {
                        pal.text_secondary
                    };
                    ui.painter().circle_filled(
                        pos2(state_left + 3.0, card.center().y),
                        2.5,
                        state_color,
                    );
                    text_in(
                        ui.painter(),
                        Rect::from_min_size(
                            pos2(state_left + 10.0, card.center().y - 11.0),
                            vec2(state_width - 10.0, 22.0),
                        ),
                        &room,
                        font(10.5),
                        state_color,
                        Align2::LEFT_CENTER,
                    );
                    Rect::from_min_size(
                        pos2(card.right() - card_pad - reopen_width, card.top() + 17.0),
                        vec2(reopen_width, 28.0),
                    )
                };
                let mut controls = ui.new_child(
                    egui::UiBuilder::new()
                        .id(id.with("reopen"))
                        .max_rect(reopen_rect),
                );
                if clicked_in_place(&button(
                    &mut controls,
                    reopen_rect,
                    "重新打开",
                    Btn::Secondary,
                    pal,
                    true,
                )) {
                    if let Some(id) = session_id {
                        reopen_session = Some(id);
                    } else {
                        reopen_history = Some(target);
                    }
                }
            }
        });
        if let Some(id) = reopen_session {
            self.reopen_session(&id, context);
        } else if let Some(target) = reopen_history {
            self.set_launch_target(&target);
            self.start_playback(target, context);
        }
    }

    /// Re-open a recorded session with its original player and settings.
    pub(super) fn reopen_session(&mut self, id: &str, context: &egui::Context) {
        let Some(session) = self
            .sessions
            .snapshots()
            .iter()
            .find(|session| session.id == id)
            .cloned()
        else {
            return;
        };
        let launch = self.session_launch.get(id).cloned();
        let player = launch
            .as_ref()
            .map(|launch| launch.player)
            .unwrap_or(session.player);
        let settings = launch
            .map(|launch| launch.settings)
            .unwrap_or_else(|| self.snapshot.settings.clone());
        self.set_launch_target(&session.target);
        self.start_playback_with(session.target, player, settings, context);
    }
}

/// Whether the launch card uses the compact two-line button layout.
fn compact_guess(inner: f32) -> bool {
    inner < 700.0
}

/// Deterministic launch-card height, mirroring LayoutWorkbenchFavorites.
fn launch_card_height(inner: f32, compact: bool, folded: bool) -> f32 {
    let mut y = 8.0;
    y += 30.0 + 8.0;
    y += if compact {
        36.0 + 6.0 + 32.0 + 10.0
    } else {
        38.0 + 10.0
    };
    if folded {
        return y + 24.0 + 8.0;
    }
    let columns = if inner >= 680.0 {
        5
    } else if inner >= 420.0 {
        3
    } else {
        2
    };
    let rows = 5_usize.div_ceil(columns) as f32;
    y += rows * (14.0 + 3.0 + 27.0) + (rows - 1.0) * 8.0 + 6.0;
    y += 24.0_f32.max(18.0) + 8.0;
    y
}

impl Launcher {
    /// Ask for a JSON file and hand it to the bounded store-worker importer.
    /// The worker enforces the import size / UTF-8 / schema limits and reports the
    /// added/updated counts through the normal status line.
    pub(super) fn import_favorites_dialog(&mut self) {
        let filter = crate::gui::file_dialog::build_filter(&[("收藏 JSON (*.json)", "*.json")]);
        let root = self.snapshot.root.clone();
        let Some(path) = crate::gui::file_dialog::open_file_name(
            &filter,
            "导入收藏或聚播迁移文件（JSON）",
            Some(root.as_path()),
        ) else {
            self.set_status("已取消导入。", false);
            return;
        };
        if self.send_store(StoreAction::Import(path, ImportKind::FavoritesOrExport)) {
            self.set_status("正在导入收藏…", false);
        }
    }

    /// Ask for the destination before reading the current list. Cancelling the
    /// native save dialog does not enqueue any work.
    pub(in crate::gui) fn export_favorites_dialog(&mut self) {
        if self.favorites_export_pending {
            self.set_status("收藏导出正在进行。", false);
            return;
        }
        let filter = crate::gui::file_dialog::build_filter(&[("收藏 JSON (*.json)", "*.json")]);
        let default_name = crate::favorites_transfer::export_file_name(jiff::ZonedDateTime::now());
        let Some(path) =
            crate::gui::file_dialog::save_file_name(&filter, "导出收藏", &default_name, None)
        else {
            self.set_status("已取消导出。", false);
            return;
        };
        self.queue_favorites_export(path);
    }

    fn queue_favorites_export(&mut self, path: PathBuf) {
        if !self.favorites_export_pending
            && self.send_store(StoreAction::PrepareFavoritesExport(path))
        {
            self.favorites_export_pending = true;
            self.set_status("正在导出收藏…", false);
        }
    }

    pub(in crate::gui) fn write_favorites_export(&mut self, path: PathBuf) {
        let favorites = self.snapshot.favorites.clone();
        let root = self.snapshot.root.clone();
        let sender = self.event_sender.clone();
        let context = self.gui_context.clone();
        if !self.file_jobs.submit(move || {
            let result =
                crate::favorites_transfer::write_favorites_export(&root, &path, &favorites)
                    .map(|()| (path, favorites.len()))
                    .map_err(|error| format!("{error:#}"));
            let _ = sender.send(crate::gui::Event::FavoritesExport(result));
            context.request_repaint();
        }) {
            self.favorites_export_pending = false;
            self.close_after_save = false;
            self.set_status("文件任务较多，请稍后重试导出。", true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Store;

    #[test]
    fn transfer_preview_never_dispatches_favorite_shortcuts() {
        let (mut app, _dir, context) = synthetic_launcher();
        app.transfer = Some(crate::gui::transfer::Dialog::Export(Default::default()));
        assert!(app.favorite_shortcuts_blocked(&context));
    }

    fn synthetic_launcher() -> (Launcher, tempfile::TempDir, egui::Context) {
        let directory = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let app = Launcher::from_context(
            &context,
            Store::open(directory.path().join("synthetic")).unwrap(),
        );
        (app, directory, context)
    }

    fn raw_input(time: f64, events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 700.0))),
            time: Some(time),
            events,
            ..Default::default()
        }
    }

    fn click(pos: egui::Pos2, pressed: bool, time: f64) -> egui::RawInput {
        raw_input(
            time,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                },
            ],
        )
    }

    fn draw(app: &mut Launcher, root: &mut egui::Ui) {
        let ctx = root.ctx().clone();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show_inside(root, |ui| {
                app.favorites_page(ui, ui.max_rect(), &ctx, &Pal::of(theme::ThemeMode::Dark));
            });
    }

    fn favorite_app() -> (Launcher, tempfile::TempDir, egui::Context) {
        let (mut app, dir, context) = synthetic_launcher();
        app.snapshot.settings.mpv = Some(dir.path().join("missing-mpv.exe"));
        app.snapshot.settings.potplayer = Some(dir.path().join("missing-potplayer.exe"));
        for index in 1..=10 {
            let mut target = Target::new(Platform::Bili, format!("10{index:02}")).unwrap();
            target.quality = Quality::High;
            app.snapshot.favorites.push(Favorite {
                name: format!("合成主播 {index:02}"),
                target,
            });
        }
        (app, dir, context)
    }

    #[test]
    fn favorites_heading_fits_the_minimum_and_design_windows_at_maximum_font() {
        let ctx = egui::Context::default();
        theme::install_preview_fonts(&ctx);
        let _ = ctx.run_ui(Default::default(), |ui| {
            let largest = FontId::proportional(theme::scale_font_size(14.0, 130.0));
            for size in [MIN_SIZE, DESIGN_SIZE] {
                let width = size[0] - SIDEBAR_W - CONTENT_PAD * 2.0 - 8.0;
                let tight = width < 760.0;
                let available = width - 4.0 * if tight { 80.0 } else { 104.0 } - 3.0 * 6.0 - 10.0;
                for platform in Platform::ALL {
                    let title = favorites_heading(platform, 10_000, tight);
                    assert!(
                        measure(ui.painter(), &title, &largest) <= available,
                        "{title}"
                    );
                    assert_eq!(title.contains("本地收藏"), !tight);
                }
            }
        });
    }

    #[test]
    fn stacked_history_stays_visible_and_reopening_updates_the_launch_draft() {
        let (mut app, _dir, ctx) = favorite_app();
        let target = Target::new(Platform::Huya, "9876").unwrap();
        app.snapshot.history.push(HistoryEntry {
            name: "历史房间".into(),
            target: target.clone(),
            played_at: None,
            legacy_time: Some("12-01 12:10".into()),
        });
        app.set_launch_target(&app.snapshot.favorites[0].target.clone());
        app.launch_buffer = Some(BufferMode::FollowLive);
        let frame = |app: &mut Launcher, mut raw: egui::RawInput| {
            raw.screen_rect = Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1100.0, 780.0)));
            ctx.run_ui(raw, |ui| app.render(ui.ctx()))
        };
        let _ = frame(&mut app, raw_input(0.0, vec![]));
        let output = frame(&mut app, raw_input(0.1, vec![]));
        let visible = |label: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| {
                    if let egui::epaint::Shape::Text(text) = &shape.shape
                        && text.galley.text() == label
                        && shape.clip_rect.is_positive()
                    {
                        return Some(shape.clip_rect);
                    }
                    None
                })
                .unwrap_or_else(|| panic!("missing visible label {label}"))
        };
        let room = visible("虎牙 · 9876");
        let state = visible("最近 · 12-01 12:10");
        let reopen = visible("重新打开");
        assert!(room.right() < state.left() && state.right() < reopen.left());
        for input in [
            click(reopen.center(), true, 0.2),
            click(reopen.center(), false, 0.3),
        ] {
            let _ = frame(&mut app, input);
        }
        assert_eq!(app.current_target().unwrap(), target);
        assert!(app.favorite_selected.is_none());
        assert!(app.player_setup_for_room.is_some() && app.sessions.snapshots().is_empty());
    }

    #[test]
    fn history_reordering_during_a_press_cannot_launch_the_replacement_room() {
        let (mut app, _dir, ctx) = favorite_app();
        app.snapshot.history = ["111", "222"]
            .map(|room| HistoryEntry {
                name: "同名主播".into(),
                target: Target::new(Platform::Bili, room).unwrap(),
                played_at: None,
                legacy_time: None,
            })
            .into();
        let frame = |app: &mut Launcher, mut raw: egui::RawInput| {
            raw.screen_rect = Some(Rect::from_min_size(egui::Pos2::ZERO, DESIGN_SIZE.into()));
            ctx.run_ui(raw, |ui| app.render(ui.ctx()))
        };
        let _ = frame(&mut app, raw_input(0.0, vec![]));
        let output = frame(&mut app, raw_input(0.1, vec![]));
        let reopen = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text)
                    if text.galley.text() == "重新打开" && shape.clip_rect.is_positive() =>
                {
                    Some(shape.clip_rect.center())
                }
                _ => None,
            })
            .unwrap();
        let _ = frame(&mut app, click(reopen, true, 0.2));
        app.snapshot.history.swap(0, 1);
        let _ = frame(&mut app, click(reopen, false, 0.3));
        assert!(app.room_input.is_empty() && app.player_setup_for_room.is_none());
        for input in [click(reopen, true, 1.0), click(reopen, false, 1.1)] {
            let _ = frame(&mut app, input);
        }
        assert_eq!(app.room_input, "222");
        assert!(app.player_setup_for_room.is_some() && app.sessions.snapshots().is_empty());
    }

    #[test]
    fn cancel_buttons_fit_the_scrolled_viewport_with_horizontal_padding() {
        let (mut app, _dir, ctx) = favorite_app();
        for (page, label, button_width) in [
            (Page::Favorites, "取消启动", 88.0),
            (Page::Lookup, "取消", 86.0),
        ] {
            app.show_page(page);
            for size in [[780.0, 520.0], DESIGN_SIZE] {
                let mut raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size.into())),
                    ..Default::default()
                };
                raw.viewports
                    .get_mut(&egui::ViewportId::ROOT)
                    .unwrap()
                    .native_pixels_per_point = Some(1.5);
                let _ = ctx.run_ui(raw.clone(), |ui| app.render(ui.ctx()));
                let output = ctx.run_ui(raw, |ui| app.render(ui.ctx()));
                let (clip, text_width) = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::epaint::Shape::Text(text) if text.galley.text() == label => {
                            Some((shape.clip_rect, text.galley.size().x))
                        }
                        _ => None,
                    })
                    .unwrap();
                assert!(
                    clip.width() >= button_width - 0.5,
                    "{label} was clipped at {size:?}"
                );
                assert!(
                    clip.width() >= text_width + 16.0,
                    "{label} needs side padding"
                );
                assert!(
                    clip.right() <= size[0] - CONTENT_PAD - 8.0,
                    "{label} touches the scrollbar"
                );
            }
        }
    }

    // Draw the actual controls without polling the asynchronous store. This
    // distinguishes an enqueued operation from a successful disk commit.
    fn click_dialog_action(app: &mut Launcher, ctx: &egui::Context, label: &str, time: f64) {
        let _ = ctx.run_ui(raw_input(time, vec![]), |ui| draw(app, ui));
        let output = ctx.run_ui(raw_input(time + 0.1, vec![]), |ui| draw(app, ui));
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing dialog action {label}"));
        for raw in [click(pos, true, time + 0.2), click(pos, false, time + 0.3)] {
            let _ = ctx.run_ui(raw, |ui| draw(app, ui));
        }
        assert_eq!(
            app.storage_pending, 1,
            "expected exactly one queued {label}"
        );
    }

    fn finish_favorite_action(app: &mut Launcher, removed: bool) {
        let replies = (0..if removed { 2 } else { 1 })
            .map(|_| app.events.recv_timeout(Duration::from_secs(5)).unwrap())
            .collect::<Vec<_>>();
        for event in replies {
            app.event_sender.send(event).unwrap();
        }
        app.poll_events();
        assert_eq!(app.storage_pending, 0);
    }

    #[test]
    fn failed_exports_preserve_the_previous_backup_and_allow_retry() {
        let (mut app, dir, _ctx) = synthetic_launcher();
        let path = dir.path().join("backup.json");
        let state = app.snapshot.root.join("state.json");
        let target = Target::new(Platform::Bili, "123").unwrap();
        let mut other = Store::open(app.snapshot.root.clone()).unwrap();
        other.add_favorite("合成房间".into(), target).unwrap();
        let saved = std::fs::read(&state).unwrap();
        std::fs::write(&path, "previous").unwrap();
        std::fs::write(&state, "invalid synthetic state").unwrap();
        app.close_after_save = true;
        export_and_wait(&mut app, &path);
        assert!(app.status_error && !app.close_after_save);
        assert_eq!(std::fs::read(&path).unwrap(), b"previous");
        std::fs::write(state, saved).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Allow reads but keep the existing destination open for replacement.
            let held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&path)
                .unwrap();
            app.close_after_save = true;
            export_and_wait(&mut app, &path);
            assert!(app.status_error && !app.close_after_save);
            drop(held);
            assert_eq!(std::fs::read(&path).unwrap(), b"previous");
        }
        export_and_wait(&mut app, &path);
        assert!(!app.status_error);
        let items: Vec<Favorite> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(items, other.favorites());
    }

    fn export_and_wait(app: &mut Launcher, path: &Path) {
        app.queue_favorites_export(path.to_owned());
        assert!(app.favorites_export_pending && app.local_write_pending());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while app.local_write_pending() && std::time::Instant::now() < deadline {
            app.poll_events();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!app.local_write_pending());
    }

    #[test]
    fn export_waits_for_pending_edits_and_reloads_external_changes() {
        let (mut app, dir, _ctx) = synthetic_launcher();
        let path = dir.path().join("favorites.json");
        let target = Target::new(Platform::Bili, "123").unwrap();
        let export = |app: &mut Launcher| {
            export_and_wait(app, &path);
            std::fs::read(&path).unwrap()
        };
        assert!(app.send_store(StoreAction::AddFavorite("首次保存".into(), target.clone())));
        assert!(app.snapshot.favorites.is_empty());
        let entries: Vec<Favorite> = serde_json::from_slice(&export(&mut app)).unwrap();
        assert_eq!(entries[0].name, "首次保存");

        let mut other = Store::open(app.snapshot.root.clone()).unwrap();
        other
            .add_favorite("另一个窗口".into(), target.clone())
            .unwrap();
        let latest = export(&mut app);
        let entries: Vec<Favorite> = serde_json::from_slice(&latest).unwrap();
        assert_eq!(entries[0].name, "另一个窗口");
        assert_eq!(entries, app.snapshot.favorites);

        other
            .remove_favorite(target.platform, &target.room)
            .unwrap();
        app.close_after_save = true;
        assert_eq!(export(&mut app), latest);
        assert!(app.snapshot.favorites.is_empty());
        assert!(app.status_error && !app.close_after_save);
    }

    #[test]
    fn favorite_undo_follows_commits_survives_failure_and_never_replaces_a_new_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("store");
        let state = root.join("state.json");
        let ctx = egui::Context::default();
        let mut store = Store::open(root.clone()).unwrap();
        let target = Target::new(Platform::Bili, "123").unwrap();
        store
            .add_favorite("合成收藏".into(), target.clone())
            .unwrap();
        let mut app = Launcher::from_context(&ctx, store);
        app.set_launch_target(&target);
        let original = std::fs::read(&state).unwrap();
        let favorite = app.snapshot.favorites[0].clone();
        std::fs::write(&state, b"invalid synthetic state").unwrap();
        app.favorite_delete_confirm = Some(favorite.clone());
        click_dialog_action(&mut app, &ctx, "确认删除", 0.0);
        assert!(app.favorite_undo.is_none() && app.status.contains("正在移除"));
        finish_favorite_action(&mut app, false);
        assert!(app.status_error && app.favorite_undo.is_none());
        assert_eq!(app.favorite_selected, Some(0));
        std::fs::write(&state, original).unwrap();
        app.favorite_delete_confirm = Some(favorite.clone());
        click_dialog_action(&mut app, &ctx, "确认删除", 1.0);
        assert!(app.favorite_undo.is_none());
        finish_favorite_action(&mut app, true);
        assert_eq!(app.favorite_undo.as_ref().unwrap().0, favorite);
        assert!(app.favorite_selected.is_none() && app.snapshot.favorites.is_empty());

        let deleted = std::fs::read(&state).unwrap();
        std::fs::write(&state, b"invalid synthetic state").unwrap();
        click_dialog_action(&mut app, &ctx, "撤销删除", 2.0);
        assert!(app.favorite_undo.is_some() && app.status.contains("正在恢复"));
        finish_favorite_action(&mut app, false);
        assert!(app.status_error && app.favorite_undo.is_some());
        std::fs::write(&state, deleted).unwrap();
        let mut other = Store::open(root.clone()).unwrap();
        other.add_favorite("新的名称".into(), target).unwrap();
        click_dialog_action(&mut app, &ctx, "撤销删除", 3.0);
        finish_favorite_action(&mut app, false);
        assert!(!app.status_error && app.status.contains("保留现有"));
        assert!(app.favorite_undo.is_none());
        assert_eq!(app.snapshot.favorites[0].name, "新的名称");
        assert_eq!(Store::open(root).unwrap().favorites(), other.favorites());
    }

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn browsing_another_platform_does_not_retarget_a_bare_room_or_reopen_delete() {
        let (mut app, _dir, _ctx) = favorite_app();
        let first = app.snapshot.favorites[0].clone();
        app.set_launch_target(&first.target);
        app.favorite_delete_confirm = Some(first.clone());
        app.show_page(Page::Lookup);
        app.platform = Platform::Douyin;
        app.show_page(Page::Favorites);
        assert_eq!(app.current_target().unwrap(), first.target);
        assert!(app.favorite_delete_confirm.is_none());
        app.show_page(Page::Recent);
        let recent = Target::new(Platform::Huya, "5678").unwrap();
        app.set_launch_target(&recent);
        app.platform = Platform::Douyu;
        app.show_page(Page::Favorites);
        assert_eq!(app.current_target().unwrap(), recent);
        assert!(app.favorite_selected.is_none());
    }

    #[test]
    fn cancelled_card_launch_keeps_the_room_and_honors_shift_at_keydown() {
        let (mut app, _dir, ctx) = favorite_app();
        let first = app.snapshot.favorites[0].target.clone();
        app.set_launch_target(&app.snapshot.favorites[1].target.clone());
        let output = ctx.run_ui(raw_input(0.0, vec![]), |ui| app.render(ui.ctx()));
        let mpv = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::epaint::Shape::Text(text)
                    if text.galley.text() == "mpv" && shape.clip_rect.is_positive() =>
                {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap();
        for raw in [
            click(mpv, true, 0.1),
            click(mpv, false, 0.2),
            raw_input(0.3, vec![]),
        ] {
            let _ = ctx.run_ui(raw, |ui| app.render(ui.ctx()));
        }
        assert!(app.player_setup_for_room.is_some());
        assert_eq!(app.favorite_selected, Some(0));
        assert_eq!(app.current_target().unwrap(), first);
        let escape = key(egui::Key::Escape, egui::Modifiers::NONE);
        let _ = ctx.run_ui(raw_input(0.4, vec![escape]), |ui| app.render(ui.ctx()));
        assert!(app.player_setup_for_room.is_none());
        let shift_enter = key(egui::Key::Enter, egui::Modifiers::SHIFT);
        let _ = ctx.run_ui(raw_input(0.5, vec![shift_enter]), |ui| app.render(ui.ctx()));
        let output = ctx.run_ui(raw_input(0.6, vec![]), |ui| app.render(ui.ctx()));
        for expected in ["配置 PotPlayer", "选好后继续播放 B站 房间 1001"] {
            assert!(output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::epaint::Shape::Text(text) if text.galley.text() == expected)
            }), "missing setup label {expected}");
        }
        assert!(app.sessions.snapshots().is_empty());
    }

    #[test]
    fn ten_thousand_favorites_render_only_the_viewport_and_reveal_the_last_room() {
        for compact in [false, true] {
            let (mut app, _dir, ctx) = favorite_app();
            app.snapshot.favorites = (0..10_000)
                .map(|i| Favorite {
                    name: format!("合成长列表 {i:05}"),
                    target: Target::new(Platform::Bili, (100_000 + i).to_string()).unwrap(),
                })
                .collect();
            let indices: Vec<usize> = (0..app.snapshot.favorites.len()).collect();
            let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(700.0, 200.0));
            let draw = |app: &mut Launcher, time, events| {
                ctx.run_ui(raw_input(time, events), |ui| {
                    app.favorite_grid(ui, rect, &ctx, &app.palette(), &indices, compact);
                })
            };
            let _ = draw(&mut app, 0.0, vec![]);
            app.favorite_selected = Some(9_998);
            let _ = draw(
                &mut app,
                0.2,
                vec![key(egui::Key::ArrowRight, egui::Modifiers::NONE)],
            );
            assert_eq!(app.favorite_selected, Some(9_999));
            assert_eq!(app.current_target().unwrap().room, "109999");
            let _ = draw(&mut app, 1.5, vec![]);
            let output = draw(&mut app, 2.0, vec![]);
            let names: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| {
                    if let egui::epaint::Shape::Text(text) = &shape.shape
                        && text.galley.text().starts_with("合成长列表")
                    {
                        Some((text.galley.text(), shape.clip_rect.height()))
                    } else {
                        None
                    }
                })
                .collect();
            assert!(names.len() < 20, "unbounded rows in compact={compact}");
            assert!(
                names
                    .iter()
                    .any(|(name, height)| name.contains("09999") && *height > 0.0),
                "missing final room in compact={compact}: {names:?}"
            );
        }
    }

    #[test]
    fn arrow_keys_select_and_reveal_the_correct_favorite_before_enter() {
        let (mut app, _dir, ctx) = favorite_app();
        let wide_input = |time, events| egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, DESIGN_SIZE.into())),
            ..raw_input(time, events)
        };
        for step in 0..4 {
            let mut events = vec![key(egui::Key::ArrowDown, egui::Modifiers::NONE)];
            if step == 3 {
                events.push(key(egui::Key::Enter, egui::Modifiers::NONE));
            }
            let _ = ctx.run_ui(wide_input(step as f64, events), |ui| app.render(ui.ctx()));
            assert_eq!(app.favorite_selected, Some(step * 3));
        }
        // ScrollArea lays out with the previous offset before advancing its
        // animation. Render the subsequent paint, not just the offset update.
        let _ = ctx.run_ui(wide_input(4.0, vec![]), |ui| app.render(ui.ctx()));
        let output = ctx.run_ui(wide_input(4.1, vec![]), |ui| app.render(ui.ctx()));
        let visible_title = output.shapes.iter().any(|shape| {
            shape.clip_rect.height() >= 19.0 && shape.clip_rect.width() >= 100.0
                && matches!(&shape.shape, egui::epaint::Shape::Text(text) if text.galley.text() == "合成主播 10")
        });
        assert!(
            visible_title,
            "the selected card's title must scroll fully into view"
        );
        assert!(output.shapes.iter().any(|shape| {
            shape.clip_rect.is_positive()
                && matches!(&shape.shape, egui::epaint::Shape::Text(text) if text.galley.text() == "选好后继续播放 B站 房间 1010")
        }), "Enter must open the newly selected room");
        assert!(app.sessions.snapshots().is_empty());
    }

    #[test]
    fn modified_arrows_preserve_typed_room_and_fast_navigation_uses_key_order() {
        let (mut app, _dir, ctx) = favorite_app();
        app.room_input = "789".into();
        let modified = key(egui::Key::ArrowDown, egui::Modifiers::CTRL);
        let _ = ctx.run_ui(raw_input(0.0, vec![modified]), |ui| app.render(ui.ctx()));
        assert_eq!(app.current_target().unwrap().room, "789");
        assert!(app.favorite_selected.is_none());
        let events = [
            egui::Key::ArrowDown,
            egui::Key::ArrowRight,
            egui::Key::Enter,
            egui::Key::ArrowLeft,
        ]
        .map(|k| key(k, egui::Modifiers::NONE));
        let _ = ctx.run_ui(raw_input(0.1, events.into()), |ui| app.render(ui.ctx()));
        assert_eq!(app.current_target().unwrap().room, "1002");
        assert!(app.player_setup_for_room.is_some());
        assert!(app.sessions.snapshots().is_empty());
    }

    #[test]
    fn ime_confirmation_and_modified_enter_do_not_launch_a_player() {
        for events in [
            vec![
                egui::Event::Ime(egui::ImeEvent::Commit("合成".into())),
                key(egui::Key::Enter, egui::Modifiers::NONE),
            ],
            vec![key(egui::Key::Enter, egui::Modifiers::CTRL)],
        ] {
            let (mut app, _dir, ctx) = favorite_app();
            app.room_input = "1001".into();
            let _ = ctx.run_ui(raw_input(0.0, events), |ui| app.render(ui.ctx()));
            assert!(app.player_setup_for_room.is_none() && app.sessions.snapshots().is_empty());
        }
    }

    #[test]
    fn format_help_link_opens_and_escape_closes_the_dialog() {
        let (mut app, _directory, context) = synthetic_launcher();
        // Same maths as the launch card: host width 1200, 16px pad, an 88x30
        // link at y=8. Keep it derived so a layout change fails loudly here.
        let host_width = 1200.0_f32;
        let pad = 16.0_f32;
        let link = pos2(host_width - pad - 88.0 / 2.0, 8.0 + 30.0 / 2.0);
        for input in [
            raw_input(0.0, vec![]),
            click(link, true, 0.1),
            click(link, false, 0.2),
        ] {
            let _ = context.run_ui(input, |root| draw(&mut app, root));
        }
        assert!(
            app.format_help_open,
            "clicking the 格式说明 link must open the visible dialog"
        );
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        };
        let _ = context.run_ui(raw_input(0.3, vec![escape]), |ui| {
            app.format_help_dialog(ui.ctx())
        });
        assert!(!app.format_help_open, "Escape must close the help dialog");
    }
}
