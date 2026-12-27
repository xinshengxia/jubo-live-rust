//! Watch combinations are local. A restored room goes through the same
//! preference resolver and launcher as a normal click on a favorite.
use super::*;
use crate::multiview::{self, Command, Group};
use std::time::Instant;

enum Confirm {
    Save(Group),
    Open(Group),
    Close(Vec<SessionSnapshot>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::room_profiles::RoomProfile;
    use crate::playback::{LaunchOutcome, PlaybackControl, PlaybackEvent, PlaybackObserver};
    use crate::sessions::SessionLauncher;

    struct Fake;
    impl SessionLauncher for Fake {
        fn launch(
            &self,
            target: &Target,
            _: Player,
            options: &Settings,
            _: Option<&CookieVault>,
            _: &PlaybackControl,
            observer: PlaybackObserver,
        ) -> Result<LaunchOutcome> {
            assert!(!options.playback.monitor_room_state && !options.overlay.enabled);
            let pid = if target.platform == Platform::Bili {
                11
            } else {
                12
            };
            observer(PlaybackEvent::Playing {
                title: "fixture".into(),
                player_pid: pid,
            });
            Ok(LaunchOutcome {
                title: "fixture".into(),
                player_pid: pid,
            })
        }
    }

    fn group() -> Group {
        serde_json::from_str(r#"{"version":1,"layout":2,"rooms":[{"room":"bili:1001","player":"mpv","quality":"best"},{"room":"huya:demo","player":"potplayer","quality":"low"}]}"#).unwrap()
    }

    #[test]
    fn multiview_restore_launches_valid_rooms_once_and_respects_local_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let store = Store::open(tmp.path().join("data")).unwrap();
        let mut app = Launcher::from_context(&context, store);
        app.sessions = SessionManager::with_launcher(Arc::new(Fake));
        let dummy = tmp.path().join("placeholder");
        std::fs::write(&dummy, b"placeholder").unwrap();
        app.snapshot.settings.mpv = Some(dummy.clone());
        app.snapshot.settings.potplayer = Some(dummy);
        app.snapshot.settings.overlay.enabled = false;
        app.snapshot.settings.playback.monitor_room_state = false;
        let mut profiles = room_options::Profiles::default();
        let mut choices = RoomProfile::default();
        choices.playback.player = Some(Player::Mpv);
        choices.playback.quality = Some(Quality::High);
        profiles.entries.insert("huya:demo".into(), choices);
        app.snapshot.room_profiles = Arc::new(profiles);
        let original = app.snapshot.settings.clone();
        app.open_multi(group(), &context);
        let deadline = Instant::now() + Duration::from_secs(3);
        let active = loop {
            assert!(Instant::now() < deadline);
            let rows = app.sessions.snapshots();
            if rows.len() == 2 && rows.iter().all(|r| r.phase == SessionPhase::Playing) {
                break rows;
            }
            thread::sleep(Duration::from_millis(4));
        };
        assert_eq!(app.snapshot.settings, original);
        let second = active
            .iter()
            .find(|s| s.target.platform == Platform::Huya)
            .unwrap();
        assert_eq!(second.player, Player::Mpv);
        assert_eq!(second.target.quality, Quality::High);
        assert!(app.multi.pending_layout.is_some());
        app.open_multi(group(), &context);
        assert_eq!(app.sessions.snapshots().len(), 2);
        // The stub launcher has no process owner. It cannot authorize real control.
        assert_eq!(
            multiview::send(&app.sessions, &active, Command::Close, None),
            0
        );
        assert!(app.send_store(StoreAction::SaveMulti(Group::capture(&active, 2).unwrap())));
        let deadline = Instant::now() + Duration::from_secs(3);
        while app.storage_pending > 0 {
            assert!(Instant::now() < deadline);
            app.poll_events();
            thread::sleep(Duration::from_millis(4));
        }
        assert_eq!(
            Group::load(&app.snapshot.root)
                .unwrap()
                .unwrap()
                .rooms
                .len(),
            2
        );
    }

    #[test]
    fn multiview_menu_opens_a_confirmation_without_launching_on_pointer_down() {
        let tmp = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let store = Store::open(tmp.path().join("data")).unwrap();
        let mut app = Launcher::from_context(&context, store);
        app.sessions = SessionManager::with_launcher(Arc::new(Fake));
        group().save(&app.snapshot.root).unwrap();
        app.show_page(Page::Sessions);
        let mut step = 0;
        let mut run = |event: Option<(egui::Pos2, bool)>| {
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, MIN_SIZE.into())),
                time: Some(step as f64 * 0.2),
                ..Default::default()
            };
            if let Some((pos, pressed)) = event {
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: Default::default(),
                });
            }
            step += 1;
            context.run(raw, |ctx| app.render(ctx))
        };
        let text_position = |out: egui::FullOutput, name: &str| {
            out.shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::epaint::Shape::Text(text) if text.galley.text() == name => {
                        Some(text.pos + text.galley.size() * 0.5)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {name}"))
        };
        run(None);
        let menu = text_position(run(None), "多看管理");
        run(Some((menu, true)));
        run(Some((menu, false)));
        let open = text_position(run(None), "打开上次组合…");
        run(Some((open, true)));
        run(Some((open, false)));
        run(None);
        let cancel = text_position(run(None), "取消");
        run(Some((cancel, true)));
        run(Some((cancel, false)));
        assert!(app.multi.confirm.is_none());
        assert!(app.sessions.snapshots().is_empty());
    }
}

#[derive(Default)]
pub(super) struct Panel {
    layout: u8,
    confirm: Option<Confirm>,
    pending_layout: Option<(Instant, Vec<String>)>,
    delivery: Option<Receiver<(usize, usize, Command)>>,
}

impl Launcher {
    pub(super) fn multi_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("多看管理", |ui| {
            let mut all = self.sessions.snapshots();
            all.retain(|s| s.phase == SessionPhase::Playing && s.player_pid.is_some());
            let selected = self.session_selected.clone();
            all.sort_by_key(|s| Some(&s.id) != selected.as_ref());
            let playing: Vec<_> = all
                .iter()
                .filter(|s| s.player == Player::Mpv)
                .cloned()
                .collect();
            let any = !playing.is_empty();
            let many = playing.len() > 1;
            let can_focus = many && playing.iter().any(|row| Some(&row.id) == selected.as_ref());
            let can_send = self.multi.delivery.is_none();
            ui.small(format!("正在播放的 mpv · {} 场", playing.len()));
            // Don't retarget mouse-up to a new room after a table change.
            let ids: Vec<_> = all.iter().map(|s| &s.id).collect();
            ui.push_id((&ids, &selected), |ui| {
                ui.vertical(|ui| {
                    for (layout, label) in [(2, "双窗并排"), (4, "四宫格排列")] {
                        if ui.add_enabled(many, egui::Button::new(label)).clicked() {
                            self.multi.pending_layout = None;
                            self.arrange_multi(&playing, layout);
                            ui.close();
                        }
                    }
                    ui.separator();
                    for (command, label, focus) in [
                        (Command::Quiet, "只听选中直播", true),
                        (Command::Economy, "只听选中直播，副窗省资源", true),
                        (Command::Normal, "恢复原声音和画质", false),
                        (Command::Pause, "全部暂停", false),
                        (Command::Resume, "恢复本次暂停", false),
                    ] {
                        let active = can_send && if focus { can_focus } else { any };
                        if ui.add_enabled(active, egui::Button::new(label)).clicked() {
                            self.multi_request(
                                playing.clone(),
                                command,
                                if focus { selected.clone() } else { None },
                            );
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui
                        .add_enabled(
                            all.len() >= 2 && self.storage_pending == 0,
                            egui::Button::new("保存当前组合…"),
                        )
                        .clicked()
                    {
                        match Group::capture(&all, self.multi.layout) {
                            Ok(group) => self.multi.confirm = Some(Confirm::Save(group)),
                            Err(_) => self.set_status("需要至少两个不同的在播房间。", false),
                        }
                        ui.close();
                    }
                    if self.multi.pending_layout.is_some() {
                        if ui.button("取消后续排列").clicked() {
                            self.multi.pending_layout = None;
                            self.set_status("已取消后续排列，已启动的直播不受影响。", false);
                            ui.close();
                        }
                    } else if ui
                        .add_enabled(
                            self.storage_pending == 0 && self.player_setup_for_room.is_none(),
                            egui::Button::new("打开上次组合…"),
                        )
                        .clicked()
                    {
                        match Group::load(&self.snapshot.root) {
                            Ok(Some(group)) => self.multi.confirm = Some(Confirm::Open(group)),
                            Ok(None) => self.set_status("请先保存一个多看组合。", false),
                            Err(_) => {
                                self.set_status("无法读取多看组合，请检查文件是否完整。", true)
                            }
                        }
                        ui.close();
                    }
                    if ui
                        .add_enabled(any && can_send, egui::Button::new("关闭全部受控 mpv…"))
                        .clicked()
                    {
                        self.multi.confirm = Some(Confirm::Close(playing));
                        ui.close();
                    }
                    if all.iter().any(|s| s.player == Player::PotPlayer) {
                        ui.small("PotPlayer 可保存组合，暂不批量控制");
                    }
                });
            });
        });
    }

    pub(super) fn multi_confirmation(&mut self, context: &egui::Context) {
        let Some(prompt) = self.multi.confirm.take() else {
            return;
        };
        let mut accept = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::new("multiview-confirm")).show(context, |ui| {
            ui.set_width((context.content_rect().width() - 72.0).clamp(285.0, 420.0));
            ui.heading("多看管理");
            match &prompt {
                Confirm::Close(rows) => {
                    ui.label(format!("关闭这 {} 场 mpv 直播？", rows.len()));
                    ui.label("已切换媒体、含其他播放项的窗口和 PotPlayer 将跳过。");
                }
                Confirm::Save(group) | Confirm::Open(group) => {
                    if matches!(&prompt, Confirm::Save(_)) {
                        ui.label("按以下顺序保存本地组合，替换上次组合？");
                        ui.small("最多四场，优先选中和最近打开的直播。");
                    } else {
                        ui.label("打开以下组合？");
                        ui.small("已在看的房间会复用。新开的房间优先使用各自偏好。");
                    }
                    ui.separator();
                    let mode = match group.layout {
                        2 => "双窗并排",
                        4 => "四宫格",
                        _ => "不自动排列",
                    };
                    ui.label(format!("{mode} · 仅排列普通 mpv 窗口"));
                    for room in &group.rooms {
                        ui.add(
                            egui::Label::new(format!("{}   ·   {}", room.room, room.player))
                                .truncate(),
                        )
                        .on_hover_text(&room.room);
                    }
                }
            }
            ui.separator();
            ui.horizontal(|ui| {
                cancel = ui.button("取消").clicked();
                let label = match &prompt {
                    Confirm::Close(_) => "确认关闭",
                    Confirm::Open(_) => "打开组合",
                    Confirm::Save(_) => "确认保存",
                };
                accept = ui.button(label).clicked();
            });
        });
        if cancel || modal.should_close() {
            return;
        }
        if !accept {
            self.multi.confirm = Some(prompt);
            return;
        }
        match prompt {
            Confirm::Close(rows) => {
                self.multi.pending_layout = None;
                self.multi_request(rows, Command::Close, None);
            }
            Confirm::Save(group) => {
                self.send_store(StoreAction::SaveMulti(group));
            }
            Confirm::Open(group) => self.open_multi(group, context),
        }
    }

    fn multi_request(
        &mut self,
        rows: Vec<SessionSnapshot>,
        command: Command,
        main: Option<String>,
    ) {
        if self.multi.delivery.is_some() {
            return;
        }
        let sessions = self.sessions.clone();
        let (tx, rx) = mpsc::channel();
        let result = thread::Builder::new()
            .name("multiview".into())
            .spawn(move || {
                let sent = multiview::send(&sessions, &rows, command, main.as_deref());
                let _ = tx.send((sent, rows.len(), command));
            });
        if result.is_ok() {
            self.multi.delivery = Some(rx);
        } else {
            self.set_status("暂时无法发送多看操作。", true);
        }
    }

    fn arrange_multi(&mut self, rows: &[SessionSnapshot], layout: u8) {
        let count = multiview::arrange(&self.sessions, rows, layout);
        if count >= 2 {
            self.multi.layout = layout;
            self.set_status(
                format!("已请求排列 {count} 个 mpv 窗口。选中直播优先，其余按最近打开排序。"),
                false,
            );
        } else {
            self.set_status(
                "请先打开两个普通 mpv 窗口，退出全屏、最大化或最小化。",
                false,
            );
        }
    }

    fn open_multi(&mut self, group: Group, context: &egui::Context) {
        if self.player_setup_for_room.is_some() || self.storage_pending > 0 {
            self.set_status("请先完成设置和保存后再试。", false);
            return;
        }
        let mut ids = Vec::new();
        let mut failed = 0;
        for room in &group.rooms {
            let Ok(target) = room.target() else {
                failed += 1;
                continue;
            };
            let live = self.sessions.snapshots();
            if let Some(active) = live.iter().find(|s| {
                !s.phase.is_terminal()
                    && s.phase != SessionPhase::Stopping
                    && crate::core::same_room(&s.target, &target)
            }) {
                if active.player == Player::Mpv {
                    ids.push(active.id.clone())
                }
                continue;
            }
            let (target, player, settings) = self.room_launch(target, room.player, None);
            if playback::find_player(player, &settings).is_err() {
                failed += 1;
                continue;
            }
            let last = self.recent_start.clone();
            self.start_playback_with(target, player, settings, context);
            if self.recent_start == last {
                failed += 1;
                continue;
            }
            if player == Player::Mpv
                && let Some((_, id)) = &self.recent_start
            {
                ids.push(id.clone());
            }
        }
        if group.layout != 0 && ids.len() >= 2 {
            self.multi.layout = group.layout;
            self.multi.pending_layout = Some((Instant::now() + Duration::from_secs(30), ids));
            context.request_repaint();
        }
        if failed > 0 {
            self.set_status(
                format!("组合中有 {failed} 场未打开，请检查播放器设置与房间状态。"),
                true,
            );
        } else {
            self.set_status("已请求打开组合，可在观看会话中查看各场进度。", false);
        }
    }

    pub(super) fn poll_multi_view(&mut self, context: &egui::Context) {
        if let Some(rx) = self.multi.delivery.take() {
            match rx.try_recv() {
                Ok((sent, count, command)) => {
                    let details = if command == Command::Close {
                        "新媒体和多项播放列表不会被关闭。"
                    } else {
                        "手动静音或暂停会保留。"
                    };
                    self.set_status(
                        format!("已向 {sent} / {count} 场 mpv 发送请求。{details}"),
                        sent == 0,
                    );
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.multi.delivery = Some(rx);
                    context.request_repaint_after(Duration::from_millis(80));
                }
                Err(mpsc::TryRecvError::Disconnected) => self.set_status("多看请求未完成。", true),
            }
        }
        let Some((until, ids)) = self.multi.pending_layout.take() else {
            return;
        };
        let rows: Vec<_> = ids
            .iter()
            .filter_map(|id| self.sessions.snapshot(id))
            .filter(|s| !s.phase.is_terminal() && s.phase != SessionPhase::Stopping)
            .collect();
        if rows.len() < 2 {
            return;
        }
        if Instant::now() < until
            && rows
                .iter()
                .any(|s| !multiview::available(&self.sessions, s))
        {
            self.multi.pending_layout = Some((until, ids));
            context.request_repaint_after(Duration::from_millis(400));
        } else {
            self.arrange_multi(&rows, self.multi.layout);
        }
    }
}
