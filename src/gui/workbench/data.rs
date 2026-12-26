//! 本地数据 / 平台状态 page: the original two-tab read-only data table
//! (BuildData in livehub-workbench-data.cs) with the Rust diagnostics preview
//! kept inside the same structure.

use super::*;
use crate::gui::data_page::{
    self, DataCategory, DataTab, build_time_text, build_version, executable_modified, size_text,
};

const TAB_H: f32 = 44.0;
const CARD_H: f32 = 640.0;
const HEADER_H: f32 = 20.0;
const ROW_H: f32 = 52.0;

fn data_columns(
    painter: &Painter,
    width: f32,
    snapshot: &data_page::DataSnapshot,
    body: &FontId,
    action: &FontId,
) -> [f32; 5] {
    let measured = |text: &str, font: &FontId| measure(painter, text, font).ceil();
    let category = (measured("↺  播放历史", action) + 16.0).max(width * 0.19);
    let modified = (measured("88-88 88:88", body) + 16.0).max(width * 0.21);
    let button = (measured("查看明细", action) + 18.0).max(76.0) + 16.0;
    let remaining = width - category - modified - button;
    let bytes = snapshot
        .categories
        .iter()
        .map(|entry| measured(&size_text(entry.bytes), body) + 16.0)
        .fold(width * 0.12, f32::max)
        .min(remaining - measured("相对位置", body) - 16.0);
    [category, remaining - bytes, bytes, modified, button]
}

fn data_cell(ui: &mut Ui, rect: Rect, text: String, font: FontId, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width());
    let galley = ui.painter().layout_job(job);
    let id = control_id(ui, "data-tooltip");
    if galley.elided {
        ui.interact(rect, id, Sense::hover())
            .on_hover_text(galley.text());
    }
    let pos = pos2(rect.left(), rect.center().y - galley.size().y * 0.5);
    ui.painter().with_clip_rect(rect).galley(pos, galley, color);
}

impl Launcher {
    pub(super) fn open_log_details(&mut self) {
        self.show_page(Page::Data);
        self.data_tab = DataTab::Local;
        self.data_category = DataCategory::Logs;
        self.data_detail = true;
        self.reveal_data_detail = true;
        // Discard the previous preview before starting a fresh scan. A session
        // mark may have created a new log since the last visit.
        self.invalidate_data_snapshot();
        self.refresh_data_snapshot();
    }

    pub(super) fn data_workbench_page(
        &mut self,
        ui: &mut Ui,
        host: Rect,
        _context: &egui::Context,
        pal: &Pal,
    ) {
        if self.data_tab == DataTab::Local && self.data_snapshot.is_none() {
            self.refresh_data_snapshot();
        }
        let width = host.width();
        // ---- tab row -----------------------------------------------------
        let local_tab = Rect::from_min_size(host.min, vec2(72.0, 36.0));
        let selected_local = self.data_tab == DataTab::Local;
        if button(
            ui,
            local_tab,
            "本地数据",
            if selected_local {
                Btn::Secondary
            } else {
                Btn::Tab
            },
            pal,
            true,
        )
        .clicked()
        {
            self.data_tab = DataTab::Local;
        }
        let diagnostic_tab = Rect::from_min_size(host.min + vec2(80.0, 0.0), vec2(96.0, 36.0));
        if button(
            ui,
            diagnostic_tab,
            "平台运行状态",
            if selected_local {
                Btn::Tab
            } else {
                Btn::Secondary
            },
            pal,
            true,
        )
        .clicked()
        {
            self.data_tab = DataTab::Platform;
            self.cleanup_confirm = false;
            self.reveal_data_detail = false;
        }
        // ---- scrolling content below the tabs ----------------------------
        let body = Rect::from_min_size(
            host.min + vec2(0.0, TAB_H),
            vec2(width, (host.height() - TAB_H).max(140.0)),
        );
        let mut area = child(ui, body);
        scroll_area(&mut area, "data-page", |ui| {
            let origin = ui.cursor().min;
            match self.data_tab {
                DataTab::Local => self.data_local_card(ui, origin, pal),
                DataTab::Platform => self.data_platform_card(ui, origin, pal),
            }
        });
    }

    fn data_local_card(&mut self, ui: &mut Ui, origin: egui::Pos2, pal: &Pal) {
        let width = (ui.available_width() - 17.0).max(320.0);
        let card = Rect::from_min_size(origin, vec2(width, CARD_H));
        rounded(ui.painter(), card, 10.0, pal.card);
        rounded_stroke(ui.painter(), card, 10.0, Stroke::new(1.0_f32, pal.border));
        let pad = 14.0;
        text_in(
            ui.painter(),
            Rect::from_min_size(card.min + vec2(pad, 12.0), vec2(400.0, 20.0)),
            "本地数据",
            font(12.0),
            pal.text,
            Align2::LEFT_CENTER,
        );
        text_in(
            ui.painter(),
            Rect::from_min_size(card.min + vec2(pad, 33.0), vec2(400.0, 20.0)),
            "收藏、历史、配置和运行文件",
            font(12.0),
            pal.text_secondary,
            Align2::LEFT_CENTER,
        );
        // Four header buttons (two Rust import entries + the original refresh
        // and open-folder actions). On a narrow window they move to a second row
        // so they never overlap the card title.
        let narrow = width < 720.0;
        let header_button_top = if narrow {
            card.top() + 54.0
        } else {
            card.top() + 10.0
        };
        let view = Rect::from_min_size(
            pos2(card.right() - pad - 108.0, header_button_top),
            vec2(108.0, 36.0),
        );
        let refresh = Rect::from_min_size(
            pos2(view.left() - 8.0 - 80.0, header_button_top),
            vec2(80.0, 36.0),
        );
        let import_legacy = Rect::from_min_size(
            pos2(refresh.left() - 8.0 - 122.0, header_button_top),
            vec2(122.0, 36.0),
        );
        let import_export = Rect::from_min_size(
            pos2(import_legacy.left() - 8.0 - 122.0, header_button_top),
            vec2(122.0, 36.0),
        );
        if button(
            ui,
            import_export,
            "导入原版数据…",
            Btn::Secondary,
            pal,
            self.storage_pending == 0,
        )
        .clicked()
        {
            self.import_original_data_dialog(ImportKind::FavoritesOrExport);
        }
        if button(
            ui,
            import_legacy,
            "导入原版历史…",
            Btn::Secondary,
            pal,
            self.storage_pending == 0,
        )
        .clicked()
        {
            self.import_original_data_dialog(ImportKind::LegacyHistory);
        }
        if button(ui, refresh, "刷新列表", Btn::Secondary, pal, true).clicked() {
            self.refresh_data_snapshot();
            if !self.data_snapshot_pending {
                self.set_status("文件任务较多，请稍后刷新列表。", true);
            }
        }
        if button(ui, view, "查看本地数据", Btn::Secondary, pal, true).clicked() {
            match open_data_folder(&self.snapshot.root) {
                Ok(()) => self.set_status("已在资源管理器中打开本程序的数据目录。", false),
                Err(error) => self.set_status(format!("无法打开数据目录：{error:#}"), true),
            }
        }
        let table_x = card.left() + 17.0;
        let table_width = width - 34.0;
        let table_top = card.top() + if narrow { 121.0 } else { 81.0 };
        let snapshot = self.data_snapshot.clone().unwrap_or_default();
        let body = font(11.0);
        let columns = data_columns(ui.painter(), table_width, &snapshot, &body, &font(12.0));
        let labels = ["数据类别", "相对位置", "占用", "最近更新", "操作"];
        let header = Rect::from_min_size(pos2(table_x, table_top), vec2(table_width, HEADER_H));
        rounded(ui.painter(), header, 4.0, pal.hover);
        let mut column_x = [0.0_f32; 5];
        let mut x = table_x;
        for (index, label) in labels.into_iter().enumerate() {
            column_x[index] = x;
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    pos2(x + 8.0, table_top),
                    vec2(columns[index] - 12.0, HEADER_H),
                ),
                label,
                font(11.0),
                pal.text_secondary,
                Align2::LEFT_CENTER,
            );
            x += columns[index];
        }
        let mut clicked_detail =
            std::mem::take(&mut self.reveal_data_detail).then_some(self.data_category);
        for (index, category) in DataCategory::ALL.into_iter().enumerate() {
            let row = Rect::from_min_size(
                pos2(table_x, table_top + HEADER_H + 18.0 + index as f32 * ROW_H),
                vec2(table_width, ROW_H),
            );
            if index % 2 == 0 {
                rounded(ui.painter(), row, 4.0, with_alpha(pal.hover, 0.35));
            }
            let view_data = snapshot
                .categories
                .iter()
                .find(|view| view.category == category);
            let (count_text, location, bytes, modified) = match view_data {
                Some(view) => (
                    view.unit.clone(),
                    view.location.clone(),
                    view.bytes,
                    view.modified,
                ),
                None => ("读取中…".to_owned(), "—".to_owned(), 0, None),
            };
            let icons = ["★", "↺", "≡", "▤", "⌘"];
            let icon = icons.get(index).copied().unwrap_or("");
            data_cell(
                ui,
                Rect::from_min_size(
                    pos2(column_x[0] + 8.0, row.top() + 8.0),
                    vec2(columns[0] - 12.0, 22.0),
                ),
                format!("{icon}  {}", category.title()),
                font(12.0),
                pal.text,
            );
            data_cell(
                ui,
                Rect::from_min_size(
                    pos2(column_x[0] + 8.0, row.top() + 27.0),
                    vec2(columns[0] - 12.0, 20.0),
                ),
                count_text,
                body.clone(),
                pal.text_secondary,
            );
            for (col, text) in [
                (1, location),
                (
                    2,
                    if bytes == 0 {
                        "—".to_owned()
                    } else {
                        size_text(bytes)
                    },
                ),
                (3, data_page::modified_text(modified)),
            ] {
                let rect = Rect::from_min_size(
                    pos2(column_x[col] + 8.0, row.top()),
                    vec2(columns[col] - 12.0, ROW_H),
                );
                data_cell(ui, rect, text, body.clone(), pal.text_secondary);
            }
            let detail_button = Rect::from_min_size(
                pos2(column_x[4] + 8.0, row.top() + (ROW_H - 30.0) / 2.0),
                vec2(columns[4] - 16.0, 30.0),
            );
            if button(ui, detail_button, "查看明细", Btn::Secondary, pal, true).clicked() {
                clicked_detail = Some(category);
            }
        }
        let note = match &snapshot.warning {
            Some(warning) => warning.clone(),
            None if self.data_snapshot_pending => "正在读取本地数据…".to_owned(),
            None if self.data_snapshot.is_none() => "文件任务繁忙，稍后自动重试。".to_owned(),
            None => "就绪 · 本地数据只读预览，未修改任何文件。".to_owned(),
        };
        data_cell(
            ui,
            Rect::from_min_size(card.min + vec2(17.0, 425.0), vec2(width - 34.0, 24.0)),
            note,
            font(11.0),
            if snapshot.warning.is_some() {
                pal.warning
            } else {
                pal.text_secondary
            },
        );
        // Maintenance strip.
        if clicked_detail.is_some() {
            self.cleanup_confirm = false;
        }
        let maintenance =
            Rect::from_min_size(card.min + vec2(17.0, 466.0), vec2(width - 34.0, 74.0));
        let text_width = maintenance.width() - if self.cleanup_confirm { 240.0 } else { 160.0 };
        rounded(ui.painter(), maintenance, 8.0, pal.hover);
        text_in(
            ui.painter(),
            Rect::from_min_size(maintenance.min + vec2(12.0, 10.0), vec2(text_width, 20.0)),
            "缓存与日志维护",
            font(12.0),
            pal.text,
            Align2::LEFT_CENTER,
        );
        text_in(
            ui.painter(),
            Rect::from_min_size(maintenance.min + vec2(12.0, 37.0), vec2(text_width, 20.0)),
            if self.cleanup_confirm {
                "清理缓存和日志？Esc 取消。"
            } else {
                "仅清理缓存和日志，保留个人数据和配置。"
            },
            font(11.0),
            pal.text_secondary,
            Align2::LEFT_CENTER,
        );
        let cleanup = Rect::from_min_size(
            pos2(
                maintenance.right() - 12.0 - 108.0,
                maintenance.top() + (74.0 - 36.0) / 2.0,
            ),
            vec2(108.0, 36.0),
        );
        // Keep cancel at the original hit target. A double-click or repeated
        // Enter on the first button must never confirm a destructive operation.
        let enabled = self.storage_pending == 0 && !self.data_cleanup_pending;
        let toggle = button(
            ui,
            cleanup,
            if self.cleanup_confirm {
                "取消"
            } else {
                "清理缓存和日志"
            },
            Btn::Secondary,
            pal,
            enabled,
        );
        if self.cleanup_confirm {
            let confirm = Rect::from_min_size(
                pos2(cleanup.left() - 96.0, cleanup.top()),
                vec2(88.0, cleanup.height()),
            );
            let submit = button(ui, confirm, "确认清理", Btn::Secondary, pal, enabled);
            if clicked_in_place(&toggle) || ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                self.cleanup_confirm = false;
            } else if clicked_in_place(&submit) {
                self.cleanup_confirm = false;
                self.cleanup_cache();
            }
        } else if clicked_in_place(&toggle) {
            self.cleanup_confirm = true;
        }
        // Build info.
        let build_top = card.top() + 550.0;
        text_in(
            ui.painter(),
            Rect::from_min_size(pos2(table_x, build_top), vec2(table_width, 19.0)),
            "构建信息",
            font(12.0),
            pal.text,
            Align2::LEFT_CENTER,
        );
        text_in(
            ui.painter(),
            Rect::from_min_size(pos2(table_x, build_top + 27.0), vec2(table_width, 19.0)),
            format!("Build 版本：{}", build_version()),
            font(11.0),
            pal.text_secondary,
            Align2::LEFT_CENTER,
        );
        text_in(
            ui.painter(),
            Rect::from_min_size(pos2(table_x, build_top + 54.0), vec2(table_width, 19.0)),
            format!(
                "构建来源时间（UTC）：{}",
                build_time_text(executable_modified())
            ),
            font(11.0),
            pal.text_secondary,
            Align2::LEFT_CENTER,
        );
        // Rust diagnostics preview for the selected category.
        let mut height = CARD_H;
        if let Some(category) = clicked_detail {
            self.data_category = category;
            self.data_detail = true;
            self.data_log_index = None;
            self.data_file_preview = None;
        }
        if self.data_detail {
            // The detail drawer is taller than the old 190px stub: every row of
            // the selected category (not only the first eight) must be reachable
            // with its own scrollbar.
            let panel =
                Rect::from_min_size(card.min + vec2(17.0, 640.0), vec2(width - 34.0, 330.0));
            rounded(ui.painter(), panel, 8.0, pal.hover);
            let view = snapshot
                .categories
                .iter()
                .find(|view| view.category == self.data_category);
            let title = format!(
                "{} · 只读明细（{}）",
                self.data_category.title(),
                view.map(|view| view.note.as_str()).unwrap_or("—")
            );
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    panel.min + vec2(12.0, 8.0),
                    vec2(panel.width() - 120.0, 20.0),
                ),
                &title,
                font(12.0),
                pal.text,
                Align2::LEFT_CENTER,
            );
            let close = Rect::from_min_size(
                pos2(panel.right() - 12.0 - 64.0, panel.top() + 8.0),
                vec2(64.0, 26.0),
            );
            if button(ui, close, "关闭", Btn::Secondary, pal, true).clicked() {
                self.data_detail = false;
            }
            let detail_rect = Rect::from_min_size(
                panel.min + vec2(8.0, 32.0),
                vec2(panel.width() - 16.0, 290.0),
            );
            let mut detail_ui = child(ui, detail_rect);
            detail_ui.shrink_clip_rect(detail_rect);
            egui::ScrollArea::vertical()
                .id_salt("workbench-all-data-details")
                .max_height(290.0)
                .show(&mut detail_ui, |ui| {
                    self.data_detail_card(ui);
                });
            if clicked_detail.is_some() {
                ui.scroll_to_rect(panel, Some(egui::Align::TOP));
            }
            height += 340.0;
        }
        ui.allocate_space(vec2(
            (card.width() + 17.0).max(ui.available_width()),
            height,
        ));
    }

    fn data_platform_card(&mut self, ui: &mut Ui, origin: egui::Pos2, pal: &Pal) {
        let width = (ui.available_width() - 17.0).max(320.0);
        let now = health_now();
        let mut height = 360.0;
        if self.data_platform_detail {
            height += 220.0;
        }
        let card = Rect::from_min_size(origin, vec2(width, height));
        rounded(ui.painter(), card, 10.0, pal.card);
        rounded_stroke(ui.painter(), card, 10.0, Stroke::new(1.0_f32, pal.border));
        let pad = 14.0;
        text_in(
            ui.painter(),
            Rect::from_min_size(card.min + vec2(pad, 12.0), vec2(300.0, 20.0)),
            "平台运行状态",
            font(12.0),
            pal.text,
            Align2::LEFT_CENTER,
        );
        let platform_items = [
            Platform::Bili.label(),
            Platform::Huya.label(),
            Platform::Douyu.label(),
            Platform::Douyin.label(),
        ];
        let mut selected = Platform::ALL
            .iter()
            .position(|platform| *platform == self.platform)
            .unwrap_or(0);
        let select = Rect::from_min_size(
            pos2(card.right() - pad - 112.0, card.top() + 10.0),
            vec2(112.0, 32.0),
        );
        if dropdown(
            ui,
            select,
            "data-platform",
            &mut selected,
            &platform_items,
            pal,
        )
        .changed()
        {
            self.platform = Platform::ALL[selected];
        }
        let observations = self.observations.rows(self.platform, now);
        let table_x = card.left() + 17.0;
        let table_width = width - 34.0;
        let table_top = card.top() + 52.0;
        let header = Rect::from_min_size(pos2(table_x, table_top), vec2(table_width, 18.0));
        rounded(ui.painter(), header, 4.0, pal.hover);
        let columns = [("环节", 0.26_f32), ("最近结果", 0.54), ("更新时间", 0.20)];
        let mut x = table_x;
        let mut column_x = [0.0_f32; 3];
        for (index, (label, fraction)) in columns.into_iter().enumerate() {
            column_x[index] = x;
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    pos2(x + 8.0, table_top),
                    vec2(table_width * fraction - 12.0, 18.0),
                ),
                label,
                font(11.0),
                pal.text_secondary,
                Align2::LEFT_CENTER,
            );
            x += table_width * fraction;
        }
        for (index, row) in observations.iter().enumerate() {
            let row_rect = Rect::from_min_size(
                pos2(table_x, table_top + 18.0 + index as f32 * 40.0),
                vec2(table_width, 40.0),
            );
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    pos2(column_x[0] + 8.0, row_rect.top()),
                    vec2(table_width * 0.26 - 12.0, 40.0),
                ),
                row.stage.label(),
                font(11.0),
                pal.text_secondary,
                Align2::LEFT_CENTER,
            );
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    pos2(column_x[1] + 8.0, row_rect.top()),
                    vec2(table_width * 0.54 - 12.0, 40.0),
                ),
                &row.result,
                font(11.0),
                if row.stale {
                    pal.warning
                } else {
                    pal.text_secondary
                },
                Align2::LEFT_CENTER,
            );
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    pos2(column_x[2] + 8.0, row_rect.top()),
                    vec2(table_width * 0.20 - 12.0, 40.0),
                ),
                &row.time,
                font(11.0),
                pal.text_secondary,
                Align2::LEFT_CENTER,
            );
            ui.painter().hline(
                row_rect.x_range(),
                row_rect.bottom() - 0.5,
                Stroke::new(1.0_f32, with_alpha(pal.border, 0.6)),
            );
        }
        let refresh = Rect::from_min_size(
            pos2(table_x, table_top + 18.0 + 3.0 * 40.0 + 8.0),
            vec2(96.0, 36.0),
        );
        let logs =
            Rect::from_min_size(pos2(refresh.right() + 8.0, refresh.top()), vec2(96.0, 36.0));
        if button(ui, refresh, "刷新运行状态", Btn::Secondary, pal, true).clicked() {
            if self.data_platform_detail {
                self.refresh_diagnostic_preview();
            }
            self.set_status("已刷新本地观测；此页不发起平台请求。", false);
        }
        let logs_label = if self.data_platform_detail {
            "收起诊断日志"
        } else {
            "查看诊断日志"
        };
        if button(ui, logs, logs_label, Btn::Secondary, pal, true).clicked() {
            self.data_platform_detail = !self.data_platform_detail;
            if self.data_platform_detail {
                self.refresh_diagnostic_preview();
            }
        }
        text_in(
            ui.painter(),
            Rect::from_min_size(
                pos2(table_x, refresh.bottom() + 8.0),
                vec2(table_width, 19.0),
            ),
            "这里展示本地最近观测，不发起平台请求；历史结果不能代表当前状态。",
            font(11.0),
            pal.text_secondary,
            Align2::LEFT_CENTER,
        );
        if self.data_platform_detail {
            if self.data_log_preview.is_none() {
                self.refresh_diagnostic_preview();
            }
            let panel = Rect::from_min_size(
                pos2(table_x, refresh.bottom() + 36.0),
                vec2(table_width, 170.0),
            );
            rounded(ui.painter(), panel, 8.0, pal.hover);
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    panel.min + vec2(12.0, 8.0),
                    vec2(panel.width() - 24.0, 20.0),
                ),
                "诊断日志 · 最近记录（已脱敏）",
                font(12.0),
                pal.text,
                Align2::LEFT_CENTER,
            );
            let preview = Rect::from_min_size(
                panel.min + vec2(12.0, 32.0),
                vec2(panel.width() - 24.0, 130.0),
            );
            let mut log_ui = child(ui, preview);
            log_ui.shrink_clip_rect(preview);
            egui::ScrollArea::vertical()
                .id_salt("platform-diagnostics")
                .stick_to_bottom(true)
                .show(&mut log_ui, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                self.data_log_preview
                                    .as_deref()
                                    .unwrap_or("正在读取诊断日志…"),
                            )
                            .font(font(11.0))
                            .color(pal.text_secondary),
                        )
                        .wrap(),
                    );
                });
        }
        ui.allocate_space(vec2(
            (card.width() + 17.0).max(ui.available_width()),
            height,
        ));
    }
}

impl Launcher {
    /// Import a C# launcher export (favourites array / structured document) or
    /// its platform-keyed history document through the shared dialogs.
    pub(super) fn import_original_data_dialog(&mut self, kind: ImportKind) {
        let filter = crate::gui::file_dialog::build_filter(&[("原版数据 JSON (*.json)", "*.json")]);
        let root = self.snapshot.root.clone();
        let title = match kind {
            ImportKind::FavoritesOrExport => "导入原版收藏/导出 JSON",
            ImportKind::LegacyHistory => "导入原版播放历史 JSON",
        };
        let Some(path) =
            crate::gui::file_dialog::open_file_name(&filter, title, Some(root.as_path()))
        else {
            self.set_status("已取消导入。", false);
            return;
        };
        if self.send_store(StoreAction::Import(path, kind)) {
            self.set_status("正在导入原版数据…", false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(
        app: &mut Launcher,
        ctx: &egui::Context,
        size: Vec2,
        time: f64,
        pointer: Option<(egui::Pos2, bool)>,
    ) -> egui::FullOutput {
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: Some(time),
            ..Default::default()
        };
        if let Some((pos, pressed)) = pointer {
            raw.events.push(egui::Event::PointerMoved(pos));
            raw.events.push(egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: Default::default(),
            });
        }
        ctx.run_ui(raw, |ui| app.render(ui.ctx()))
    }

    fn visible_label(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
        output
            .shapes
            .iter()
            .find_map(|shape| {
                let egui::epaint::Shape::Text(text) = &shape.shape else {
                    return None;
                };
                let pos = text.pos + text.galley.size() * 0.5;
                (text.galley.text().starts_with(label) && shape.clip_rect.contains(pos))
                    .then_some(pos)
            })
            .unwrap_or_else(|| panic!("missing visible label {label}"))
    }

    #[test]
    fn data_columns_fit_the_minimum_and_design_windows_at_maximum_font() {
        let ctx = egui::Context::default();
        theme::install_preview_fonts(&ctx);
        let dir = tempfile::tempdir().unwrap();
        let mut snapshot = data_page::build_snapshot(dir.path(), &[], &[], &Settings::default());
        let sizes = [3011, 1_048_575, 1_073_741_824, 10485760000, 0];
        for (entry, bytes) in snapshot.categories.iter_mut().zip(sizes) {
            entry.bytes = bytes;
        }
        let _ = ctx.run_ui(Default::default(), |ui| {
            for viewport in [MIN_SIZE, DESIGN_SIZE] {
                let width = viewport[0] - SIDEBAR_W - 2.0 * CONTENT_PAD - 8.0 - 17.0 - 34.0;
                for percent in theme::UI_FONT_PERCENT_STEPS {
                    let body = FontId::proportional(theme::scale_font_size(11.0, percent as f32));
                    let action = FontId::proportional(theme::scale_font_size(12.0, percent as f32));
                    let slots = data_columns(ui.painter(), width, &snapshot, &body, &action);
                    assert!((slots.iter().sum::<f32>() - width).abs() < 0.1);
                    assert!(slots[1] - 12.0 >= measure(ui.painter(), "相对位置", &body));
                    for bytes in sizes {
                        assert!(slots[2] - 12.0 >= measure(ui.painter(), &size_text(bytes), &body));
                    }
                    assert!(slots[3] - 12.0 >= measure(ui.painter(), "12-26 23:35", &body));
                    assert!(slots[4] - 16.0 >= measure(ui.painter(), "查看明细", &action));
                }
            }
        });
    }

    #[test]
    fn session_log_link_reveals_the_details_and_discards_the_previous_preview() {
        for size in [Vec2::from(MIN_SIZE), Vec2::from(DESIGN_SIZE)] {
            let dir = tempfile::tempdir().unwrap();
            let ctx = egui::Context::default();
            let mut app =
                Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
            app.show_page(Page::Sessions);
            app.data_tab = DataTab::Platform;
            app.data_log_index = Some(4);
            app.data_file_preview = Some("旧预览".into());
            let initial = frame(&mut app, &ctx, size, 0.0, None);
            let pos = visible_label(&initial, "查看诊断日志");
            let _ = frame(&mut app, &ctx, size, 0.1, Some((pos, true)));
            let _ = frame(&mut app, &ctx, size, 0.2, Some((pos, false)));
            assert_eq!(app.page, Page::Data);
            assert_eq!(app.data_tab, DataTab::Local);
            assert_eq!(app.data_category, DataCategory::Logs);
            assert!(app.data_file_preview.is_none() && app.data_log_index.is_none());
            let _ = frame(&mut app, &ctx, size, 0.3, None);
            let _ = frame(&mut app, &ctx, size, 1.3, None);
            let output = frame(&mut app, &ctx, size, 1.5, None);
            assert!(!app.reveal_data_detail);
            visible_label(&output, "日志 · 只读明细");
        }
    }

    #[test]
    fn double_clicking_maintenance_cannot_confirm_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        app.show_page(Page::Data);
        let size = vec2(1080.0, 860.0);
        let initial = frame(&mut app, &ctx, size, 0.0, None);
        let pos = visible_label(&initial, "清理缓存和日志");
        for (step, pressed) in [true, false, true, false].into_iter().enumerate() {
            let output = frame(
                &mut app,
                &ctx,
                size,
                (step + 1) as f64 * 0.045,
                Some((pos, pressed)),
            );
            if step == 1 {
                assert!(app.cleanup_confirm);
            }
            if step == 2 {
                let confirm = visible_label(&output, "确认清理");
                assert!(confirm.distance(pos) > 70.0);
            }
        }
        assert!(!app.cleanup_confirm && !app.data_cleanup_pending);
    }

    #[test]
    fn changing_data_tabs_neither_opens_logs_nor_leaves_cleanup_armed() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        app.show_page(Page::Data);
        app.data_snapshot = Some(Arc::new(data_page::build_snapshot(
            &app.snapshot.root,
            &[],
            &[],
            &app.snapshot.settings,
        )));
        app.data_detail = true;
        app.cleanup_confirm = true;
        let pos = pos2(SIDEBAR_W + CONTENT_PAD + 128.0, CHROME_H + 68.0);
        for (step, pressed) in [None, Some(true), Some(false)].into_iter().enumerate() {
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, DESIGN_SIZE.into())),
                time: Some(step as f64 * 0.1),
                ..Default::default()
            };
            if let Some(pressed) = pressed {
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                });
            }
            let _ = ctx.run_ui(raw, |ui| app.render(ui.ctx()));
        }
        assert_eq!(app.data_tab, DataTab::Platform);
        assert!(!app.cleanup_confirm);
        assert!(app.data_detail && !app.data_platform_detail);
        assert!(!app.data_log_preview_pending && app.data_log_preview.is_none());
    }
}
