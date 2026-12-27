//! A cross-platform view over the ordinary favorite list. Never reorder the
//! backing store and never infer an offline state from a missing observation.
use super::*;
use badges::Badge;

impl Launcher {
    pub(super) fn favorite_filters(&mut self, ui: &mut Ui, rect: Rect, pal: &Pal) {
        let view = &mut self.favorite_view;
        let tight = rect.width() < 690.0;
        let gap = 6.0;
        let button_width = if tight { 78.0 } else { 92.0 };
        let list_width = if tight { 108.0 } else { 155.0 };
        let mut x = rect.left();
        for (label, selected, tip) in [
            (
                "全部平台",
                &mut view.all_platforms,
                "合并四个平台的收藏，输入房间仍使用上面选择的平台。",
            ),
            (
                "只看在播",
                &mut view.live_only,
                "只显示刚确认在播的房间，未知和重播会隐藏。",
            ),
            (
                "特别关注",
                &mut view.starred_only,
                "只显示房间设置中标为特别关注的主播。",
            ),
        ] {
            let area = Rect::from_min_size(pos2(x, rect.top()), vec2(button_width, rect.height()));
            let response = pill(ui, area, label, *selected, pal, true).on_hover_text(tip);
            if clicked_in_place(&response) {
                *selected = !*selected;
            }
            x += button_width + gap;
        }
        let groups = &self.snapshot.room_profiles.groups;
        if view
            .group
            .as_ref()
            .is_some_and(|g| !g.is_empty() && !groups.contains(g))
        {
            view.group = None;
        }
        let list_rect = Rect::from_min_size(pos2(x, rect.top()), vec2(list_width, rect.height()));
        let mut area = ui.new_child(
            egui::UiBuilder::new()
                .id(ui.id().with("favorite-filter-group"))
                .max_rect(list_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        area.spacing_mut().interact_size.y = rect.height();
        let title = match view.group.as_deref() {
            None => "全部分组",
            Some("") => "未分组",
            Some(name) => name,
        };
        egui::ComboBox::from_id_salt("groups")
            .width(list_width)
            .height(208.0)
            .truncate()
            .selected_text(title)
            .show_ui(&mut area, |ui| {
                ui.selectable_value(&mut view.group, None, "全部分组");
                ui.selectable_value(&mut view.group, Some(String::new()), "未分组");
                for group in groups {
                    ui.selectable_value(&mut view.group, Some(group.clone()), group);
                }
            });
        x += list_width + gap;
        let search = Rect::from_min_max(pos2(x, rect.top()), rect.max);
        let response = workbench_input(
            ui,
            search,
            &mut view.search,
            if tight {
                "搜索收藏"
            } else {
                "搜索主播、平台、房间或分组"
            },
            pal,
            true,
        );
        // An IME commit, Enter, or Escape in the search field never acts on a
        // previously selected launch target, even in the frame focus is lost.
        view.filter_focused = response.has_focus() || response.lost_focus();
        if view.filter_focused && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            view.search.clear();
            response.surrender_focus();
        }
    }

    pub(in crate::gui) fn filtered_favorite_indices(&mut self) -> Vec<usize> {
        let view = &mut self.favorite_view;
        let book = &self.snapshot.room_profiles;
        let search = view.search.trim().to_lowercase();
        let mut rows = Vec::with_capacity(self.snapshot.favorites.len());
        view.filtered_checks.clear();
        let now = health_now();
        for (index, item) in self.snapshot.favorites.iter().enumerate() {
            if !view.all_platforms && item.target.platform != self.platform {
                continue;
            }
            let profile = book.get(&item.target);
            if !view.matches(item, profile, &search) {
                continue;
            }
            if self.badge_networking {
                // Store positions only. The scheduler rotates over this list
                // even when "live only" currently hides every matching room.
                view.filtered_checks.push(index);
            }
            let (badge, fresh) = if !self.badges.is_empty() {
                let key = badges::room_key(&item.target);
                let badge = self.badges.get(&key).copied().unwrap_or(Badge::Unknown);
                let fresh = self
                    .badge_times
                    .get(&key)
                    .is_none_or(|at| now.saturating_sub(*at) < badges::BADGE_FRESH_SECS + 30);
                (badge, fresh)
            } else {
                (Badge::Unknown, false)
            };
            if view.live_only && (badge != Badge::Live || !fresh) {
                continue;
            }
            let star = profile.is_some_and(|p| p.starred);
            rows.push((!star, badge.favorite_rank(), item.name.as_str(), index));
        }
        rows.sort_unstable();
        rows.into_iter().map(|(_, _, _, index)| index).collect()
    }

    pub(super) fn favorite_update_text(&self, target: &Target) -> String {
        let key = badges::room_key(target);
        if self.badge_pending.contains(&key) {
            return "刷新中".to_owned();
        }
        if self.badges.get(&key) == Some(&Badge::Unknown) {
            return "待确认".to_owned();
        }
        self.badge_times
            .get(&key)
            .and_then(|&at| Timestamp::from_second(at as i64).ok())
            .map(|time| {
                time.to_zoned_datetime(TimeZone::system())
                    .strftime("%H:%M:%S")
                    .to_string()
            })
            .unwrap_or_default()
    }

    pub(super) fn room_short_description(&self, entry: &Favorite, watching: bool) -> String {
        let key = badges::room_key(&entry.target);
        let state = if watching {
            "正在观看"
        } else {
            self.badge_label(&entry.target).unwrap_or("待确认")
        };
        let mut lines = vec![
            entry.name.clone(),
            format!(
                "{} · 房间 {} · {state}",
                entry.target.platform.label(),
                entry.target.room
            ),
        ];
        if let Some(profile) = self.snapshot.room_profiles.entries.get(&key) {
            if !profile.group.is_empty() {
                lines.push(format!("分组 · {}", profile.group));
            }
            if profile.starred {
                lines.push("特别关注".into());
            }
            if profile.notify {
                lines.push("开播提醒已开启".into());
            }
            if profile.playback != Default::default() {
                lines.push("已自定义播放偏好".into());
            }
        }
        let checked = self.favorite_update_text(&entry.target);
        if !checked.is_empty() {
            lines.push(format!("房态更新 · {checked}"));
        }
        lines.push("右键或点击设置可编辑偏好".into());
        lines.join("\n")
    }
}
