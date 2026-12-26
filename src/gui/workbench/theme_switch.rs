//! Persistent launcher appearance, accessible from every page.
use super::*;

fn theme_icon(painter: &Painter, center: egui::Pos2, dark: bool, color: Color32) {
    let stroke = Stroke::new(1.45_f32, color);
    let radial = |degrees: f32| Vec2::angled(degrees.to_radians());
    if dark {
        // Two arcs share their endpoints. No icon font or platform emoji.
        let r = 6.5;
        let start = radial(-110.0);
        let end = radial(20.0);
        let inner = center + (start + end) * r;
        let outer_arc = (0..=20).map(|i| center + radial(-110.0 - 230.0 * i as f32 / 20.0) * r);
        let inner_arc = (1..=12).map(|i| inner + radial(70.0 + 130.0 * i as f32 / 12.0) * r);
        painter.add(egui::Shape::line(
            outer_arc.chain(inner_arc).collect(),
            stroke,
        ));
    } else {
        painter.circle_stroke(center, 3.4, stroke);
        for n in 0..8 {
            let ray = radial(45.0 * n as f32);
            painter.line_segment([center + ray * 5.3, center + ray * 7.4], stroke);
        }
    }
}

impl Launcher {
    pub(super) fn choose_theme(&mut self, ctx: &egui::Context, dark: bool) {
        if dark != self.dark && self.send_store(StoreAction::SaveDarkMode(dark)) {
            self.dark = dark;
            // Paint the next complete frame with the new palette. No dialog,
            // page navigation, player restart or unrelated settings write.
            ctx.request_repaint();
        }
    }

    pub(super) fn sidebar_theme(&mut self, ui: &mut Ui, rect: Rect, pal: &Pal) {
        rounded(ui.painter(), rect, 10.0, pal.surface);
        rounded_stroke(ui.painter(), rect, 10.0, Stroke::new(1.0_f32, pal.border));
        let half = rect.width() / 2.0;
        for (dark, label, description) in [(false, "浅色", "浅色主题"), (true, "深色", "深色主题")]
        {
            let hit = Rect::from_min_size(
                rect.min + vec2(if dark { half } else { 0.0 }, 0.0),
                vec2(half, rect.height()),
            );
            let selected = pal.dark == dark;
            let response = ui
                .interact(hit, Id::new(("sidebar-theme", dark)), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(if selected {
                    format!("当前为{description}")
                } else {
                    format!("切换到{description}")
                });
            response.widget_info(|| {
                WidgetInfo::selected(WidgetType::RadioButton, true, selected, description)
            });
            let paint = hit.shrink(3.0);
            let fore = if selected {
                rounded(ui.painter(), paint, 7.0, pal.selection);
                pal.selection_text
            } else {
                if response.hovered() || response.is_pointer_button_down_on() {
                    rounded(ui.painter(), paint, 7.0, pal.hover);
                }
                pal.text
            };
            theme_icon(ui.painter(), hit.center() - vec2(16.0, 0.0), dark, fore);
            let text =
                Rect::from_center_size(hit.center() + vec2(10.0, 0.0), vec2(35.0, paint.height()));
            text_in(
                ui.painter(),
                text,
                label,
                if selected { bold(12.0) } else { font(12.0) },
                fore,
                Align2::CENTER_CENTER,
            );
            focus_outline(ui, &response, 7.0, pal);
            if response.clicked() {
                self.choose_theme(ui.ctx(), dark);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(app: &mut Launcher, ctx: &egui::Context, size: Vec2, events: Vec<egui::Event>) {
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| app.render(ctx),
        );
    }
    fn click(app: &mut Launcher, ctx: &egui::Context, size: Vec2, dark: bool) {
        let button = ctx
            .read_response(Id::new(("sidebar-theme", dark)))
            .expect("theme control");
        let pos = button.rect.center();
        for pressed in [true, false] {
            frame(
                app,
                ctx,
                size,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::default(),
                    },
                ],
            );
        }
    }
    fn settle(app: &mut Launcher) {
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while app.storage_pending > 0 && std::time::Instant::now() < deadline {
            app.poll_events();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.storage_pending, 0);
    }
    #[test]
    fn closing_waits_for_writes_and_a_failed_save_keeps_the_launcher_open() {
        for success in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let ctx = egui::Context::default();
            let root = temp.path().join("store");
            let mut app = Launcher::from_context(&ctx, Store::open(root.clone()).unwrap());
            app.storage_pending = 1;
            let mut closing = egui::RawInput::default();
            closing
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .events
                .push(egui::ViewportEvent::Close);
            let output = ctx.run_ui(closing, |ui| app.render(ui.ctx()));
            assert!(app.close_after_save);
            assert!(
                output.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&egui::ViewportCommand::CancelClose)
            );
            app.event_sender
                .send(Event::Storage {
                    snapshot: Snapshot::from_store(&Store::open(root).unwrap()),
                    message: if success {
                        Ok("合成保存完成".into())
                    } else {
                        Err("合成保存失败".into())
                    },
                    quiet: true,
                    resume_room: None,
                })
                .unwrap();
            let output = ctx.run_ui(Default::default(), |ui| app.render(ui.ctx()));
            assert!(!app.close_after_save);
            assert_eq!(app.status_error, !success);
            assert_eq!(
                output.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&egui::ViewportCommand::Close),
                success
            );
        }
    }

    #[test]
    fn failed_theme_and_quick_sc_saves_can_be_retried_without_losing_drafts() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let root = temp.path().join("store");
        let mut store = Store::open(root.clone()).unwrap();
        store.save_dark_mode(true).unwrap();
        let mut app = Launcher::from_context(&ctx, store);
        app.blocked_keyword_text = "未提交的合成词".into();
        let state = root.join("state.json");
        let good = std::fs::read(&state).unwrap();
        let broken = b"{broken";
        std::fs::write(&state, broken).unwrap();
        app.choose_theme(&ctx, false);
        app.change_quick_sc(ScMode::Badge);
        assert!(!app.dark);
        assert_eq!(app.overlay_draft.sc_mode, ScMode::Badge);
        settle(&mut app);
        assert!(app.status_error && app.dark);
        assert_eq!(app.launch_settings().overlay.sc_mode, ScMode::Full);
        assert_eq!(app.blocked_keyword_text, "未提交的合成词");
        assert_eq!(std::fs::read(&state).unwrap(), broken);

        std::fs::write(&state, good).unwrap();
        app.choose_theme(&ctx, false);
        app.change_quick_sc(ScMode::Badge);
        assert_eq!(app.storage_pending, 2);
        settle(&mut app);
        let reopened = Store::open(root).unwrap();
        assert!(!app.dark && !reopened.settings().dark_mode);
        assert_eq!(reopened.settings().overlay.sc_mode, ScMode::Badge);
        assert_eq!(app.blocked_keyword_text, "未提交的合成词");
    }

    #[test]
    fn storage_refresh_updates_saved_player_paths_but_keeps_unsubmitted_edits() {
        use crate::core::PlayerTool;
        let temp = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let root = temp.path().join("store");
        let mut app = Launcher::from_context(&ctx, Store::open(root.clone()).unwrap());
        app.potplayer_path = "pending-choice.exe".into();
        app.players_path_dialog = Some((file_dialog::ToolKind::Mpv, "new-draft.exe".into()));
        let mut other = Store::open(root).unwrap();
        other
            .save_tool_paths([
                (PlayerTool::Mpv, "updated-mpv.exe".into()),
                (PlayerTool::PotPlayer, "updated-pot.exe".into()),
                (PlayerTool::YtDlp, "updated-helper.exe".into()),
            ])
            .unwrap();
        app.send_store(StoreAction::Refresh);
        settle(&mut app);
        assert_eq!(app.mpv_path, "updated-mpv.exe");
        assert_eq!(app.ytdlp_path, "updated-helper.exe");
        assert_eq!(app.potplayer_path, "pending-choice.exe");
        assert_eq!(app.players_path_dialog.unwrap().1, "new-draft.exe");
        assert_eq!(
            app.snapshot.settings.potplayer,
            Some("updated-pot.exe".into())
        );
    }

    #[test]
    fn both_theme_buttons_switch_in_place_save_and_ignore_the_selected_side() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(temp.path().to_owned()).unwrap());
        let size = Vec2::from(MIN_SIZE);
        app.show_page(Page::Sessions);
        let old = app.snapshot.settings.clone();
        assert!(old.dark_mode);
        frame(&mut app, &ctx, size, vec![]);
        click(&mut app, &ctx, size, true);
        assert_eq!(app.storage_pending, 0);
        click(&mut app, &ctx, size, false);
        assert!(!app.dark);
        assert_eq!(app.page, Page::Sessions);
        settle(&mut app);
        let mut expected = old.clone();
        expected.dark_mode = false;
        assert_eq!(
            *Store::open(temp.path().to_owned()).unwrap().settings(),
            expected
        );
        let ctx = egui::Context::default();
        let mut reopened =
            Launcher::from_context(&ctx, Store::open(temp.path().to_owned()).unwrap());
        assert!(!reopened.dark);
        frame(&mut reopened, &ctx, Vec2::from(DESIGN_SIZE), vec![]);
        click(&mut reopened, &ctx, Vec2::from(DESIGN_SIZE), true);
        assert!(reopened.dark);
        settle(&mut reopened);
        assert_eq!(
            *Store::open(temp.path().to_owned()).unwrap().settings(),
            old
        );
    }
    #[test]
    fn controls_stay_visible_and_clear_of_navigation_and_updates_at_compact_breakpoint() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(temp.path().to_owned()).unwrap());
        for height in [520.0, 560.0, 600.0, 633.0, 634.0, 660.0, 720.0, 920.0] {
            let size = vec2(760.0, height);
            frame(&mut app, &ctx, size, vec![]);
            let bounds = |id| ctx.read_response(id).expect("visible sidebar button").rect;
            let light = bounds(Id::new(("sidebar-theme", false)));
            let dark = bounds(Id::new(("sidebar-theme", true)));
            assert!(light.right() <= dark.left() && dark.right() < SIDEBAR_W);
            assert!(light.height() >= 32.0 && light.width() >= 70.0);
            let mut previous = light.bottom();
            for page in Page::ALL.into_iter().filter(|&p| p != Page::Updates) {
                let item = bounds(Id::new(("nav", page.key())));
                assert!(item.top() > previous && item.height() >= 28.0);
                previous = item.bottom();
            }
            assert!(
                previous + 6.0 <= height - 90.0,
                "navigation overflow at {height}"
            );
        }
    }
}
