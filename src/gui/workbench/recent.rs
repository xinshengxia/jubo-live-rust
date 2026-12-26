//! 最近播放 page: platform filter tabs, the "use mpv / PotPlayer" actions and the
//! row browser from LayoutWorkbenchRecent / WorkbenchRoomBrowser (cards=false).

use super::*;
use crate::core::Player;

const ROW_H: f32 = 90.0;
const ROW_H_NARROW: f32 = 122.0;
const ROW_INSET: f32 = 2.0;
const ROW_GAP: f32 = 12.0;
const ROW_RADIUS: f32 = 11.0;
const ACTION_W: f32 = 102.0;
const ACTION_H: f32 = 29.0;

/// Truncate at a glyph boundary, and report whether to show the full text on hover.
fn row_text(painter: &Painter, rect: Rect, text: String, font: FontId, color: Color32) -> bool {
    let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
    let galley = painter.layout_job(job);
    let elided = galley.elided;
    let pos = pos2(rect.left(), rect.center().y - galley.size().y * 0.5);
    painter.with_clip_rect(rect).galley(pos, galley, color);
    elided
}

impl Launcher {
    pub(super) fn recent_page(
        &mut self,
        ui: &mut Ui,
        host: Rect,
        context: &egui::Context,
        pal: &Pal,
    ) {
        let width = host.width();
        let height = host.height();
        let mut y = 6.0;
        let tab_gap = 8.0;
        let tab_width = 76.0_f32.min((width / 6.0).max(58.0));
        let tabs_width = 4.0 * tab_width + 3.0 * tab_gap;
        let mut tabs_x = 0.0;
        for platform in Platform::ALL {
            let pill_rect = Rect::from_min_size(host.min + vec2(tabs_x, y), vec2(tab_width, 32.0));
            if pill(
                ui,
                pill_rect,
                platform.label(),
                self.platform == platform,
                pal,
                true,
            )
            .clicked()
            {
                self.platform = platform;
                self.recent_selected = None;
            }
            tabs_x += tab_width + tab_gap;
        }
        let action_width = 210.0_f32.min(((width - 10.0) / 2.0).max(120.0));
        let single_row = width >= tabs_width + 24.0 + action_width * 2.0 + 10.0;
        let (mpv_button, pot_button);
        if single_row {
            mpv_button = Rect::from_min_size(
                host.min + vec2(width - action_width * 2.0 - 10.0, y),
                vec2(action_width, 32.0),
            );
            pot_button = Rect::from_min_size(
                host.min + vec2(width - action_width, y),
                vec2(action_width, 32.0),
            );
            y += 32.0 + 8.0;
        } else {
            y += 32.0 + 8.0;
            mpv_button = Rect::from_min_size(host.min + vec2(0.0, y), vec2(action_width, 32.0));
            pot_button = Rect::from_min_size(
                host.min + vec2(action_width + 10.0, y),
                vec2(action_width, 32.0),
            );
            y += 32.0 + 8.0;
        }
        let rows: Vec<(String, Target, String)> = self
            .snapshot
            .history
            .iter()
            .filter(|entry| entry.target.platform == self.platform)
            .map(|entry| {
                (
                    entry.name.clone(),
                    entry.target.clone(),
                    history_time(entry),
                )
            })
            .collect();
        let mut selected = self.recent_selected.as_ref().and_then(|selected| {
            rows.iter()
                .position(|(_, target, _)| crate::core::same_room(selected, target))
        });
        // Apply arrow navigation before painting and handling Enter. Fast key
        // sequences can arrive together in one frame.
        let mut reveal = None;
        let mut activate = None;
        if !rows.is_empty()
            && !context.egui_wants_keyboard_input()
            && self.player_setup_for_room.is_none()
            && !egui::Popup::is_any_open(context)
        {
            for direction in ui.input(room_arrows) {
                selected = match direction {
                    egui::Key::ArrowUp => Some(selected.unwrap_or(0).saturating_sub(1)),
                    egui::Key::ArrowDown => {
                        Some(selected.map_or(0, |i| (i + 1).min(rows.len() - 1)))
                    }
                    _ => continue,
                };
                reveal = selected;
            }
            if let Some(index) = reveal {
                let (name, target, _) = &rows[index];
                self.fill_recent(name, target);
            }
            if let Some(shift) = ui.input(fresh_enter_shift) {
                activate = Some(if shift {
                    Player::PotPlayer
                } else {
                    Player::Mpv
                });
            }
        }
        let action_enabled = selected.is_some();
        if button(
            ui,
            mpv_button,
            "用 mpv 打开选中房间",
            Btn::Secondary,
            pal,
            action_enabled,
        )
        .clicked()
        {
            activate = Some(Player::Mpv);
        }
        if button(
            ui,
            pot_button,
            "用 PotPlayer 打开选中房间",
            Btn::Secondary,
            pal,
            action_enabled,
        )
        .clicked()
        {
            activate = Some(Player::PotPlayer);
        }
        if let Some(player) = activate
            && let Some(index) = selected
        {
            self.start_playback_with(
                rows[index].1.clone(),
                player,
                self.launch_settings(),
                context,
            );
        }
        let label_width = 160.0;
        section_header(
            ui,
            Rect::from_min_size(host.min + vec2(0.0, y), vec2(label_width, 24.0)),
            &format!("最近播放（{}）", self.platform.label()),
            pal,
        );
        hint(
            ui,
            Rect::from_min_size(
                host.min + vec2(label_width + 12.0, y),
                vec2((width - label_width - 12.0).max(80.0), 24.0),
            ),
            "双击或回车用 mpv，Shift+回车用 PotPlayer。",
            pal,
        );
        y += 24.0 + 8.0;
        let browser = Rect::from_min_size(
            host.min + vec2(0.0, y),
            vec2(width, (height - y).max(150.0)),
        );
        self.recent_rows(ui, browser, context, pal, &rows, reveal);
    }

    fn fill_recent(&mut self, name: &str, target: &Target) {
        self.recent_selected = Some(target.clone());
        self.set_launch_target(target);
        self.set_status(
            format!(
                "已选中 {} · {}；双击或回车用 mpv 打开。",
                target.platform.label(),
                name
            ),
            false,
        );
    }

    fn recent_rows(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        context: &egui::Context,
        pal: &Pal,
        rows: &[(String, Target, String)],
        reveal: Option<usize>,
    ) {
        let mut area = child(ui, rect);
        let mut open: Option<(usize, Player)> = None;
        let mut select: Option<usize> = None;
        scroll_area(&mut area, "recent-rows", |ui| {
            let client_width = ui.available_width();
            let narrow = client_width < 600.0;
            let row_height = if narrow { ROW_H_NARROW } else { ROW_H };
            let width = (client_width - ROW_INSET * 2.0).max(1.0);
            let origin = ui.cursor().min;
            if rows.is_empty() {
                empty_state(
                    ui,
                    Rect::from_min_size(origin + vec2(0.0, 18.0), vec2(client_width, 60.0)),
                    "还没有最近播放记录。",
                    "",
                    pal,
                );
            }
            for (index, (name, target, time)) in rows.iter().enumerate() {
                let card = Rect::from_min_size(
                    origin + vec2(ROW_INSET, ROW_INSET + index as f32 * (row_height + ROW_GAP)),
                    vec2(width, row_height),
                );
                let id = ui.id().with(("recent-row", target.platform, &target.room));
                let response = ui.interact(card, id, Sense::click());
                let is_selected = self
                    .recent_selected
                    .as_ref()
                    .is_some_and(|selected| crate::core::same_room(selected, target));
                response.widget_info(|| {
                    WidgetInfo::selected(WidgetType::SelectableLabel, true, is_selected, name)
                });
                if reveal == Some(index) || response.gained_focus() {
                    response.scroll_to_me(None);
                }
                rounded(
                    ui.painter(),
                    card,
                    ROW_RADIUS,
                    if is_selected {
                        pal.selection_soft
                    } else {
                        pal.card
                    },
                );
                rounded_stroke(
                    ui.painter(),
                    card,
                    ROW_RADIUS,
                    Stroke::new(
                        if is_selected { 2.0 } else { 1.0_f32 },
                        if is_selected {
                            pal.selection_border
                        } else if response.hovered() {
                            pal.border_hover
                        } else {
                            pal.border
                        },
                    ),
                );
                focus_outline(ui, &response, ROW_RADIUS, pal);
                if clicked_in_place(&response) {
                    select = Some(index);
                    if response.double_clicked() {
                        open = Some((index, Player::Mpv));
                    } else if response.has_focus()
                        && let Some(shift) = ui.input(fresh_enter_shift)
                    {
                        let player = if shift {
                            Player::PotPlayer
                        } else {
                            Player::Mpv
                        };
                        open = Some((index, player));
                    }
                }
                let inner = 12.0;
                let avatar_rect =
                    Rect::from_min_size(card.min + vec2(inner, 10.0), Vec2::splat(36.0));
                // A full history can contain 100 rooms. Leave off-screen rows
                // keyboard accessible without queuing their avatar downloads.
                if ui.is_rect_visible(avatar_rect) {
                    self.track_visible_badge(target);
                    let texture =
                        self.avatar_texture(ui.ctx(), target.platform, &target.room, 36.0);
                    avatar(ui.painter(), avatar_rect, texture.as_ref(), name, pal);
                }
                // All column boundaries are absolute coordinates. Moving the
                // host must not increase the width available to a long title.
                let right = card.right() - inner;
                let button_y = if narrow {
                    card.bottom() - 10.0 - ACTION_H
                } else {
                    card.center().y - ACTION_H * 0.5
                };
                let pot =
                    Rect::from_min_size(pos2(right - ACTION_W, button_y), vec2(ACTION_W, ACTION_H));
                let mpv = Rect::from_min_size(
                    pos2(pot.left() - 8.0 - ACTION_W, pot.top()),
                    vec2(ACTION_W, ACTION_H),
                );
                let badge = self.badge_label(target);
                let state_right = if narrow { right } else { mpv.left() - 14.0 };
                let state_width = if badge.is_some() { 96.0 } else { 0.0 };
                let text_left = avatar_rect.right() + 10.0;
                let text_width = (state_right - state_width - 10.0 - text_left).max(1.0);
                let line = |offset, height| {
                    Rect::from_min_size(
                        pos2(text_left, card.top() + offset),
                        vec2(text_width, height),
                    )
                };
                let name_clipped = row_text(
                    ui.painter(),
                    line(8.0, 24.0),
                    name.clone(),
                    bold(13.0),
                    pal.text,
                );
                let time_clipped = row_text(
                    ui.painter(),
                    line(34.0, 22.0),
                    format!("{} · {}", target.platform.label(), time),
                    font(11.0),
                    pal.text_secondary,
                );
                let room_clipped = row_text(
                    ui.painter(),
                    line(56.0, 22.0),
                    format!("房间 {}", target.room),
                    font(11.0),
                    pal.text_secondary,
                );
                if name_clipped || time_clipped || room_clipped {
                    response.clone().on_hover_ui(|ui| {
                        ui.label(name);
                        ui.label(format!(
                            "{} · 房间 {} · {}",
                            target.platform.label(),
                            target.room,
                            time
                        ));
                    });
                }
                if let Some(label) = badge {
                    if let Some(note) = self.badge_notes.get(&crate::gui::badges::room_key(target))
                    {
                        note.show(&response);
                    }
                    let live = label == crate::gui::badges::Badge::Live.description();
                    let color = if live {
                        pal.success
                    } else {
                        pal.text_secondary
                    };
                    let dot_x = state_right - state_width;
                    let center_y = card.top() + ROW_H / 2.0;
                    ui.painter()
                        .circle_filled(pos2(dot_x + 3.0, center_y), 2.5, color);
                    text_in(
                        ui.painter(),
                        Rect::from_min_size(
                            pos2(dot_x + 10.0, center_y - 11.0),
                            vec2(state_width - 10.0, 22.0),
                        ),
                        label,
                        font(11.0),
                        color,
                        Align2::LEFT_CENTER,
                    );
                }
                for (player, label, rect) in [
                    (Player::Mpv, "mpv", mpv),
                    (Player::PotPlayer, "PotPlayer", pot),
                ] {
                    let button = ui.interact(rect, id.with(label), Sense::click());
                    button.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, label));
                    Self::paint_row_button(
                        ui,
                        rect,
                        label,
                        player == Player::Mpv,
                        pal,
                        button.hovered(),
                    );
                    focus_outline(ui, &button, 6.0, pal);
                    if button.gained_focus() {
                        response.scroll_to_me(None);
                    }
                    if clicked_in_place(&button) {
                        open = Some((index, player));
                    }
                }
            }
            let content = ROW_INSET * 2.0 + rows.len() as f32 * (row_height + ROW_GAP);
            ui.allocate_space(vec2(client_width, content));
        });
        if let Some(index) = open.map(|(index, _)| index).or(select)
            && let Some((name, target, _)) = rows.get(index)
        {
            self.fill_recent(name, target);
        }
        if let Some((index, player)) = open
            && let Some((_, target, _)) = rows.get(index)
        {
            let settings = self.launch_settings();
            self.start_playback_with(target.clone(), player, settings, context);
        }
    }

    fn paint_row_button(
        ui: &mut Ui,
        rect: Rect,
        text: &str,
        play_icon: bool,
        pal: &Pal,
        hovered: bool,
    ) {
        rounded(
            ui.painter(),
            rect,
            6.0,
            if hovered { pal.hover } else { pal.card },
        );
        rounded_stroke(
            ui.painter(),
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
        if play_icon {
            let icon = Rect::from_center_size(
                pos2(
                    rect.center().x - measure(ui.painter(), text, &font(11.0)) / 2.0 - 10.0,
                    rect.center().y,
                ),
                Vec2::splat(9.0),
            );
            draw_glyph(ui.painter(), icon, Glyph::Play, pal.text, 1.0);
            text_in(
                ui.painter(),
                rect.translate(vec2(5.0, 0.0)),
                text,
                font(11.0),
                pal.text,
                Align2::CENTER_CENTER,
            );
        } else {
            text_in(
                ui.painter(),
                rect,
                text,
                font(11.0),
                pal.text,
                Align2::CENTER_CENTER,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history_app() -> (Launcher, egui::Context, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut app =
            Launcher::from_context(&context, Store::open(dir.path().join("data")).unwrap());
        app.show_page(Page::Recent);
        app.snapshot.history = (1..=7)
            .map(|index| HistoryEntry {
                name: format!("合成主播 {index}"),
                target: Target::new(Platform::Bili, format!("100{index}")).unwrap(),
                played_at: None,
                legacy_time: Some("12-01 08:00".into()),
            })
            .collect();
        // Even an unexpected activation must stop at the in-app setup dialog.
        app.snapshot.settings.mpv = Some(dir.path().join("missing-mpv.exe"));
        app.snapshot.settings.potplayer = Some(dir.path().join("missing-potplayer.exe"));
        (app, context, dir)
    }

    fn input(size: [f32; 2], scale: f32, time: f64) -> egui::RawInput {
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size.into())),
            time: Some(time),
            ..Default::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        raw
    }

    fn text_clip(output: &egui::FullOutput, value: &str) -> (Rect, bool) {
        output
            .shapes
            .iter()
            .find_map(|shape| {
                if let egui::epaint::Shape::Text(text) = &shape.shape
                    && text.galley.text() == value
                    && shape.clip_rect.is_positive()
                {
                    return Some((shape.clip_rect, text.galley.elided));
                }
                None
            })
            .unwrap_or_else(|| panic!("missing visible text {value}"))
    }

    #[test]
    fn recent_text_stays_clear_of_status_and_player_controls_at_multiple_scales() {
        let (mut app, ctx, _dir) = history_app();
        app.snapshot.history.truncate(1);
        let long_name = "合成长昵称与英文 ABC ".repeat(15);
        app.snapshot.history[0].name = long_name.clone();
        let target = &app.snapshot.history[0].target;
        app.badges
            .insert(badges::room_key(target), badges::Badge::Unknown);
        for (time, size, scale) in [
            (0.0, MIN_SIZE, 1.0),
            (0.5, MIN_SIZE, 1.5),
            (1.0, [840.0, 540.0], 1.25),
            (1.5, DESIGN_SIZE, 2.0),
        ] {
            let output = ctx.run_ui(input(size, scale, time), |ui| app.render(ui.ctx()));
            assert_eq!(output.pixels_per_point, scale);
            let (name, elided) = text_clip(&output, &long_name);
            let (time, _) = text_clip(&output, "B站 · 12-01 08:00");
            let (room, _) = text_clip(&output, "房间 1001");
            let (badge, _) = text_clip(&output, "状态待确认");
            let (mpv, _) = text_clip(&output, "mpv");
            let (pot, _) = text_clip(&output, "PotPlayer");
            assert!(elided);
            for line in [name, time, room] {
                assert!(line.right() < badge.left());
                assert!(!line.intersects(mpv) && !line.intersects(pot));
            }
            assert!(!badge.intersects(mpv) && !badge.intersects(pot));
            assert!(mpv.right() < pot.left());
            if size == MIN_SIZE {
                assert!(mpv.top() > room.bottom());
            }
        }
    }

    fn press(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn recent_arrow_navigation_reveals_selection_without_changing_lookup_alias() {
        let (mut app, ctx, _dir) = history_app();
        app.lookup_favorite_name = "查找页的自定义名称".into();
        app.snapshot.favorites.push(Favorite {
            name: "第一个收藏".into(),
            target: app.snapshot.history[0].target.clone(),
        });
        for index in 0..7 {
            let mut raw = input(MIN_SIZE, 1.5, index as f64);
            raw.events.push(press(egui::Key::ArrowDown));
            let _ = ctx.run_ui(raw, |ui| app.render(ui.ctx()));
            assert_eq!(
                app.recent_selected.as_ref(),
                Some(&app.snapshot.history[index].target)
            );
            assert_eq!(app.favorite_selected, (index == 0).then_some(0));
        }
        let output = ctx.run_ui(input(MIN_SIZE, 1.5, 8.0), |ui| app.render(ui.ctx()));
        let (last_name, _) = text_clip(&output, "合成主播 7");
        assert!(last_name.height() >= 23.0);
        assert_eq!(app.room_input, "1007");
        assert_eq!(app.lookup_favorite_name, "查找页的自定义名称");
    }

    #[test]
    fn recent_enter_ignores_subsequent_arrows_and_ime_navigation() {
        let (mut app, ctx, _dir) = history_app();
        let first = app.snapshot.history[0].target.clone();
        app.fill_recent("合成主播 1", &first);
        let mut raw = input(DESIGN_SIZE, 1.0, 0.0);
        raw.events = vec![
            press(egui::Key::ArrowDown),
            egui::Event::Ime(egui::ImeEvent::Enabled),
        ];
        let _ = ctx.run_ui(raw, |ui| app.render(ui.ctx()));
        assert_eq!(app.recent_selected.as_ref(), Some(&first));
        let mut raw = input(DESIGN_SIZE, 1.0, 0.5);
        raw.events = vec![press(egui::Key::Enter), press(egui::Key::ArrowDown)];
        let _ = ctx.run_ui(raw, |ui| app.render(ui.ctx()));
        assert_eq!(app.recent_selected.as_ref(), Some(&first));
        assert!(app.player_setup_for_room.is_some());
        assert!(app.sessions.snapshots().is_empty());
    }

    #[test]
    fn recent_down_and_enter_in_one_frame_act_on_the_new_room() {
        let (mut app, ctx, _dir) = history_app();
        app.recent_selected = Some(app.snapshot.history[0].target.clone());
        let mut raw = input(DESIGN_SIZE, 1.0, 0.0);
        raw.events = vec![press(egui::Key::ArrowDown), press(egui::Key::Enter)];
        let _ = ctx.run_ui(raw, |ui| app.render(ui.ctx()));
        let output = ctx.run_ui(input(DESIGN_SIZE, 1.0, 0.5), |ui| app.render(ui.ctx()));
        assert_eq!(app.room_input, "1002");
        assert!(app.player_setup_for_room.is_some());
        text_clip(&output, "选好后继续播放 B站 房间 1002");
        assert!(app.sessions.snapshots().is_empty());
    }
}
