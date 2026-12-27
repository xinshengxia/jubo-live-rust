use super::*;
use crate::room_state::RoomState;
use egui::{Event, FullOutput, Key, Modifiers, Pos2, RawInput, Rect, vec2};

fn setup() -> (Launcher, egui::Context, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("test")).unwrap();
    for (platform, name) in [
        (Platform::Bili, "A"),
        (Platform::Huya, "Beta"),
        (Platform::Douyu, "C"),
        (Platform::Douyin, "D"),
    ] {
        store
            .add_favorite(name.into(), Target::new(platform, "123").unwrap())
            .unwrap();
    }
    let mut settings = store.settings().clone();
    settings.mpv = Some(dir.path().join("no-mpv.exe"));
    settings.potplayer = Some(dir.path().join("no-potplayer.exe"));
    store.save_settings(settings).unwrap();
    let favorite = store.favorites()[1].clone();
    store
        .save_room_profile(RoomEdit {
            favorite,
            was_favorite: true,
            before: RoomProfile::default(),
            draft: RoomProfile {
                group: "合成组".into(),
                starred: true,
                notify: true,
                playback: RoomPlayback {
                    player: Some(Player::PotPlayer),
                    quality: Some(Quality::Low),
                    danmaku: Some(RoomChat::Off),
                    sc_mode: Some(ScMode::Compact),
                    buffer: Some(BufferMode::Stable),
                    enhancement: Some(RoomEnhancement::High),
                    audio_device: None,
                },
            },
        })
        .unwrap();
    let ctx = egui::Context::default();
    let app = Launcher::from_context(&ctx, store);
    (app, ctx, dir)
}

fn frame(app: &mut Launcher, ctx: &egui::Context, events: Vec<Event>) -> FullOutput {
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, DESIGN_SIZE.into())),
        events,
        ..Default::default()
    };
    ctx.run_ui(raw, |ui| app.render(ui.ctx()))
}

fn find(out: &FullOutput, label: &str) -> Pos2 {
    out.shapes
        .iter()
        .find_map(|shape| {
            let egui::epaint::Shape::Text(text) = &shape.shape else {
                return None;
            };
            let pos = text.pos + text.galley.size() * 0.5;
            (text.galley.text() == label && shape.clip_rect.contains(pos)).then_some(pos)
        })
        .unwrap_or_else(|| panic!("missing {label}"))
}

fn press(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn release(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn point(pos: Pos2, pressed: bool) -> Vec<Event> {
    vec![
        Event::PointerMoved(pos),
        Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        },
    ]
}

fn click(app: &mut Launcher, ctx: &egui::Context, label: &str) {
    let _ = frame(app, ctx, vec![]);
    let pos = find(&frame(app, ctx, vec![]), label);
    let _ = frame(app, ctx, point(pos, true));
    let _ = frame(app, ctx, point(pos, false));
}

fn settle(app: &mut Launcher) {
    let until = Instant::now() + Duration::from_secs(4);
    while app.storage_pending > 0 && Instant::now() < until {
        app.poll_events();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(app.storage_pending, 0);
}

#[test]
fn combined_list_handles_equal_room_numbers_stars_groups_and_freshness() {
    let (mut app, _ctx, _dir) = setup();
    app.apply_badge_result("bili:123".into(), Ok(RoomState::Live));
    app.apply_badge_result("huya:123".into(), Ok(RoomState::Offline));
    app.apply_badge_result("douyu:123".into(), Ok(RoomState::Replay));
    app.apply_badge_result("douyin:123".into(), Ok(RoomState::Unknown));
    assert_eq!(app.filtered_favorite_indices(), [1, 0, 2, 3]);
    app.favorite_view.live_only = true;
    assert_eq!(app.filtered_favorite_indices(), [0]);
    app.badge_times
        .insert("bili:123".into(), health_now().saturating_sub(151));
    assert!(app.filtered_favorite_indices().is_empty());
    app.favorite_view.live_only = false;
    app.favorite_view.search = "bEtA".into();
    assert_eq!(app.filtered_favorite_indices(), [1]);
    app.favorite_view.search = " 123  ".into();
    app.favorite_view.group = Some("合成组".into());
    assert_eq!(app.filtered_favorite_indices(), [1]);
    app.favorite_view.group = Some(String::new());
    assert_eq!(app.filtered_favorite_indices(), [0, 2, 3]);
    app.favorite_view.group = None;
    app.favorite_view.starred_only = true;
    assert_eq!(app.filtered_favorite_indices(), [1]);
    app.favorite_view.platform = Some(Platform::Douyin);
    assert!(app.filtered_favorite_indices().is_empty());
    app.favorite_view.starred_only = false;
    assert_eq!(app.filtered_favorite_indices(), [3]);
    assert_eq!(app.snapshot.favorites[0].name, "A");
    assert!(app.badge_pending.is_empty());
}

#[test]
fn opening_alert_is_opt_in_quiet_on_startup_and_deduplicated() {
    let (mut app, ctx, _dir) = setup();
    let huya = "huya:123";
    for state in [RoomState::Live, RoomState::Unknown, RoomState::Live] {
        app.apply_badge_result(huya.into(), Ok(state));
    }
    app.apply_badge_result("bili:123".into(), Ok(RoomState::Offline));
    app.apply_badge_result("bili:123".into(), Ok(RoomState::Live));
    assert!(app.favorite_view.notes.is_empty());
    for _ in 0..3 {
        app.apply_badge_result(huya.into(), Ok(RoomState::Offline));
        app.apply_badge_result(huya.into(), Ok(RoomState::Live));
    }
    assert_eq!(app.favorite_view.notes.len(), 1);
    assert_eq!(app.favorite_view.notes[0].0.name, "Beta");
    assert!(app.favorite_view.request_attention);
    let _ = frame(&mut app, &ctx, vec![]);
    app.apply_badge_result(huya.into(), Ok(RoomState::Offline));
    let _ = frame(&mut app, &ctx, vec![]);
    assert!(app.favorite_view.notes.is_empty());
}

#[test]
fn modal_saves_the_correct_profile_and_reset_preserves_group_and_alert() {
    let (mut app, ctx, _dir) = setup();
    let profile_path = app.snapshot.root.join("room-preferences.json");
    let previous = std::fs::read(&profile_path).unwrap();
    click(&mut app, &ctx, "设置");
    let editor = app.favorite_view.editor.as_ref().unwrap();
    assert_eq!(editor.edit.favorite.target.platform, Platform::Huya);
    click(&mut app, &ctx, "恢复全局播放设置");
    assert_eq!(
        app.favorite_view
            .editor
            .as_ref()
            .unwrap()
            .edit
            .draft
            .playback,
        RoomPlayback::default()
    );
    assert_eq!(std::fs::read(&profile_path).unwrap(), previous);
    click(&mut app, &ctx, "保存");
    settle(&mut app);
    assert!(!app.favorite_view.editing() && !app.status_error);
    let state = Store::open(app.snapshot.root.clone()).unwrap();
    let written = &room_profiles::load(&state).unwrap()["huya:123"];
    assert!(written.notify && written.starred && written.group == "合成组");
    assert_eq!(written.playback, RoomPlayback::default());
    assert!(
        app.snapshot
            .room_profiles
            .get(&app.snapshot.favorites[0].target)
            .is_none()
    );
    assert!(app.sessions.snapshots().is_empty());
}

#[test]
fn stale_room_editor_refuses_to_save_an_overlapping_edit() {
    let (mut app, ctx, _dir) = setup();
    let favorite = app.snapshot.favorites[1].clone();
    app.open_room_settings(favorite.clone());
    let mut first = app.favorite_view.editor.as_ref().unwrap().edit.clone();
    first.draft.group = "新分组".into();
    let mut writer = Store::open(app.snapshot.root.clone()).unwrap();
    writer.save_room_profile(first).unwrap();
    app.favorite_view.editor.as_mut().unwrap().edit.draft.group = "次分组".into();
    click(&mut app, &ctx, "保存");
    settle(&mut app);
    assert!(app.status_error);
    let editor = app.favorite_view.editor.as_ref().unwrap();
    assert!(editor.error.is_some() && !editor.saving);
    assert_eq!(
        app.snapshot
            .room_profiles
            .get(&favorite.target)
            .unwrap()
            .group,
        "新分组"
    );
    app.show_page(Page::Lookup);
    assert!(!app.favorite_view.editing());
}

#[test]
fn temporary_play_uses_the_draft_without_persisting_it_or_touching_other_rooms() {
    let (mut app, ctx, _dir) = setup();
    let path = app.snapshot.root.join("room-preferences.json");
    let previous = std::fs::read(&path).unwrap();
    let favorite = app.snapshot.favorites[1].clone();
    let (target, player, settings) = app.room_launch(favorite.target.clone(), Player::Mpv, None);
    assert_eq!((player, target.quality), (Player::PotPlayer, Quality::Low));
    assert!(!settings.overlay.enabled);
    assert_eq!(settings.playback.buffer_mode, BufferMode::Stable);
    assert_eq!(settings.playback.enhancement, Enhancement::High);
    assert_eq!(settings.overlay.room_sc_mode, Some(ScMode::Compact));
    assert_eq!(app.snapshot.settings.overlay.room_sc_mode, None);
    let (_, explicit, _) = app.room_launch(favorite.target.clone(), Player::Mpv, Some(Player::Mpv));
    assert_eq!(explicit, Player::Mpv);
    let first = app.snapshot.favorites[0].target.clone();
    let (other, player, settings) = app.room_launch(first.clone(), Player::Mpv, None);
    assert_eq!(other, first);
    assert_eq!(player, Player::Mpv);
    assert_eq!(settings, app.launch_settings());
    assert_eq!(settings.overlay.room_sc_mode, None);
    app.open_room_settings(favorite);
    click(&mut app, &ctx, "恢复全局播放设置");
    click(&mut app, &ctx, "仅这次播放");
    assert!(!app.favorite_view.editing() && app.player_setup_for_room.is_some());
    let _ = frame(&mut app, &ctx, vec![]);
    find(&frame(&mut app, &ctx, vec![]), "配置 mpv");
    assert!(app.sessions.snapshots().is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), previous);
    assert_eq!(app.storage_pending, 0);
}

#[test]
fn keyboard_uses_preferred_player_but_search_input_never_launches() {
    let (mut app, ctx, _dir) = setup();
    let target = app.snapshot.favorites[1].target.clone();
    app.set_launch_target(&target);
    click(&mut app, &ctx, "搜索主播、平台、房间或分组");
    let _ = frame(
        &mut app,
        &ctx,
        vec![Event::Text("abc".into()), press(Key::Enter)],
    );
    assert!(app.player_setup_for_room.is_none());
    assert_eq!(app.room_input, target.room);
    assert_eq!(app.favorite_view.search, "abc");
    let _ = frame(
        &mut app,
        &ctx,
        vec![release(Key::Enter), press(Key::Escape)],
    );
    assert!(app.favorite_view.search.is_empty());
    let _ = frame(&mut app, &ctx, vec![release(Key::Escape)]);
    assert!(!app.favorite_view.filter_focused);
    assert!(app.player_setup_for_room.is_none());
    let _ = frame(&mut app, &ctx, vec![press(Key::Enter)]);
    assert!(app.player_setup_for_room.is_some());
    find(&frame(&mut app, &ctx, vec![]), "配置 PotPlayer");
    assert!(app.sessions.snapshots().is_empty());
}

#[test]
fn pressing_settings_during_a_reorder_never_edits_the_new_row() {
    let (mut app, ctx, _dir) = setup();
    let _ = frame(&mut app, &ctx, vec![]);
    let pos = find(&frame(&mut app, &ctx, vec![]), "设置") + vec2(0.0, 0.5);
    let _ = frame(&mut app, &ctx, point(pos, true));
    app.favorite_view.platform = Some(Platform::Bili);
    let _ = frame(&mut app, &ctx, point(pos, false));
    assert!(!app.favorite_view.editing());
    assert!(app.sessions.snapshots().is_empty());
}

#[test]
fn typed_room_options_are_separate_from_membership_and_notices() {
    let (mut app, ctx, _dir) = setup();
    app.room_input = "douyu:456".to_owned();
    let target = app.current_target().unwrap();
    click(&mut app, &ctx, "房间设置");
    let editor = app.favorite_view.editor.as_mut().unwrap();
    assert!(!editor.edit.was_favorite);
    editor.edit.draft.notify = true;
    editor.edit.draft.playback.buffer = Some(BufferMode::FollowLive);
    click(&mut app, &ctx, "保存");
    settle(&mut app);
    assert_eq!(app.snapshot.favorites.len(), 4);
    let (_, _, settings) = app.room_launch(target.clone(), Player::Mpv, None);
    assert_eq!(settings.playback.buffer_mode, BufferMode::FollowLive);
    let key = badges::room_key(&target);
    app.apply_badge_result(key.clone(), Ok(RoomState::Offline));
    assert!(!app.favorite_view.observed.contains_key(&key));
    assert!(app.send_store(StoreAction::AddFavorite("合成".into(), target.clone())));
    settle(&mut app);
    app.apply_badge_result(key.clone(), Ok(RoomState::Live));
    assert!(app.favorite_view.notes.is_empty());
    app.apply_badge_result(key.clone(), Ok(RoomState::Offline));
    app.apply_badge_result(key.clone(), Ok(RoomState::Live));
    assert_eq!(app.favorite_view.notes.len(), 1);
    let row = app
        .snapshot
        .favorites
        .iter()
        .find(|row| crate::core::same_room(&target, &row.target))
        .unwrap()
        .clone();
    assert!(app.send_store(StoreAction::RemoveFavorite(row)));
    settle(&mut app);
    let _ = frame(&mut app, &ctx, vec![]);
    assert!(app.favorite_view.notes.is_empty());
    assert!(!app.favorite_view.observed.contains_key(&key));
    assert!(!app.snapshot.room_profiles.reminders.contains(&key));
    assert!(app.snapshot.room_profiles.get(&target).is_some());
}

#[test]
fn selecting_a_different_platform_keeps_the_default_for_bare_input() {
    let (mut app, ctx, _dir) = setup();
    app.platform = Platform::Bili;
    click(&mut app, &ctx, "Beta");
    assert_eq!(app.favorite_selected, Some(1));
    assert_eq!(app.platform, Platform::Bili);
    assert_eq!(app.room_input, "huya:123");
    let huya = app.current_target().unwrap();
    assert_eq!(huya.platform, Platform::Huya);
    let _ = frame(&mut app, &ctx, vec![press(Key::Enter)]);
    let _ = frame(&mut app, &ctx, vec![release(Key::Enter)]);
    find(&frame(&mut app, &ctx, vec![]), "配置 PotPlayer");
    assert!(app.sessions.snapshots().is_empty());
    app.room_input = "123".into();
    assert_eq!(app.current_target().unwrap().platform, Platform::Bili);
}

#[test]
fn panel_quality_overrides_imported_fallback_but_not_saved_room_choice() {
    let (mut app, _ctx, _dir) = setup();
    let mut target = app.snapshot.favorites[1].target.clone();
    target.quality = Quality::High;
    assert_eq!(app.panel_quality(target.clone()).quality, Quality::High);
    app.favorite_view.explicit_quality = Some(Quality::Best);
    app.set_launch_target(&target);
    assert_eq!(app.quality, Quality::Best);
    let base = app.panel_quality(target.clone());
    let (effective, _, _) = app.room_launch(base, Player::Mpv, None);
    assert_eq!(effective.quality, Quality::Low);
    assert_eq!(app.snapshot.favorites[1].target.quality, Quality::Best);
}

#[test]
fn home_tabs_switch_directly_keep_the_filters_and_protect_same_number_rooms() {
    let (mut app, ctx, _dir) = setup();
    assert_eq!(app.favorite_view.platform, None);
    assert_eq!(app.filtered_favorite_indices().len(), 4);
    for (i, source) in Platform::ALL.into_iter().enumerate() {
        for _ in 0..2 {
            click(&mut app, &ctx, source.label());
            assert_eq!(app.favorite_view.platform, Some(source));
            assert_eq!(app.filtered_favorite_indices(), [i]);
            assert_eq!(app.platform, source);
        }
    }
    click(&mut app, &ctx, "D");
    assert_eq!(app.favorite_selected, Some(3));
    for _ in 0..2 {
        click(&mut app, &ctx, "全部");
        assert_eq!(app.favorite_view.platform, None);
        assert_eq!(app.filtered_favorite_indices().len(), 4);
        assert_eq!(app.current_target().unwrap().platform, Platform::Douyin);
    }
    click(&mut app, &ctx, "B站");
    assert!(app.favorite_selected.is_none() && app.room_input.is_empty());
    app.room_input = "123".into();
    click(&mut app, &ctx, "斗鱼");
    assert_eq!(app.current_target().unwrap().platform, Platform::Douyu);
    app.favorite_view.search = "Beta".into();
    app.favorite_view.group = Some("合成组".into());
    app.favorite_view.starred_only = true;
    app.favorite_view.live_only = true;
    app.apply_badge_result("huya:123".into(), Ok(RoomState::Live));
    click(&mut app, &ctx, "虎牙");
    assert_eq!(app.filtered_favorite_indices(), [1]);
    click(&mut app, &ctx, "抖音");
    assert!(app.filtered_favorite_indices().is_empty());
    click(&mut app, &ctx, "全部");
    assert_eq!(app.filtered_favorite_indices(), [1]);
    assert_eq!(app.favorite_view.search, "Beta");
    assert_eq!(app.favorite_view.group.as_deref(), Some("合成组"));
    assert!(app.favorite_view.starred_only && app.favorite_view.live_only);
    assert!(app.sessions.snapshots().is_empty());
}

#[test]
fn pasted_links_and_other_pages_do_not_replace_the_explicit_favorite_scope() {
    let (mut app, ctx, _dir) = setup();
    click(&mut app, &ctx, "虎牙");
    click(&mut app, &ctx, "房间号（默认虎牙）、直播链接或分享文案");
    let _ = frame(
        &mut app,
        &ctx,
        vec![Event::Paste("https://www.douyu.com/123".into())],
    );
    assert_eq!(app.current_target().unwrap().platform, Platform::Douyu);
    assert_eq!(app.filtered_favorite_indices(), [1]);
    assert_eq!(app.platform, Platform::Huya);
    app.room_input.clear();
    app.show_page(Page::Recent);
    app.platform = Platform::Douyin;
    app.show_page(Page::Favorites);
    assert_eq!(app.platform, Platform::Huya);
    let target = Target::new(Platform::Bili, "123").unwrap();
    app.set_launch_target(&target);
    assert_eq!(app.current_target().unwrap(), target);
    assert_eq!(app.filtered_favorite_indices(), [1]);
    assert_eq!(app.favorite_view.platform, Some(Platform::Huya));
    assert!(app.sessions.snapshots().is_empty());
    app.set_launch_target(&Target::new(Platform::Huya, "456").unwrap());
    assert!(app.favorite_selected.is_none());
    click(&mut app, &ctx, "抖音");
    assert!(app.room_input.is_empty());
    app.snapshot
        .favorites
        .retain(|item| item.target.platform != Platform::Douyin);
    assert!(app.filtered_favorite_indices().is_empty());
    click(&mut app, &ctx, "全部");
    assert_eq!(app.filtered_favorite_indices().len(), 3);
}

#[test]
fn filter_and_editor_actions_are_on_screen_at_minimum_size_and_high_dpi() {
    let (mut app, ctx, _dir) = setup();
    let options = crate::gui::theme::FontOptions::from_settings("auto", 130);
    crate::gui::theme::apply_fonts_themed(&ctx, options, true);
    for scale in [1.0, 1.5, 2.0] {
        let input = || {
            let mut raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, MIN_SIZE.into())),
                ..Default::default()
            };
            raw.viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(scale);
            raw
        };
        let _ = ctx.run_ui(input(), |ui| app.render(ui.ctx()));
        let result = ctx.run_ui(input(), |ui| app.render(ui.ctx()));
        assert_eq!(result.pixels_per_point, scale);
        let mut previous = find(&result, "全部");
        for label in ["B站", "虎牙", "斗鱼", "抖音", "房间设置", "格式说明"] {
            let next = find(&result, label);
            assert!(
                (previous.y - next.y).abs() < 2.0 && next.x - previous.x >= 40.0,
                "{label} {scale}"
            );
            previous = next;
        }
        for label in [
            "全部",
            "只看在播",
            "特别关注",
            "房间设置",
            "格式说明",
            "展开播放选项",
        ] {
            let pos = find(&result, label);
            assert!(
                pos.x < MIN_SIZE[0] - 8.0 && pos.y < MIN_SIZE[1] - 35.0,
                "{label}"
            );
        }
        app.open_room_settings(app.snapshot.favorites[1].clone());
        let _ = ctx.run_ui(input(), |ui| app.render(ui.ctx()));
        let result = ctx.run_ui(input(), |ui| app.render(ui.ctx()));
        for label in ["保存", "仅这次播放", "取消"] {
            let pos = find(&result, label);
            assert!(
                pos.x < MIN_SIZE[0] - 8.0 && pos.y < MIN_SIZE[1] - 8.0,
                "{label}"
            );
        }
        app.favorite_view.close_editor();
    }
}

#[test]
fn compact_options_free_three_rows_and_can_be_expanded_without_changing_the_draft() {
    let (mut app, ctx, _dir) = setup();
    let initial = app.launch_settings();
    let narrow = |app: &mut Launcher, events| {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, MIN_SIZE.into())),
            events,
            ..Default::default()
        };
        ctx.run_ui(raw, |ui| app.render(ui.ctx()))
    };
    let _ = narrow(&mut app, vec![]);
    let output = narrow(&mut app, vec![]);
    let buttons = output
        .shapes
        .iter()
        .filter(|shape| {
            matches!(&shape.shape, egui::epaint::Shape::Text(text)
            if text.galley.text() == "设置"
                && shape.clip_rect.contains(text.pos + text.galley.size() * 0.5))
        })
        .count();
    assert!(buttons >= 3, "only {buttons} visible room actions");
    for (before, after) in [
        ("展开播放选项", "收起播放选项"),
        ("收起播放选项", "展开播放选项"),
    ] {
        let pos = find(&narrow(&mut app, vec![]), before);
        let _ = narrow(&mut app, point(pos, true));
        let _ = narrow(&mut app, point(pos, false));
        let confirmed = narrow(&mut app, vec![]);
        find(&confirmed, after);
        if app.favorite_view.expand_short_options {
            find(&confirmed, "画质增强");
        }
        assert_eq!(app.launch_settings(), initial);
    }
}
