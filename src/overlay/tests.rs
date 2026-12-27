use super::*;
use crate::core::ScCorner;
use crate::danmaku::DanmakuMessage;

fn area() -> Option<ClientArea> {
    Some(ClientArea {
        left: -1920,
        top: 10,
        width: 1920,
        height: 1080,
    })
}
fn super_chat(id: &str, user: &str, text: &str, price_cents: u64, duration_secs: u32) -> SuperChat {
    SuperChat {
        id: id.into(),
        user: user.into(),
        text: text.into(),
        price_cents,
        duration_secs,
        end_time: None,
        message_trans: String::new(),
        face: String::new(),
        face_frame: String::new(),
        user_level: 0,
        guard_level: 0,
        medal: None,
        background_color: 0xedf5ff,
        background_bottom_color: 0x2a60b2,
        background_color_start: 0x3171d2,
        message_font_color: 0xa3f6ff,
        name_color: 0x666666,
    }
}

fn rich_message() -> DanmakuMessage {
    DanmakuMessage {
        image_url: None,
        id: "id".into(),
        user: "观众甲".into(),
        text: "合成弹幕".into(),
        color: 0xffffff,
        mode: danmaku::DanmakuMode::Scroll,
        font_size: 25,
        user_id: 42,
        user_level: 18,
        guard_level: 3,
        medal: Some(danmaku::Medal {
            name: "合成".into(),
            level: 12,
            color: 0x123456,
        }),
        image_width: 0,
        image_height: 0,
        image_large: false,
    }
}

#[test]
fn visibility_requires_foreground_live_player_and_useful_client_area() {
    assert!(should_show(true, true, false, true, area()));
    assert!(!should_show(false, true, false, true, area()));
    assert!(!should_show(true, false, false, true, area()));
    assert!(!should_show(true, true, true, true, area()));
    assert!(!should_show(true, true, false, false, area()));
    assert!(!should_show(true, true, false, true, None));
    assert!(!should_show(
        true,
        true,
        false,
        true,
        Some(ClientArea {
            left: 0,
            top: 0,
            width: 0,
            height: 100
        })
    ));
    assert!(!should_show(
        true,
        true,
        false,
        true,
        Some(ClientArea {
            left: 0,
            top: 0,
            width: 15,
            height: 100
        })
    ));
    // Multi-monitor: the origin may be negative (monitor left of the primary).
    assert!(should_show(
        true,
        true,
        false,
        true,
        Some(ClientArea {
            left: -3840,
            top: -200,
            width: 3840,
            height: 2160
        })
    ));
    assert!(should_show(
        true,
        true,
        false,
        true,
        Some(ClientArea {
            left: 1920,
            top: 0,
            width: 16,
            height: 16
        })
    ));
}

#[test]
fn font_size_steps_are_clamped_to_the_supported_range() {
    assert_eq!(clamp_font_size(f32::NAN), DEFAULT_FONT_SIZE);
    assert_eq!(clamp_font_size(f32::NEG_INFINITY), DEFAULT_FONT_SIZE);
    assert_eq!(clamp_font_size(0.0), MIN_FONT_SIZE);
    assert_eq!(clamp_font_size(999.0), MAX_FONT_SIZE);
    assert_eq!(clamp_font_size(27.0), 27.0);
    assert_eq!(step_font_size(MAX_FONT_SIZE, 1.0), MAX_FONT_SIZE);
    assert_eq!(step_font_size(MIN_FONT_SIZE, -1.0), MIN_FONT_SIZE);
    assert_eq!(step_font_size(27.0, 1.0), 29.0);
    assert_eq!(step_font_size(27.0, -1.0), 25.0);
    assert_eq!(step_font_size(27.0, f32::NAN), 27.0);
    assert_eq!(
        step_font_size(f32::INFINITY, -1.0),
        DEFAULT_FONT_SIZE - FONT_STEP
    );
    assert_eq!(step_font_size(18.0, 0.5), 19.0);
}

#[test]
fn dpi_scale_is_clamped_and_falls_back_for_invalid_values() {
    assert!((dpi_scale(1.0) - 1.0).abs() < f32::EPSILON);
    assert!((dpi_scale(1.5) - 1.5).abs() < f32::EPSILON);
    assert_eq!(dpi_scale(0.0), 1.0);
    assert_eq!(dpi_scale(-2.0), 1.0);
    assert_eq!(dpi_scale(f32::NAN), 1.0);
    assert_eq!(dpi_scale(0.1), MIN_DPI);
    assert_eq!(dpi_scale(10.0), MAX_DPI);
}

#[test]
fn physical_font_size_maps_to_egui_points_per_dpi() {
    assert!((font_points(27.0, 1.0) - 27.0).abs() < 1e-4);
    assert!((font_points(27.0, 1.5) - 18.0).abs() < 1e-4);
    assert!((font_points(27.0, 2.0) - 13.5).abs() < 1e-4);
    assert!((font_points(27.0, 0.0) - 27.0).abs() < 1e-4);
    assert!((font_points(9999.0, 1.0) - MAX_FONT_SIZE).abs() < 1e-4);
    // The physical on-screen size stays constant when Windows scaling changes.
    for pixels_per_point in [1.0_f32, 1.25, 1.5, 2.0] {
        let scale = dpi_scale(pixels_per_point);
        let physical = font_points(30.0, pixels_per_point) * scale;
        assert!(
            (physical - 30.0).abs() < 1e-3,
            "dpi {pixels_per_point}: {physical}"
        );
    }
    assert!((line_height_points(27.0, 2.0) - 13.5 * LINE_HEIGHT_FACTOR).abs() < 1e-4);
    // Speed is now a crossing duration: 100 % -> 8 s, 25 % -> 32 s,
    // 400 % -> 2 s (legacy SpeedPercent steps 60/80/100/130/170 are inside).
    assert!((danmaku_duration_secs(100) - 8.0).abs() < 1e-6);
    assert!((danmaku_duration_secs(25) - 32.0).abs() < 1e-6);
    assert!((danmaku_duration_secs(400) - 2.0).abs() < 1e-6);
    assert!((danmaku_duration_secs(170) - 8.0 / 1.7).abs() < 1e-6);
}

#[test]
fn hotkeys_map_only_f7_to_f10_and_mutate_settings() {
    assert_eq!(hotkey_for(egui::Key::F7), Some(OverlayHotkey::FontSmaller));
    assert_eq!(hotkey_for(egui::Key::F8), Some(OverlayHotkey::FontLarger));
    assert_eq!(
        hotkey_for(egui::Key::F9),
        Some(OverlayHotkey::ToggleDanmaku)
    );
    assert_eq!(
        hotkey_for(egui::Key::F10),
        Some(OverlayHotkey::ToggleSuperChat)
    );
    assert_eq!(hotkey_for(egui::Key::F6), None);
    assert_eq!(hotkey_for(egui::Key::A), None);
    let mut settings = DisplaySettings::default();
    let message = settings.apply(OverlayHotkey::FontLarger);
    let expected = DEFAULT_FONT_SIZE + FONT_STEP;
    assert!(
        message.contains(&format!("{}", expected as i32)),
        "{message}"
    );
    assert_eq!(settings.font_size, expected);
    settings.font_size = MAX_FONT_SIZE;
    settings.apply(OverlayHotkey::FontLarger);
    assert_eq!(settings.font_size, MAX_FONT_SIZE);
    settings.font_size = MIN_FONT_SIZE;
    settings.apply(OverlayHotkey::FontSmaller);
    assert_eq!(settings.font_size, MIN_FONT_SIZE);
    settings.apply(OverlayHotkey::ToggleSuperChat);
    assert!(!settings.super_chat_visible);
    assert!(settings.danmaku_visible);
    settings.apply(OverlayHotkey::ToggleDanmaku);
    assert!(!settings.danmaku_visible);
    settings.apply(OverlayHotkey::ToggleSuperChat);
    assert!(settings.super_chat_visible);
    assert!(!settings.danmaku_visible);
}

#[test]
fn hint_line_mentions_all_shortcuts_and_current_state() {
    let settings = DisplaySettings::default();
    let hint = hint_text(&settings);
    for token in ["F7", "F8", "F9", "F10", "25"] {
        assert!(hint.contains(token), "{hint}");
    }
    assert!(hint.contains("弹幕开") && hint.contains("SC开"), "{hint}");
    let mut hidden = DisplaySettings {
        danmaku_visible: false,
        super_chat_visible: false,
        ..DisplaySettings::default()
    };
    hidden.adjust_font(1.0);
    let hint = hint_text(&hidden);
    assert!(hint.contains("弹幕关") && hint.contains("SC关"), "{hint}");
    assert!(hint.contains("27px"), "{hint}");
}

#[test]
fn super_chat_text_truncation_is_character_aware() {
    assert_eq!(truncate_chars("short", 10), "short");
    assert_eq!(truncate_chars("", 10), "");
    assert_eq!(truncate_chars("abcdef", 0), "");
    assert_eq!(truncate_chars("abcdef", 1), "…");
    assert_eq!(truncate_chars("abcdef", 3), "ab…");
    let cjk = "直".repeat(SC_TEXT_MAX_CHARS + 50);
    let truncated = truncate_chars(&cjk, SC_TEXT_MAX_CHARS);
    assert_eq!(truncated.chars().count(), SC_TEXT_MAX_CHARS);
    assert!(truncated.ends_with('…'));
    assert_eq!(
        truncated
            .chars()
            .filter(|character| *character == '直')
            .count(),
        SC_TEXT_MAX_CHARS - 1
    );
    let emoji = "😀".repeat(10);
    let truncated = truncate_chars(&emoji, 5);
    assert_eq!(truncated.chars().count(), 5);
    assert!(truncated.ends_with('…'));
    assert!(truncated.is_char_boundary(truncated.len()));
    for cluster in ["👍🏽", "👩‍💻", "🇨🇳", "e\u{301}"] {
        assert_eq!(
            truncate_chars(&format!("甲{cluster}乙丙"), cluster.chars().count() + 1),
            "甲…"
        );
    }
}

#[test]
fn sc_wrapping_respects_width_graphemes_and_exact_final_line() {
    let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
    assert!(
        overlay
            .emoticons
            .add("[笑]", "https://i0.hdslb.com/synthetic.png")
    );
    let ctx = egui::Context::default();
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let font = FontId::proportional(18.0);
        let width = |text| overlay.sc_text_width(&painter, text, &font);
        let exact = "播".repeat(32);
        let limit = width("播播播播");
        let lines = overlay.wrap_sc_lines(&painter, &exact, &font, limit, 8);
        assert_eq!(lines.len(), 8);
        assert_eq!(lines.concat(), exact);
        let lines = overlay.wrap_sc_lines(&painter, &format!("{exact}多"), &font, limit + 1.0, 8);
        assert_eq!(lines.len(), 8);
        assert!(lines[7].ends_with('…'));
        assert!(lines.iter().all(|line| width(line) <= limit + 1.0));
        for token in ["[笑]", "👩‍💻", "🇨🇳", "e\u{301}"] {
            let text = format!("甲{token}");
            let limit = width(token).max(width("甲"));
            let lines = overlay.wrap_sc_lines(&painter, &text, &font, limit, 8);
            assert_eq!(lines.concat(), text);
            assert!(lines.iter().any(|line| line.contains(token)));
        }
        let short = overlay.truncate_to_width(&painter, &exact, &font, limit);
        assert!(short.ends_with('…') && width(&short) <= limit);
        assert!(
            overlay
                .truncate_to_width(&painter, &exact, &font, 0.1)
                .is_empty()
        );
    });
}

#[test]
fn super_chat_stack_keeps_every_card_up_to_the_hard_cap() {
    // The legacy widget never dropped cards at the scroll threshold: it kept
    // up to 200 and scrolled the overflow. The hard cap only guards memory.
    let mut stack = ScCardStack::new();
    for index in 0..12 {
        let pushed = stack.push(
            index as f64,
            &super_chat(&format!("id-{index}"), "用户", "内容", 1000, 3600),
        );
        assert!(pushed.is_some());
    }
    assert_eq!(stack.len(), 12);
    let ids: Vec<&str> = stack.cards().iter().map(|card| card.id.as_str()).collect();
    assert_eq!(ids[0], "id-0");
    assert_eq!(ids[11], "id-11");
    for index in 12..(MAX_SC_CARDS + 5) {
        let _ = stack.push(
            index as f64,
            &super_chat(&format!("id-{index}"), "用户", "内容", 1000, 3600),
        );
    }
    assert_eq!(stack.len(), MAX_SC_CARDS);
    assert_eq!(MAX_SC_CARDS, 200);
}

#[test]
fn f10_restores_only_active_cards_without_restarting_clocks() {
    let mut stack = ScCardStack::new();
    let mut settings = DisplaySettings::default();
    let card = |id| super_chat(id, "user", "message", 3000, 60);
    stack.push(0.0, &card("before"));
    settings.apply(OverlayHotkey::ToggleSuperChat);
    stack.push(10.0, &card("hidden"));
    stack.push(11.0, &card("closed"));
    stack.remove("closed");
    stack.remove("deleted");
    settings.apply(OverlayHotkey::ToggleSuperChat);
    assert!(settings.super_chat_visible);
    let timed = |id, end| SuperChat {
        end_time: Some(end),
        ..card(id)
    };
    let rows = || {
        vec![
            timed("hidden", 180),
            timed("missed", 175),
            timed("closed", 175),
            timed("deleted", 175),
            timed("expired", 130),
            timed("future", 200),
            card("untimed"),
        ]
    };
    stack.restore(30.0, 130.0, rows(), 100);
    stack.restore(35.0, 135.0, rows(), 100);
    assert_eq!(stack.len(), 3);
    assert_eq!(stack.cards()[1].expires, 70.0);
    assert_eq!(stack.cards()[2].expires, 75.0);
    assert_eq!(stack.prune(60.0), 1);
    assert_eq!(stack.prune(70.0), 1);
    assert_eq!(stack.prune(75.0), 1);
}

fn chat_overlay(
    options: OverlaySettings,
) -> (
    Overlay,
    danmaku::EventSender,
    std::sync::mpsc::Sender<OverlayHotkey>,
) {
    let (sender, events) = danmaku::bounded_channel(32);
    let (hotkeys, keys) = std::sync::mpsc::channel();
    let mut overlay = Overlay::new(
        &eframe::CreationContext::_new_kittest(egui::Context::default()),
        events,
        Cancellation::new(),
        Default::default(),
        options.clone(),
        true,
        keys,
        shared_options(options),
        None,
    );
    overlay.interaction = Default::default();
    (overlay, sender, hotkeys)
}

#[test]
fn detached_overlay_requires_the_exact_session_path_and_pid() {
    let folder = tempfile::tempdir().unwrap();
    let session = "abc004b8000e4d09aa78d0d373c19a45";
    let dir = folder.path().join(session);
    std::fs::create_dir(&dir).unwrap();
    let state = dir.join(format!("session-{session}.state.txt"));
    let slot = dir.join(format!("session-{session}.state.txt.metrics1"));
    let now = jiff::Timestamp::now().as_second();
    assert!(!mpv_overlay_detached(&state, 123));
    for (mode, stamp, detached) in [
        ("retrying", now, false),
        ("detached", now - 30, false),
        ("detached", now, true),
    ] {
        std::fs::write(
            &slot,
            format!("v3 {stamp} 123 - - - - waiting - {mode} 2\n"),
        )
        .unwrap();
        assert_eq!(mpv_overlay_detached(&state, 123), detached);
        assert!(!mpv_overlay_detached(&state, 124));
    }
    let wrong_session = "00000000000000000000000000000001";
    std::fs::copy(
        &slot,
        dir.join(format!("session-{wrong_session}.state.txt.metrics1")),
    )
    .unwrap();
    assert!(!mpv_overlay_detached(
        &dir.join(format!("session-{wrong_session}.state.txt")),
        123
    ));
}

#[test]
fn eight_virtual_hours_bound_paid_replays_and_gift_rows() {
    let mut options = OverlaySettings::default();
    options.behavior.show_gifts = true;
    let (mut overlay, _, _) = chat_overlay(options);
    let mut peak = 0;
    for slot in 1..=1920 {
        let now = f64::from(slot * 15);
        let id = slot.to_string();
        let card = super_chat(&id, "viewer", "paid", 100, 60);
        let stack = &mut overlay.super_chats;
        stack.prune(now);
        stack.push(now, &card);
        if slot % 5 == 0 {
            assert!(stack.remove(&id));
        }
        assert!(stack.push(now, &card).is_none());
        peak = peak.max(stack.len());
        for n in 0..10 {
            overlay.admit_live_event(
                LiveEvent {
                    source: Default::default(),
                    id: format!("{slot}-{n}"),
                    kind: LiveEventKind::Gift,
                    user: "viewer".into(),
                    text: "flower".into(),
                    count: 1,
                },
                now,
            );
        }
        assert_eq!(overlay.live_events.len(), 1);
        assert_eq!(overlay.live_events[0].event.count, 10);
        assert_eq!(overlay.event_ids.len(), 10);
    }
    assert_eq!(overlay.stats_live_events, 19_200);
    assert_eq!(peak, 4);
    assert_eq!(overlay.super_chats.seen.len(), 1024);
    overlay.drain_events(28_861.0);
    assert!(overlay.super_chats.is_empty() && overlay.live_events.is_empty());
}

#[test]
fn long_display_delay_does_not_starve_smooth_admission() {
    let mut options = OverlaySettings::default();
    options.behavior.admission_per_second = 25;
    options.behavior.delay_ms = 15_000;
    options.behavior.merge_duplicates = false;
    let (mut overlay, tx, _) = chat_overlay(options);
    let start = Instant::now();
    let mut peak = 0;
    let mut delivered = 0;
    let mut first = None;
    let mut longest_gap = 0;
    let mut previous = 15_000;
    for ms in (0..40_000).step_by(40) {
        let now = f64::from(ms) / 1000.0;
        tx.try_send(DanmakuEvent::Message(chat_message("synthetic")))
            .unwrap();
        // Fixed frame time isolates admission from thread scheduling.
        overlay.drain_events_at(now, start);
        peak = peak.max(overlay.pending.len());
        let due = overlay
            .pending
            .partition_point(|row| row.release_at <= now + 1e-9);
        if due > 0 {
            first.get_or_insert(ms);
            longest_gap = longest_gap.max(ms - previous);
            previous = ms;
            delivered += due;
            overlay.pending.drain(..due);
        }
    }
    eprintln!(
        "paced-delay rate=25 peak={peak} firstMs={first:?} delivered={delivered} longestGapMs={longest_gap}"
    );
    assert_eq!(first, Some(15_000));
    assert_eq!(delivered, 625);
    assert_eq!(longest_gap, 40);
    assert!(peak <= 377);
    assert_eq!(overlay.stats_dropped, 0);
}

#[test]
fn a_full_admission_gate_promotes_pins_without_speeding_up_the_queue() {
    let mut options = OverlaySettings::default();
    options.behavior.admission_per_second = 5;
    options.behavior.queue_wait_ms = 800;
    options.behavior.pin_keywords = vec!["pin".into()];
    options.behavior.highlight_keywords = vec!["highlight".into()];
    let (mut overlay, tx, _) = chat_overlay(options);
    for text in [
        "first",
        "old",
        "middle",
        "later",
        "last",
        "pin",
        "pin",
        "highlight",
        "last",
    ] {
        tx.try_send(DanmakuEvent::Message(chat_message(text)))
            .unwrap();
        overlay.drain_events(0.0);
    }
    assert_eq!(overlay.pending.len(), 5);
    for (i, row) in overlay.pending.iter().enumerate() {
        assert!((row.release_at - i as f64 * 0.2).abs() < 1e-8);
    }
    let rows: Vec<_> = overlay
        .pending
        .iter()
        .map(|row| row.message.text.as_str())
        .collect();
    assert_eq!(rows, ["first", "old", "middle", "highlight", "pin"]);
    assert_eq!(overlay.pipeline.count(&overlay.pending[4].message.id), 2);
    assert_eq!(overlay.stats_received, 9);
    assert_eq!(overlay.stats_merged, 1);
    assert_eq!(overlay.stats_dropped, 3);
    assert_eq!(overlay.stats_admitted, 5);
    assert_eq!(overlay.highlighted_ids.len(), 2);
}

#[test]
fn resize_transition_keeps_flights_and_tall_cards_displace_only_the_hint() {
    let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
    let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(360.0, 240.0));
    let small = Rect::from_min_size(Pos2::ZERO, Vec2::splat(28.0));
    overlay.update_metrics(canvas, 1.0, 0.0);
    let flying = overlay
        .scheduler
        .push_measured(chat_message("in flight"), 60.0, 0.0)
        .unwrap();
    assert!(overlay.defer_collapsed_viewport(small, 1.0, 1.0));
    assert!(overlay.defer_collapsed_viewport(small, 1.0, 1.1));
    let large = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
    assert!(!overlay.defer_collapsed_viewport(large, 1.0, 1.11));
    overlay.update_metrics(large, 1.0, 1.11);
    assert_eq!(
        overlay.scheduler.active()[0].progress(1.11),
        flying.progress(1.11)
    );
    assert!(overlay.defer_collapsed_viewport(small, 1.0, 2.0));
    assert!(!overlay.defer_collapsed_viewport(small, 1.0, 2.13));
    assert!(!overlay.defer_collapsed_viewport(small, 1.0, 2.14));
    let hint = Rect::from_min_size(Pos2::new(8.0, 205.0), Vec2::new(140.0, 22.0));
    let lines = [hint, Rect::NOTHING, Rect::NOTHING];
    let sc = Rect::from_min_size(Pos2::new(0.0, 6.0), Vec2::new(190.0, 230.0));
    let (offset, hide) = status_placement(canvas, &lines, &[], Some(sc));
    assert!(!hide && hint.translate(offset).left() >= sc.right());
    let full = Rect::from_min_size(sc.min, Vec2::new(330.0, 230.0));
    assert!(status_placement(canvas, &lines, &[], Some(full)).1);
}

#[test]
fn rolling_gift_history_preserves_recent_ids_and_filters_entry_separately() {
    let mut options = OverlaySettings::default();
    options.behavior.show_gifts = true;
    options.behavior.show_enters = true;
    options.behavior.blocked_keywords = vec!["进入直播间".into()];
    let (mut overlay, _, _) = chat_overlay(options);
    let event = |kind, id| LiveEvent {
        source: Default::default(),
        id: format!("send-{id}"),
        kind,
        user: "viewer".into(),
        text: String::new(),
        count: 1,
    };
    for id in 1..=513 {
        overlay.admit_live_event(event(LiveEventKind::Gift, id), 0.0);
    }
    overlay.admit_live_event(event(LiveEventKind::Gift, 512), 0.0);
    assert_eq!(overlay.live_events[0].event.count, 513);
    assert_eq!(overlay.event_ids.len(), 512);
    overlay.admit_live_event(event(LiveEventKind::Enter, 511), 0.0);
    overlay.admit_live_event(event(LiveEventKind::Follow, 511), 0.0);
    assert_eq!(overlay.live_events.len(), 2);
    assert_eq!(overlay.live_events[1].event.kind, LiveEventKind::Follow);
    overlay.admit_live_event(event(LiveEventKind::Gift, 512), 16.0);
    assert_eq!(overlay.live_events.len(), 1);
    assert_eq!(overlay.event_ids.len(), 1);
}

#[test]
fn admission_stats_separate_merged_hidden_and_dropped_messages() {
    let mut options = OverlaySettings::default();
    options.behavior.admission_per_second = 1;
    options.behavior.queue_wait_ms = 0;
    let (mut overlay, tx, _) = chat_overlay(options);
    for (text, hidden) in [
        ("same", false),
        ("same", false),
        ("next", false),
        ("other", true),
    ] {
        overlay.user_hidden = hidden;
        tx.try_send(DanmakuEvent::Message(DanmakuMessage {
            text: text.into(),
            ..rich_message()
        }))
        .unwrap();
        overlay.drain_events(0.0);
    }
    assert_eq!(overlay.stats_received, 4);
    assert_eq!(overlay.stats_admitted, 1);
    assert_eq!(overlay.stats_merged, 1);
    assert_eq!(overlay.stats_hidden, 1);
    assert_eq!(overlay.stats_dropped, 1);
}

#[test]
fn fresh_repeat_on_the_expiry_frame_starts_a_new_visible_group() {
    let mut options = OverlaySettings::default();
    options.behavior.merge_window_ms = 15000;
    for mode in [
        danmaku::DanmakuMode::Top,
        danmaku::DanmakuMode::Bottom,
        danmaku::DanmakuMode::Scroll,
        danmaku::DanmakuMode::Reverse,
    ] {
        let (mut overlay, tx, _) = chat_overlay(options.clone());
        let message = || {
            DanmakuEvent::Message(DanmakuMessage {
                mode,
                ..rich_message()
            })
        };
        tx.try_send(message()).unwrap();
        overlay.drain_events(0.0);
        let first = overlay.pending.pop().unwrap().message;
        let id = first.id.clone();
        overlay.scheduler.push_measured(first, 100.0, 0.0).unwrap();
        tx.try_send(message()).unwrap();
        overlay.drain_events(9.0);
        assert!(overlay.scheduler.active().is_empty());
        assert_eq!(overlay.pending.len(), 1);
        assert_ne!(overlay.pending[0].message.id, id);
        assert_eq!(overlay.stats_merged, 0);
    }
}

#[test]
fn stale_chat_after_suspension_does_not_absorb_a_fresh_repeat() {
    let mut options = OverlaySettings::default();
    options.behavior.delay_ms = 5000;
    options.behavior.merge_window_ms = 15000;
    let (mut overlay, tx, _) = chat_overlay(options);
    let frame = Instant::now();
    tx.try_send(DanmakuEvent::Message(rich_message())).unwrap();
    overlay.drain_events_at(0.0, frame);
    let original = overlay.pending[0].message.id.clone();
    overlay.drain_events(10.0);
    assert_eq!(overlay.pending.len(), 1);
    let frame = Instant::now();
    tx.try_send(DanmakuEvent::Message(rich_message())).unwrap();
    overlay.drain_events_at(10.1, frame);
    assert_eq!(overlay.pending.len(), 1);
    assert_ne!(overlay.pending[0].message.id, original);
    assert_eq!(overlay.pending[0].release_at, 15.1);
}

#[test]
fn unread_chat_consumes_only_the_remaining_display_delay() {
    for (age, remaining) in [(6, Some(4.0)), (11, Some(0.0)), (16, None)] {
        let mut options = OverlaySettings::default();
        options.behavior.delay_ms = 10_000;
        let (mut overlay, tx, _) = chat_overlay(options);
        let before = Instant::now();
        tx.try_send(DanmakuEvent::Message(rich_message())).unwrap();
        let after = Instant::now();
        let frame = after + Duration::from_secs(age);
        overlay.drain_events_at(20.0, frame);
        match remaining {
            Some(seconds) => {
                assert_eq!(overlay.pending.len(), 1);
                let wait = overlay.pending[0].release_at - 20.0;
                let tolerance = after.duration_since(before).as_secs_f64() + 1e-8;
                assert!((wait - seconds).abs() <= tolerance, "age={age} wait={wait}");
                assert_eq!(overlay.receiver.dropped_count(), 0);
            }
            None => {
                assert!(overlay.pending.is_empty());
                assert_eq!(overlay.receiver.dropped_count(), 1);
            }
        }
    }
}

#[test]
fn hidden_overlay_discards_waiting_chat_but_keeps_sc_and_deletes() {
    let mut options = OverlaySettings::default();
    options.behavior.delay_ms = 2000;
    options.behavior.admission_per_second = 1;
    options.behavior.queue_wait_ms = 0;
    let ctx = egui::Context::default();
    for toggle in [OverlayHotkey::ToggleOverlay, OverlayHotkey::ToggleDanmaku] {
        let (mut overlay, tx, keys) = chat_overlay(options.clone());
        tx.try_send(DanmakuEvent::Message(rich_message())).unwrap();
        overlay.drain_events(0.0);
        assert_eq!(overlay.pending.len(), 1);
        overlay
            .super_chats
            .push(0.0, &super_chat("old", "user", "old", 100, 60));
        tx.try_send(DanmakuEvent::DeleteSuperChat("old".into()))
            .unwrap();
        keys.send(toggle).unwrap();
        overlay.apply_hotkeys(&ctx);
        tx.try_send(DanmakuEvent::Message(rich_message())).unwrap();
        tx.try_send(DanmakuEvent::SuperChat(super_chat(
            "paid", "user", "new", 100, 60,
        )))
        .unwrap();
        for _ in 0..4 {
            overlay.drain_events(0.1);
        }
        assert!(overlay.pending.is_empty());
        assert_eq!(overlay.super_chats.len(), 1);
        assert_eq!(overlay.super_chats.cards()[0].id, "paid");
        // An unprocessed hidden chat must not absorb the first fresh repeat.
        tx.try_send(DanmakuEvent::Message(rich_message())).unwrap();
        keys.send(toggle).unwrap();
        overlay.apply_hotkeys(&ctx);
        let frame = Instant::now();
        tx.try_send(DanmakuEvent::Message(rich_message())).unwrap();
        overlay.drain_events_at(0.2, frame);
        assert_eq!(overlay.pending.len(), 1);
        assert_eq!(overlay.pipeline.count(&overlay.pending[0].message.id), 1);
        assert_eq!(overlay.pending[0].release_at, 2.2);
    }
}

#[test]
fn hotkeys_merge_only_their_field_across_two_players_and_launcher_edits() {
    let folder = tempfile::tempdir().unwrap();
    let mut launcher = crate::core::Store::open(folder.path().to_owned()).unwrap();
    let (mut left, _, _) = chat_overlay(OverlaySettings::default());
    let (mut right, _, _) = chat_overlay(OverlaySettings::default());
    left.state_dir = Some(folder.path().to_owned());
    right.state_dir = left.state_dir.clone();
    left.apply_extended_hotkey(OverlayHotkey::ToggleOverlay);
    left.apply_extended_hotkey(OverlayHotkey::ToggleOverlay);
    assert!(!folder.path().join("state.json").exists());
    let mut edited = OverlaySettings::default();
    edited.behavior.blocked_keywords = vec!["synthetic".into()];
    edited.sc_scale_percent = 150;
    edited.font_size = 32;
    launcher.save_overlay_settings(edited.clone()).unwrap();

    left.cycle_sc_mode(false);
    assert_eq!(left.visible_sc_mode(), ScMode::Compact);
    left.apply_extended_hotkey(OverlayHotkey::SpeedFaster);
    edited.speed_percent = 130;
    assert_eq!(left.options, edited);
    assert_eq!(left.visible_sc_mode(), ScMode::Compact);
    assert_eq!(left.settings.font_size, 32.0);

    right.apply_extended_hotkey(OverlayHotkey::DelayMore);
    edited.behavior.delay_ms += DELAY_STEP_MS;
    assert_eq!(right.options, edited);
    left.apply_extended_hotkey(OverlayHotkey::AreaSmaller);
    edited.display_area_percent = 75;
    launcher.reload().unwrap();
    assert_eq!(launcher.settings().overlay, edited);
    assert_eq!(left.options, edited);
    assert_eq!(left.visible_sc_mode(), ScMode::Compact);
    left.apply_extended_hotkey(OverlayHotkey::CycleSuperChat);
    edited.sc_mode = ScMode::Badge;
    launcher.reload().unwrap();
    assert_eq!(launcher.settings().overlay, edited);
    right.last_config_poll = Instant::now() - Duration::from_secs(2);
    right.poll_settings();
    assert_eq!(right.options, edited);
    assert_eq!(right.visible_sc_mode(), ScMode::Badge);
}

#[test]
fn hotkey_save_failure_reports_the_temporary_change_without_replacing_bad_state() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("state.json");
    std::fs::write(&path, b"invalid").unwrap();
    let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
    overlay.state_dir = Some(folder.path().to_owned());
    overlay.apply_extended_hotkey(OverlayHotkey::SpeedSlower);
    assert_eq!(overlay.options.speed_percent, 80);
    assert!(overlay.feedback.contains("保存失败"));
    assert_eq!(std::fs::read(&path).unwrap(), b"invalid");
}

#[test]
fn area_and_speed_shortcuts_choose_the_next_preset_in_the_requested_direction() {
    let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
    for area in 10..=100 {
        for (key, direction) in [
            (OverlayHotkey::AreaSmaller, -1),
            (OverlayHotkey::AreaLarger, 1),
        ] {
            overlay.options.display_area_percent = area;
            overlay.apply_extended_hotkey(key);
            let target = overlay.options.display_area_percent;
            let steps = DISPLAY_AREA_STEPS
                .into_iter()
                .filter(|&step| (i32::from(step) - i32::from(area)) * direction > 0);
            assert_eq!(
                target,
                steps.min_by_key(|step| step.abs_diff(area)).unwrap_or(area)
            );
        }
    }
    for speed in 25..=400 {
        assert_eq!(
            adjacent_step(&SPEED_STEPS, speed, true),
            SPEED_STEPS.into_iter().find(|&step| step > speed)
        );
        assert_eq!(
            adjacent_step(&SPEED_STEPS, speed, false),
            SPEED_STEPS.into_iter().rev().find(|&step| step < speed)
        );
    }
    overlay.options.speed_percent = 215;
    for (key, expected) in [
        (OverlayHotkey::SpeedFaster, 215),
        (OverlayHotkey::SpeedSlower, 170),
        (OverlayHotkey::SpeedSlower, 130),
    ] {
        overlay.apply_extended_hotkey(key);
        assert_eq!(overlay.options.speed_percent, expected);
    }
}

#[test]
fn speed_hotkey_retimes_new_chat_without_refunding_reserved_slots() {
    for (rate, old_gap, next_gap) in [(0, 0.2, 0.2 / 1.3), (10, 0.1, 0.1)] {
        let mut options = OverlaySettings {
            max_visible: 40,
            speed_percent: 100,
            ..Default::default()
        };
        options.behavior.admission_per_second = rate;
        let (mut overlay, tx, _) = chat_overlay(options);
        for text in ["one", "two", "three"] {
            if text == "three" {
                overlay.apply_extended_hotkey(OverlayHotkey::SpeedFaster);
            }
            tx.try_send(DanmakuEvent::Message(DanmakuMessage {
                text: text.to_owned(),
                ..rich_message()
            }))
            .unwrap();
            overlay.drain_events(0.0);
        }
        assert_eq!(overlay.pending.len(), 3);
        assert!(
            (overlay.pending[1].release_at - overlay.pending[0].release_at - old_gap).abs() < 1e-5
        );
        assert!(
            (overlay.pending[2].release_at - overlay.pending[1].release_at - next_gap).abs() < 1e-5
        );
    }
}

#[test]
fn chat_delay_changes_retime_the_fifo_and_preserve_merge_ids() {
    let mut options = OverlaySettings::default();
    options.behavior.delay_ms = 5000;
    options.behavior.admission_per_second = 4;
    let (mut overlay, tx, _) = chat_overlay(options);
    let frame = Instant::now();
    for text in ["first", "first", "second"] {
        tx.try_send(DanmakuEvent::Message(DanmakuMessage {
            text: text.to_owned(),
            ..rich_message()
        }))
        .unwrap();
    }
    for _ in 0..4 {
        overlay.drain_events_at(1.0, frame);
    }
    assert_eq!(overlay.pending.len(), 2);
    overlay.apply_extended_hotkey(OverlayHotkey::DelayLess);
    assert_eq!(overlay.pending[0].release_at, 5.5);
    assert_eq!(overlay.pending[1].release_at, 5.75);
    overlay.settings.adjust_font(1.0);
    let font = overlay.settings.font_size;
    let mut next = overlay.options.clone();
    next.behavior.delay_ms = 0;
    overlay.apply_options(next);
    assert_eq!(overlay.settings.font_size, font);
    assert_eq!(overlay.pending[0].release_at, 1.0);
    assert_eq!(overlay.pending[1].release_at, 1.25);
    tx.try_send(DanmakuEvent::Message(rich_message())).unwrap();
    overlay.drain_events(1.25);
    assert_eq!(overlay.pending[2].release_at, 1.5);
    assert_ne!(overlay.pending[0].message.id, overlay.pending[2].message.id);
    assert_eq!(overlay.pipeline.count(&overlay.pending[0].message.id), 2);
    overlay.apply_extended_hotkey(OverlayHotkey::DelayMore);
    assert_eq!(overlay.pending[0].release_at, 1.5);
    assert_eq!(overlay.pending[2].release_at, 2.0);
}

#[test]
fn settings_reload_applies_filters_to_pending_and_active_chat_only() {
    let mut options = OverlaySettings::default();
    options.behavior.smooth_admission = false;
    options.behavior.delay_ms = 5000;
    let (mut overlay, tx, _) = chat_overlay(options);
    for text in ["hide first", "keep first", "hide waiting", "keep waiting"] {
        tx.try_send(DanmakuEvent::Message(DanmakuMessage {
            text: text.to_owned(),
            ..rich_message()
        }))
        .unwrap();
    }
    for _ in 0..4 {
        overlay.drain_events(1.0);
    }
    for item in overlay.pending.drain(..2) {
        overlay
            .scheduler
            .push_measured(item.message, 150.0, 6.0)
            .unwrap();
    }
    overlay
        .super_chats
        .push(1.0, &super_chat("paid", "user", "hide", 3000, 60));
    let mut fresh = overlay.options.clone();
    fresh.behavior.blocked_keywords = vec!["hide".into()];
    fresh.behavior.highlight_keywords = vec!["keep".into()];
    overlay.apply_options(fresh);
    assert_eq!(overlay.scheduler.active().len(), 1);
    assert_eq!(overlay.scheduler.active()[0].message.text, "keep first");
    assert_eq!(overlay.pending.len(), 1);
    assert_eq!(overlay.pending[0].message.text, "keep waiting");
    assert_eq!(overlay.highlighted_ids.len(), 2);
    assert_eq!(overlay.super_chats.len(), 1);
}

#[test]
fn room_sc_is_pid_scoped_and_explicit_sc_actions_take_precedence() {
    for mode in [ScMode::Full, ScMode::Compact, ScMode::Badge, ScMode::Off] {
        let token = room_sc_token(7, mode);
        assert_eq!(read_room_sc(7, &token), Some(mode));
        assert_eq!(read_room_sc(8, &token), None);
    }
    assert_eq!(read_room_sc(0, "0:badge"), None);
    assert_eq!(read_room_sc(7, "7:unknown"), None);
    let (mut left, _, keys) = chat_overlay(OverlaySettings::default());
    let (mut right, _, _) = chat_overlay(OverlaySettings::default());
    let ctx = egui::Context::default();
    left.start_room_sc(ScMode::Compact);
    right.start_room_sc(ScMode::Off);
    assert_eq!(left.visible_sc_mode(), ScMode::Compact);
    assert_eq!(right.visible_sc_mode(), ScMode::Off);
    assert_eq!(left.options.sc_mode, ScMode::Full);
    assert_eq!(right.options, left.options);
    let mut reload = left.options.clone();
    reload.font_size = 31;
    left.apply_options(reload.clone());
    assert_eq!(left.visible_sc_mode(), ScMode::Compact);
    keys.send(OverlayHotkey::ToggleSuperChat).unwrap();
    left.apply_hotkeys(&ctx);
    assert_eq!(left.visible_sc_mode(), ScMode::Off);
    keys.send(OverlayHotkey::ToggleSuperChat).unwrap();
    left.apply_hotkeys(&ctx);
    assert_eq!(left.visible_sc_mode(), ScMode::Compact);
    left.apply_extended_hotkey(OverlayHotkey::CycleSuperChat);
    assert_eq!(left.visible_sc_mode(), ScMode::Badge);
    assert_eq!(right.visible_sc_mode(), ScMode::Off);
    reload.sc_mode = ScMode::Compact;
    right.apply_options(reload.clone());
    assert_eq!(right.visible_sc_mode(), ScMode::Compact);
    reload.superchat_enabled = false;
    right.apply_options(reload);
    right.start_room_sc(ScMode::Full);
    assert_eq!(right.visible_sc_mode(), ScMode::Off);
}

#[test]
fn sc_cycle_after_f10_uses_the_visible_card_for_click_and_shortcut() {
    for click in [true, false] {
        let (mut overlay, _, keys) = chat_overlay(OverlaySettings {
            sc_mode: ScMode::Off,
            sc_clickable: true,
            ..Default::default()
        });
        let ctx = egui::Context::default();
        assert!(!overlay.settings.super_chat_visible);
        keys.send(OverlayHotkey::ToggleSuperChat).unwrap();
        overlay.apply_hotkeys(&ctx);
        assert!(overlay.settings.super_chat_visible);
        assert_eq!(overlay.options.sc_mode, ScMode::Off);
        assert!(overlay.sc_refresh.is_none());
        assert!(overlay.last_sc_refresh.is_none());
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.0));
        overlay.sc_area = rect;
        overlay.sc_cards.push((
            ScCardRect {
                rect,
                close: Rect::NOTHING,
            },
            1,
        ));
        for expected in [ScMode::Compact, ScMode::Badge, ScMode::Full] {
            if click {
                overlay.interaction.lock().unwrap().click = Some((10.0, 10.0));
                overlay.drain_sc_interaction(1.0);
            } else {
                keys.send(OverlayHotkey::CycleSuperChat).unwrap();
                overlay.apply_hotkeys(&ctx);
            }
            assert_eq!(overlay.visible_sc_mode(), expected);
            assert_eq!(
                overlay.options.sc_mode,
                if click { ScMode::Off } else { expected }
            );
        }
    }
}

#[test]
fn f10_ignores_pending_clicks_from_the_previous_sc_frame() {
    let (mut overlay, _, keys) = chat_overlay(OverlaySettings {
        sc_clickable: true,
        ..Default::default()
    });
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.0));
    overlay.sc_area = rect;
    overlay.sc_cards.push((
        ScCardRect {
            rect,
            close: Rect::NOTHING,
        },
        1,
    ));
    overlay.interaction.lock().unwrap().click = Some((10.0, 10.0));
    let ctx = egui::Context::default();
    keys.send(OverlayHotkey::ToggleSuperChat).unwrap();
    overlay.apply_hotkeys(&ctx);
    overlay.drain_sc_interaction(1.0);
    assert!(!overlay.settings.super_chat_visible);
    keys.send(OverlayHotkey::ToggleSuperChat).unwrap();
    overlay.apply_hotkeys(&ctx);
    overlay.drain_sc_interaction(1.0);
    assert!(overlay.settings.super_chat_visible);
    assert_eq!(overlay.options.sc_mode, ScMode::Full);
}

#[test]
fn sc_hit_dismisses_only_the_selected_anonymous_card() {
    let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
    for text in ["first", "second"] {
        overlay
            .super_chats
            .push(0.0, &super_chat("", "user", text, 3000, 60))
            .unwrap();
    }
    let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(720.0, 640.0));
    let layout = sc_layout(canvas, ScCorner::TopRight, 1.0, &[60.0, 60.0], 6, 0.0, 1.0);
    overlay.sc_area = layout.view;
    overlay.sc_cards = layout
        .cards
        .iter()
        .copied()
        .zip(
            overlay
                .super_chats
                .cards()
                .iter()
                .rev()
                .map(|card| card.display_id),
        )
        .collect();
    let click = layout.cards[0].close.center();
    // A delayed click on an old frame must not dismiss another anonymous card.
    for _ in 0..2 {
        overlay.interaction.lock().unwrap().click = Some((click.x, click.y));
        overlay.drain_sc_interaction(1.0);
    }
    assert_eq!(overlay.super_chats.len(), 1);
    assert_eq!(overlay.super_chats.cards()[0].text, "first");
    assert!(!overlay.super_chats.remove(""));
}

#[test]
fn sc_reload_preserves_reading_position_and_discards_old_targets() {
    let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
    let card = overlay
        .super_chats
        .push(0.0, &super_chat("paid", "user", "body", 3000, 60))
        .unwrap();
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(40.0));
    overlay
        .sc_cards
        .push((ScCardRect { rect, close: rect }, card.display_id));
    overlay.sc_area = rect;
    overlay.sc_scroll = 85.0;
    let mut options = overlay.options.clone();
    options.behavior.show_reverse = !options.behavior.show_reverse;
    overlay.apply_options(options.clone());
    assert_eq!(overlay.sc_scroll, 85.0);
    overlay.interaction.lock().unwrap().click = Some((10.0, 10.0));
    options.sc_corner = ScCorner::BottomLeft;
    overlay.apply_options(options);
    overlay.drain_sc_interaction(1.0);
    assert!(overlay.sc_cards.is_empty());
    assert_eq!(overlay.super_chats.len(), 1);
}

#[test]
fn sc_obstacle_uses_the_visible_stack_not_the_full_scroll_view() {
    let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
    let canvas = Rect::from_min_size(Pos2::new(15.0, 8.0), Vec2::new(720.0, 640.0));
    let layout = sc_layout(canvas, ScCorner::TopRight, 1.0, &[60.0], 6, 0.0, 1.0);
    overlay.scheduler = LaneScheduler::new(720.0, 640.0, 25.0, 8.0);
    let fixed = |mode| DanmakuMessage {
        mode,
        ..rich_message()
    };
    overlay
        .scheduler
        .push_measured(fixed(danmaku::DanmakuMode::Top), 500.0, 0.0)
        .unwrap();
    overlay.sc_area = layout.view;
    overlay.sc_cards.push((layout.cards[0], 1));
    overlay.update_sc_obstacle(canvas);
    assert_eq!(overlay.sc_obstacle, Some((12.0, 72.0, 440.0, 710.0)));
    assert!(overlay.reflow_pending);
    overlay.sc_bar_track = Some(Rect::from_min_size(
        Pos2::new(canvas.left() + 712.0, canvas.top() + 12.0),
        Vec2::new(8.0, 60.0),
    ));
    overlay.update_sc_obstacle(canvas);
    assert_eq!(overlay.sc_obstacle, Some((12.0, 72.0, 440.0, 720.0)));
    overlay.scheduler.set_fixed_obstacle(overlay.sc_obstacle);
    assert!(
        overlay
            .scheduler
            .push_measured(fixed(danmaku::DanmakuMode::Bottom), 500.0, 0.5)
            .is_some()
    );
}

#[test]
fn sc_snapshot_fills_limited_space_with_the_newest_missing_card() {
    let mut stack = ScCardStack::with_capacity(2);
    stack.push(30.0, &super_chat("live", "user", "live", 3000, 60));
    let timed = |id, end| SuperChat {
        end_time: Some(end),
        ..super_chat(id, "user", "message", 3000, 60)
    };
    stack.restore(
        30.0,
        130.0,
        vec![timed("old", 160), timed("recent", 180)],
        100,
    );
    assert_eq!(stack.cards()[0].id, "recent");
    assert_eq!(stack.cards()[1].id, "live");
}

#[test]
fn late_sc_replay_cannot_evict_a_newer_card_from_a_full_stack() {
    let mut stack = ScCardStack::with_capacity(1);
    stack
        .push(10.0, &super_chat("new", "user", "recent", 3000, 60))
        .unwrap();
    let old = SuperChat {
        end_time: Some(150),
        ..super_chat("old", "user", "replay", 3000, 60)
    };
    assert!(stack.push_at(20.0, Some(120.0), &old, 100).is_none());
    assert_eq!(stack.cards()[0].id, "new");
}

#[test]
fn sc_replay_and_f10_share_the_original_deadline_and_duration_scale() {
    let timed = |id, end| SuperChat {
        end_time: Some(end),
        ..super_chat(id, "user", "message", 3000, 60)
    };
    let mut stack = ScCardStack::new();
    let late = stack
        .push_at(20.75, Some(120.75), &timed("live", 160), 50)
        .unwrap();
    assert_eq!((late.created, late.expires), (0.0, 30.0));
    stack.restore(
        25.5,
        125.5,
        vec![timed("live", 160), timed("snapshot", 160)],
        50,
    );
    assert_eq!(stack.cards()[0].expires, 30.0);
    assert_eq!(stack.cards()[1].expires, 30.0);
    assert_eq!(stack.prune(29.999), 0);
    assert_eq!(stack.prune(30.0), 2);
    stack.restore(35.0, 135.0, vec![timed("scaled-expired", 160)], 50);
    assert!(stack.is_empty());
    let tail = stack
        .push_at(59.75, Some(159.75), &timed("tail", 160), 100)
        .unwrap();
    assert_eq!((tail.created, tail.expires), (0.0, 60.0));
    assert!(
        stack
            .push_at(60.0, Some(160.0), &timed("expired", 160), 200)
            .is_none()
    );
    let ahead = stack
        .push_at(60.0, Some(160.0), &timed("ahead", 230), 100)
        .unwrap();
    assert_eq!((ahead.created, ahead.expires), (60.0, 120.0));
    stack.restore(61.0, 161.0, vec![timed("before", 200)], 200);
    assert_eq!(stack.cards()[0].id, "before");
    assert_eq!(stack.cards()[0].expires, 160.0);
}

#[test]
fn super_chat_cards_expire_after_the_platform_duration() {
    // The legacy widget showed a card for exactly the server duration
    // (2 yuan -> 5 s, 30 yuan -> 60 s, 2000 yuan -> 300 s); no 8 s cap.
    assert_eq!(card_lifetime_secs(0), 1.0);
    assert_eq!(card_lifetime_secs(3), 3.0);
    assert_eq!(card_lifetime_secs(60), 60.0);
    assert_eq!(card_lifetime_secs(300), 300.0);
    assert_eq!(card_lifetime_secs(u32::MAX), 3600.0);
    let mut stack = ScCardStack::new();
    assert!(
        stack
            .push(0.0, &super_chat("a", "u", "t", 100, 60))
            .is_some()
    );
    assert!(
        stack
            .push(1.0, &super_chat("b", "u", "t", 100, 60))
            .is_some()
    );
    assert_eq!(stack.prune(59.999), 0);
    assert_eq!(stack.prune(60.0), 1);
    assert_eq!(stack.len(), 1);
    assert_eq!(stack.cards()[0].id, "b");
    assert_eq!(stack.prune(60.999), 0);
    assert_eq!(stack.prune(61.0), 1);
    assert!(stack.is_empty());
    assert_eq!(stack.prune(f64::NAN), 0);
}

#[test]
fn super_chat_replays_are_deduplicated_and_delete_removes_exact_card() {
    let mut stack = ScCardStack::new();
    assert!(
        stack
            .push(0.0, &super_chat("dup", "u", "t", 100, 60))
            .is_some()
    );
    assert!(
        stack
            .push(0.5, &super_chat("dup", "u", "t", 100, 60))
            .is_none()
    );
    assert_eq!(stack.len(), 1);
    // Empty ids are not deduplicated and cannot be deleted by address.
    assert!(
        stack
            .push(0.0, &super_chat("", "u2", "t2", 100, 60))
            .is_some()
    );
    assert!(
        stack
            .push(0.0, &super_chat("", "u3", "t3", 100, 60))
            .is_some()
    );
    assert_eq!(stack.len(), 3);
    assert!(!stack.remove("missing"));
    assert!(!stack.remove(""));
    assert!(stack.remove("dup"));
    assert_eq!(stack.len(), 2);
    assert!(
        stack
            .push(f64::NAN, &super_chat("x", "u", "t", 100, 60))
            .is_none()
    );
    assert_eq!(stack.len(), 2);
    stack.clear();
    assert!(stack.is_empty());
}

#[test]
fn super_chat_cards_store_truncated_text_and_bounded_ids() {
    let mut stack = ScCardStack::new();
    let card = stack
        .push(
            0.0,
            &super_chat(
                &"i".repeat(300),
                &"粉".repeat(100),
                &"字".repeat(500),
                500,
                60,
            ),
        )
        .expect("card");
    assert_eq!(card.user.chars().count(), SC_USER_MAX_CHARS);
    assert_eq!(card.text.chars().count(), SC_TEXT_MAX_CHARS);
    assert_eq!(card.id.chars().count(), SC_ID_MAX_CHARS);
    assert!(card.text.ends_with('…'));
    assert_eq!(card.created, 0.0);
    assert_eq!(card.expires, 60.0);
    assert_eq!(card.background_color, 0xedf5ff);
    // Empty text is allowed (some platforms send price-only messages).
    let empty = stack
        .push(1.0, &super_chat("empty", "u", "", 0, 60))
        .expect("card");
    assert!(empty.text.is_empty());
    assert_eq!(format_price(empty.price_cents), "0元");
}

#[test]
fn price_label_matches_the_legacy_yuan_wording() {
    // The legacy widget printed the integer yuan value plus 元.
    assert_eq!(format_price(0), "0元");
    assert_eq!(format_price(1), "0.01元");
    assert_eq!(format_price(100), "1元");
    assert_eq!(format_price(3000), "30元");
    assert_eq!(format_price(1234), "12.34元");
    assert_eq!(
        format_price(u64::MAX),
        format!("{}.{:02}元", u64::MAX / 100, u64::MAX % 100)
    );
    // Tier colours are still bounded for diagnostics, but the card no
    // longer paints them (server colours are authoritative).
    assert_ne!(sc_tier_color(0), sc_tier_color(1));
    assert_eq!(sc_tier_color(1), sc_tier_color(4_999));
    assert_ne!(sc_tier_color(4_999), sc_tier_color(5_000));
}

#[test]
fn paid_message_surface_alpha_uses_percentage_semantics() {
    // OpacityPercent=90 means 90 % opaque (alpha 230), not alpha byte 90.
    assert_eq!(surface_alpha(90, true), 230);
    assert_eq!(surface_alpha(100, true), 255);
    assert_eq!(surface_alpha(10, true), 26);
    assert_eq!(surface_alpha(0, true), surface_alpha(10, true));
    // Without SolidText the whole window opacity is applied elsewhere.
    assert_eq!(surface_alpha(90, false), 255);
}

#[test]
fn paid_message_geometry_matches_the_legacy_270px_widget() {
    // 270 px at 100 % scale in the legacy widget: 720p -> 270, 1080p -> 405.
    assert!((sc_card_width_points(1.0) - 270.0).abs() < 1e-3);
    assert!((sc_card_width_points(1.5) - 405.0).abs() < 1e-3);
    assert!((sc_card_width_points(2.0) - 540.0).abs() < 1e-3);
    assert!((sc_card_width_points(f32::NAN) - 270.0).abs() < 1e-3);
    // scale = ScScale% * pictureHeight/referenceHeight (ScaleWithWindow).
    let scale = sc_points_scale(100, 720.0, 720, true);
    assert!((scale - 1.0).abs() < 1e-3);
    let scale_hd = sc_points_scale(100, 1080.0, 720, true);
    assert!((scale_hd - 1.5).abs() < 1e-3);
    assert!((sc_points_scale(200, 720.0, 720, true) - 2.0).abs() < 1e-3);
    assert!((sc_points_scale(60, 720.0, 720, true) - 0.6).abs() < 1e-3);
    assert!((sc_points_scale(100, 720.0, 720, false) - 1.0).abs() < 1e-3);
    assert_eq!(sc_points_scale(0, f32::NAN, 720, true), 0.6);
    // Legacy corner margins/gaps: 10 px and 4 px at 100 %.
    assert!((SC_CARD_MARGIN - 10.0).abs() < 1e-6);
    assert!((SC_CARD_GAP - 4.0).abs() < 1e-6);
}

#[test]
fn danmaku_admission_is_bounded() {
    assert!(admit_danmaku(0));
    assert!(admit_danmaku(MAX_ACTIVE_DANMAKU - 1));
    assert!(!admit_danmaku(MAX_ACTIVE_DANMAKU));
    assert!(!admit_danmaku(usize::MAX));
    assert!(MAX_ACTIVE_DANMAKU > 0 && MAX_ACTIVE_DANMAKU <= 600);
}

#[test]
fn fatal_connection_error_is_shown_briefly_and_then_closes() {
    assert!(!fatal_expired(Duration::from_secs_f32(
        FATAL_DISPLAY_SECS - 0.1
    )));
    assert!(fatal_expired(Duration::from_secs_f32(FATAL_DISPLAY_SECS)));
    assert!(fatal_expired(Duration::from_secs(60)));
    assert!(!follow_exit_after_fatal(Duration::from_secs_f32(
        FATAL_DISPLAY_SECS
    )));
    assert!(follow_exit_after_fatal(Duration::from_secs_f32(
        FOLLOW_FATAL_EXIT_SECS
    )));
    assert!(FOLLOW_FATAL_EXIT_SECS > FATAL_DISPLAY_SECS);
}

#[test]
fn platform_message_colour_is_normalized_to_rgb() {
    let colour = message_color(0x12_34_56);
    assert_eq!(
        (colour.r(), colour.g(), colour.b(), colour.a()),
        (0x12, 0x34, 0x56, 255)
    );
    assert_eq!(message_color(0xff_ff_ff), Color32::WHITE);
}

#[test]
fn environment_overrides_are_clamped_and_ignore_invalid_values() {
    let defaults = settings_from_env(|_| None);
    assert_eq!(defaults, DisplaySettings::default());
    let settings = settings_from_env(|key| match key {
        ENV_FONT_PX => Some(" 33 ".into()),
        ENV_DANMAKU => Some("OFF".into()),
        ENV_SUPER_CHAT => Some("show".into()),
        _ => None,
    });
    assert_eq!(settings.font_size, 33.0);
    assert!(!settings.danmaku_visible);
    assert!(settings.super_chat_visible);
    let clamped = settings_from_env(|key| match key {
        ENV_FONT_PX => Some("9999".into()),
        _ => None,
    });
    assert_eq!(clamped.font_size, MAX_FONT_SIZE);
    let invalid = settings_from_env(|key| match key {
        ENV_FONT_PX => Some("not-a-number".into()),
        ENV_DANMAKU => Some("maybe".into()),
        ENV_SUPER_CHAT => Some("".into()),
        _ => None,
    });
    assert_eq!(invalid, DisplaySettings::default());
}

#[test]
fn diagnostic_fixture_parses_bounded_synthetic_events_offline() {
    let text = r#"{"initial_delay_ms":1234567,"interval_ms":0,"events":[
            {"Message":{"id":"m1","user":"合成","text":"弹幕","color":16711680,"mode":"Scroll","font_size":25}},
            {"SuperChat":{"id":"sc1","user":"舰长","text":"sc","price_cents":3000,"duration_secs":60}},
            {"Status":"合成状态"}
        ]}"#;
    let plan = parse_fixture(text).expect("valid fixture");
    assert_eq!(plan.initial_delay_ms, FIXTURE_MAX_DELAY_MS);
    assert_eq!(plan.interval_ms, 1);
    assert_eq!(plan.events.len(), 3);
    assert!(matches!(plan.events[0], DanmakuEvent::Message(_)));
    assert!(matches!(plan.events[1], DanmakuEvent::SuperChat(_)));
    assert!(matches!(plan.events[2], DanmakuEvent::Status(_)));
    let defaults = parse_fixture(r#"{"events":[{"Status":"x"}]}"#).expect("defaults");
    assert_eq!(defaults.initial_delay_ms, 0);
    assert_eq!(defaults.interval_ms, FIXTURE_INTERVAL_MS);
    for invalid in [r#"{"events":[]}"#, r#"{}"#, "not json", ""] {
        assert!(parse_fixture(invalid).is_err(), "{invalid}");
    }
    let too_many = serde_json::json!({
        "events": vec![serde_json::json!({"Status": "x"}); MAX_FIXTURE_EVENTS + 1],
    });
    assert!(parse_fixture(&too_many.to_string()).is_err());
}

#[test]
fn diagnostic_force_show_is_opt_in_and_default_off() {
    assert!(!diag_force_show_from(|_| None));
    for value in ["0", "", "false", "yes", "1 2", "true"] {
        assert!(
            !diag_force_show_from(|_| Some(value.to_string())),
            "{value}"
        );
    }
    assert!(diag_force_show_from(
        |key| (key == ENV_DIAG_FORCE_SHOW).then(|| "1".to_string())
    ));
    assert!(diag_force_show_from(|_| Some(" 1 ".to_string())));
    assert_eq!(ENV_FIXTURE, "LIVE_HUB_OVERLAY_FIXTURE");
    assert_eq!(ENV_DIAG_FORCE_SHOW, "LIVE_HUB_OVERLAY_DIAG_FORCE_SHOW");
}

#[test]
fn danmaku_label_follows_the_legacy_prefix_order_and_settings() {
    let message = rich_message();
    let options = OverlaySettings::default();
    assert_eq!(message_label(&message, &options), "合成弹幕");
    let all = OverlaySettings {
        show_guard: true,
        show_medal: true,
        show_user_level: true,
        show_user_name: true,
        ..OverlaySettings::default()
    };
    assert_eq!(
        message_label(&message, &all),
        "[舰长] [合成12] U18 观众甲: 合成弹幕"
    );
    let guard_only = OverlaySettings {
        show_guard: true,
        ..OverlaySettings::default()
    };
    for (level, tag) in [(1, "[总督] "), (2, "[提督] "), (3, "[舰长] ")] {
        let mut message = rich_message();
        message.guard_level = level;
        assert_eq!(
            message_label(&message, &guard_only),
            format!("{tag}合成弹幕")
        );
    }
    let mut no_medal_level = rich_message();
    no_medal_level.medal = Some(danmaku::Medal {
        name: "合成".into(),
        level: 0,
        color: 0,
    });
    assert_eq!(
        message_label(&no_medal_level, &all),
        "[舰长] U18 观众甲: 合成弹幕"
    );
    let long = DanmakuMessage {
        text: "字".repeat(900),
        ..rich_message()
    };
    assert_eq!(
        message_label(&long, &options).chars().count(),
        overlay_truncate_limit()
    );
}

fn overlay_truncate_limit() -> usize {
    512
}

#[test]
fn window_relative_font_text_opacity_and_edges_are_bounded() {
    // A 1080p picture at the 720 reference height scales the base 25px up.
    assert!((effective_font_px(25.0, 1080.0, 720, true) - 37.5).abs() < 1e-3);
    assert!((effective_font_px(25.0, 360.0, 720, true) - 12.5).abs() < 1e-3);
    assert_eq!(effective_font_px(25.0, 1080.0, 720, false), 25.0);
    assert_eq!(effective_font_px(25.0, f32::NAN, 720, true), 25.0);
    assert_eq!(effective_font_px(999.0, 1080.0, 720, true), MAX_FONT_SIZE);

    let color = Color32::from_rgb(10, 20, 30);
    assert_eq!(apply_text_opacity(color, 100).a(), 255);
    assert_eq!(apply_text_opacity(color, 50).a(), 127);
    assert_eq!(apply_text_opacity(color, 0).a(), 25);
    // Colour32 stores premultiplied alpha, so only the alpha channel is a
    // stable contract here; the RGB channels are derived by egui.
    assert_eq!(apply_text_opacity(color, 100), color);

    // The outline is a pen around the glyphs: 8 directions, radius bounded
    // by the font size (penWidth = strokeWidth * max(1, fontSize*0.05)).
    assert_eq!(stroke_offsets(TextBorderStyle::Outline, 1.0, 25.0).len(), 8);
    assert_eq!(stroke_offsets(TextBorderStyle::Heavy, 1.0, 25.0).len(), 8);
    assert_eq!(
        stroke_offsets(TextBorderStyle::Shadow, 1.0, 25.0),
        vec![(1.25, 1.25)]
    );
    // A larger glyph gets a proportionally larger pen; heavy doubles it.
    let outline = stroke_offsets(TextBorderStyle::Outline, 1.0, 100.0);
    assert!((outline[0].0.abs() - 2.5).abs() < 1e-3);
    let heavy = stroke_offsets(TextBorderStyle::Heavy, 2.0, 100.0);
    assert!((heavy[0].0.abs() - 10.0).abs() < 1e-3);
    // Degenerate values fall back to the minimum pen and never explode.
    assert_eq!(
        stroke_offsets(TextBorderStyle::Outline, f32::NAN, f32::NAN).len(),
        8
    );
    for (dx, dy) in stroke_offsets(TextBorderStyle::Heavy, 999.0, 999.0) {
        assert!(dx.abs() <= 32.0 && dy.abs() <= 32.0);
    }

    // Platform/small emoticons are 1.25x the glyph height; only the
    // platform "large" flag uses the 1.8x bulge.
    let (small, small_height) = emoticon_size(20.0, EmoteSizeMode::Small, 32, 32);
    assert!((small_height - 25.0).abs() < 1e-3);
    assert!((small - 25.0).abs() < 1e-3);
    let (wide, _) = emoticon_size(20.0, EmoteSizeMode::Platform, 100, 20);
    assert!(wide <= 20.0 * 4.0);
    let (_, large_height) = emoticon_size(20.0, EmoteSizeMode::Large, 0, 0);
    assert!((large_height - 36.0).abs() < 1e-3);
}

#[test]
fn platform_large_marker_never_overrides_a_small_emote_choice() {
    // Legacy: large = mode==large || (mode==platform && platform large).
    assert_eq!(
        effective_emote_size(EmoteSizeMode::Small, true),
        EmoteSizeMode::Small
    );
    assert_eq!(
        effective_emote_size(EmoteSizeMode::Small, false),
        EmoteSizeMode::Small
    );
    assert_eq!(
        effective_emote_size(EmoteSizeMode::Platform, true),
        EmoteSizeMode::Large
    );
    assert_eq!(
        effective_emote_size(EmoteSizeMode::Platform, false),
        EmoteSizeMode::Platform
    );
    assert_eq!(
        effective_emote_size(EmoteSizeMode::Large, false),
        EmoteSizeMode::Large
    );
    // Reserved rows follow the same effective size as the painter.
    assert_eq!(emote_rows(true, true, EmoteSizeMode::Small, true), 1);
    assert_eq!(emote_rows(true, true, EmoteSizeMode::Platform, true), 2);
    assert_eq!(emote_rows(true, true, EmoteSizeMode::Platform, false), 1);
    assert_eq!(emote_rows(true, true, EmoteSizeMode::Large, false), 2);
    assert_eq!(emote_rows(false, true, EmoteSizeMode::Large, true), 1);
    assert_eq!(emote_rows(true, false, EmoteSizeMode::Large, true), 1);
}

#[test]
fn wide_fixed_messages_respect_the_scrolling_filter_when_measured_and_reflowed() {
    use danmaku::DanmakuMode;
    let ctx = egui::Context::default();
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(220.0, 600.0));
        for show in [true, false] {
            let mut options = OverlaySettings::default();
            options.behavior.show_scrolling = show;
            options.behavior.fixed_overflow_to_scroll = true;
            options.behavior.delay_ms = 0;
            let (mut overlay, tx, _) = chat_overlay(options);
            overlay.update_metrics(rect, 1.0, 0.0);
            let message = DanmakuMessage {
                mode: DanmakuMode::Top,
                text: "W".repeat(80),
                ..rich_message()
            };
            tx.try_send(DanmakuEvent::Message(message.clone())).unwrap();
            overlay.drain_events(0.0);
            assert_eq!(overlay.pending.len(), 1);
            overlay.paint_danmaku(
                &painter,
                rect,
                0.0,
                #[cfg(windows)]
                &mut None,
            );
            assert_eq!(overlay.scheduler.active().len(), show as usize);
            let _ = overlay.scheduler.take_active();
            overlay
                .scheduler
                .push_measured(message, 100.0, 0.0)
                .unwrap();
            overlay.reflow_active(&painter, 0.1);
            assert_eq!(overlay.scheduler.active().len(), show as usize);
            if show {
                assert_eq!(
                    overlay.scheduler.active()[0].message.mode,
                    DanmakuMode::Scroll
                );
            }
        }
    });
}

#[test]
fn wide_emote_uses_the_same_width_for_rendering_and_reflow() {
    const URL: &str = "https://i0.hdslb.com/synthetic-layout.png";
    let ctx = egui::Context::default();
    let (_, events) = danmaku::bounded_channel(16);
    let (_, keys) = std::sync::mpsc::channel();
    let mut options = OverlaySettings::default();
    options.behavior.show_images = true;
    options.behavior.merge_duplicates = false;
    options.show_user_name = true;
    options.emote_size = EmoteSizeMode::Platform;
    let mut overlay = Overlay::new(
        &eframe::CreationContext::_new_kittest(ctx.clone()),
        events,
        Cancellation::new(),
        Default::default(),
        options.clone(),
        true,
        keys,
        shared_options(options),
        None,
    );
    overlay.emoticons.clear();
    assert!(overlay.emoticons.add("[x]", URL));
    overlay.metrics.width = 960.0;
    overlay.metrics.font_points = 25.0;
    overlay.scheduler = LaneScheduler::new(960.0, 128.0, 25.0, 8.0);
    let inline: danmaku::DanmakuMessage = serde_json::from_str(
        r#"{"id":"inline","user":"","text":"[x]","mode":"Scroll","color":16777215,"font_size":25}"#,
    )
    .unwrap();
    let mut direct = inline.clone();
    direct.id = "direct".into();
    direct.text = "Image unavailable".into();
    direct.user = "Synthetic viewer".into();
    direct.font_size = 35;
    direct.image_url = Some(URL.into());

    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let font = FontId::proportional(25.0);
        let fallback = painter
            .layout_no_wrap("[x]".into(), font.clone(), Color32::WHITE)
            .size()
            .x;
        let measure_inline =
            |overlay: &Overlay| overlay.scheduled_message_width(&painter, &inline, &font);
        let draw_inline = |overlay: &mut Overlay| {
            paint_label_segments(
                &painter,
                Pos2::ZERO,
                "[x]",
                &font,
                Color32::WHITE,
                &overlay.options,
                &[],
                None,
                Some(&overlay.emoticons),
                None,
                &mut overlay.image_textures,
                &overlay.image_loader,
            )
        };
        let direct_font = FontId::proportional(35.0);
        let direct_fallback = painter
            .layout_no_wrap(
                message_label(&direct, &overlay.options),
                direct_font.clone(),
                Color32::WHITE,
            )
            .size()
            .x;
        assert!(
            (overlay.scheduled_message_width(&painter, &direct, &direct_font)
                - (direct_fallback + 8.0))
                .abs()
                < 0.01
        );

        let wide = ctx.load_texture(
            "synthetic-wide-emoticon",
            egui::ColorImage::filled([195, 60], Color32::RED),
            egui::TextureOptions::LINEAR,
        );
        overlay.image_textures.insert(URL.into(), wide, false);
        // During the upload frame the scheduler and the painter still use
        // the literal code; the fresh texture enters layout together next frame.
        assert!((measure_inline(&overlay) - (fallback + 8.0)).abs() < 0.01);
        assert!((draw_inline(&mut overlay) - fallback).abs() < 0.01);
        let first = overlay
            .scheduler
            .push_measured(inline.clone(), fallback + 8.0, 0.0)
            .unwrap();
        let second = overlay
            .scheduler
            .push_measured(inline.clone(), fallback + 8.0, 0.5)
            .unwrap();
        assert_eq!(first.lane, second.lane);

        assert!(overlay.image_textures.begin_frame());
        assert!((draw_inline(&mut overlay) - 101.56).abs() < 0.1);
        assert!((measure_inline(&overlay) - 109.56).abs() < 0.1);
        overlay.reflow_active(&painter, 0.5);
        let active = overlay.scheduler.active();
        assert_eq!(active.len(), 2);
        assert_ne!(active[0].lane, active[1].lane);
        assert!((active[0].progress(0.5) - first.progress(0.5)).abs() < 0.01);

        let _ = overlay.scheduler.take_active();
        let prefix = painter
            .layout_no_wrap(
                message_prefix(&direct, &overlay.options),
                direct_font.clone(),
                Color32::WHITE,
            )
            .size()
            .x;
        let direct_width = 35.0 * 1.25 * (195.0 / 60.0) + prefix + 8.0;
        assert!(
            (overlay.scheduled_message_width(&painter, &direct, &direct_font) - direct_width).abs()
                < 0.01
        );
        overlay
            .scheduler
            .push_measured_scaled(direct.clone(), direct_fallback + 8.0, 1, 1.4, 0.0)
            .unwrap();
        overlay.reflow_active(&painter, 0.5);
        assert!((overlay.scheduler.active()[0].width - direct_width).abs() < 0.01);
    });
}

#[test]
fn highlight_survives_the_duplicate_merge_id_rewrite() {
    // R08 regression: the pipeline rewrites ids to local-merge-N; storing the
    // wire id made the painter's lookup miss and dropped the highlight colour.
    let mut pipeline =
        crate::chat_pipeline::ChatPipeline::new(crate::core::DanmakuBehavior::default());
    let wire = rich_message();
    let first = pipeline.admit(wire.clone(), 0.0).expect("first admitted");
    assert_ne!(first.message.id, wire.id);
    assert!(first.message.id.starts_with("local-merge-"));
    let mut highlighted = std::collections::BTreeSet::new();
    remember_highlight(&mut highlighted, true, &first.message.id);
    // The painter resolves the colour on the scheduled item, i.e. this id.
    assert!(highlighted.contains(&first.message.id));
    assert!(!highlighted.contains(&wire.id));
    // A repeat merges into the same group: no new item, same highlighted id.
    assert!(pipeline.admit(wire.clone(), 0.1).is_none());
    assert_eq!(pipeline.count(&first.message.id), 2);
    assert!(highlighted.contains(&first.message.id));
}

#[test]
fn merge_respects_visible_names_emotes_and_font_sizes() {
    let mut options = OverlaySettings {
        show_user_name: true,
        ..Default::default()
    };
    options.behavior.smooth_admission = false;
    let (mut overlay, tx, _) = chat_overlay(options);
    for (name, url, size) in [
        ("A", "one", 25),
        ("A", "one", 25),
        ("B", "one", 25),
        ("A", "two", 25),
        ("A", "one", 30),
    ] {
        tx.try_send(DanmakuEvent::Message(DanmakuMessage {
            id: String::new(),
            user: name.into(),
            image_url: Some(url.into()),
            text: "[表情]".into(),
            font_size: size,
            ..rich_message()
        }))
        .unwrap();
    }
    for _ in 0..6 {
        overlay.drain_events(1.0);
    }
    assert_eq!(overlay.pending.len(), 4);
    let first = overlay.pending[0].message.clone();
    let repeat = overlay.pipeline.count(&first.id);
    assert_eq!(repeat, 2);
    assert_eq!(overlay.display_label(&first, false, repeat), "A: [表情] ×2");
    assert!(overlay.display_label(&first, true, repeat).ends_with("×2"));
    let ctx = egui::Context::default();
    overlay.metrics.font_points = 25.0;
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let texture = ctx.load_texture(
            "synthetic",
            egui::ColorImage::filled([80, 40], Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );
        overlay.image_textures.insert("one".into(), texture, false);
        overlay.image_textures.begin_frame();
        let font = FontId::proportional(25.0);
        let width = overlay.scheduled_message_width(&painter, &first, &font);
        let mut lanes = LaneScheduler::new(1280.0, 720.0, 25.0, 8.0);
        let flight = lanes.push_measured(first.clone(), width, 0.0).unwrap();
        for count in [2, 20, 300, 9999] {
            let merged = overlay.merged_message_font(&painter, &flight, count);
            let actual = overlay.measured_message_width(&painter, &first, &merged, count);
            assert!(
                actual <= flight.width,
                "count={count}, actual={actual}, width={width}"
            );
        }
    });
}

#[test]
fn unmerged_empty_wire_ids_do_not_share_overlay_highlights() {
    let mut options = OverlaySettings::default();
    options.behavior.merge_duplicates = false;
    options.behavior.smooth_admission = false;
    options.behavior.highlight_keywords = vec!["special".into()];
    let (mut overlay, tx, _) = chat_overlay(options);
    for text in ["special", "ordinary"] {
        tx.try_send(DanmakuEvent::Message(DanmakuMessage {
            id: String::new(),
            text: text.into(),
            ..rich_message()
        }))
        .unwrap();
    }
    for _ in 0..4 {
        overlay.drain_events(1.0);
    }
    assert_eq!(overlay.pending.len(), 2);
    assert!(
        overlay
            .highlighted_ids
            .contains(&overlay.pending[0].message.id)
    );
    assert!(
        !overlay
            .highlighted_ids
            .contains(&overlay.pending[1].message.id)
    );
}

#[test]
fn local_emoticon_dictionary_wires_the_render_path() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("emoticons.json");
    std::fs::write(
        &path,
        r#"{"code":0,"data":{"packages":[{"emoticons":[
                {"emoji":"[合成笑]","url":"https://i0.hdslb.com/bfs/live/synthetic.png"}]}]}}"#,
    )
    .unwrap();
    let dictionary = load_local_emoticons(&path).expect("dictionary");
    assert_eq!(dictionary.len(), 1);
    // The text-code segment becomes an image segment in the render path.
    let segments = label_segments("hi[合成笑]", Some(&dictionary), None);
    assert!(
        matches!(
            segments[1],
            crate::danmaku::rich::TextSegment::Emoticon { .. }
        ),
        "{segments:?}"
    );
    // Malformed / missing files degrade to plain text without failing.
    std::fs::write(&path, "not json").unwrap();
    assert!(load_local_emoticons(&path).is_none());
    assert!(load_local_emoticons(&directory.path().join("missing.json")).is_none());
}

#[test]
fn local_douyin_emoji_dictionary_wires_the_render_path_too() {
    // Offline acceptance can point LIVE_HUB_EMOTICON_JSON at the raw
    // Douyin emoji/list response shape, which is what the live receiver
    // caches; both shapes must reach the same render path.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("emoji-list.json");
    std::fs::write(
        &path,
        r#"{"status_code":0,"emoji_list":[
                {"display_name":"[合成捂脸]","emoji_url":{"url_list":[
                    "https://p3.douyinpic.com/obj/synthetic.webp"]}}]}"#,
    )
    .unwrap();
    let dictionary = load_local_emoticons(&path).expect("douyin dictionary");
    assert_eq!(dictionary.len(), 1);
    assert_eq!(
        dictionary.get("[合成捂脸]"),
        Some("https://p3.douyinpic.com/obj/synthetic.webp")
    );
    let segments = label_segments("[合成捂脸]", Some(&dictionary), None);
    assert!(
        matches!(
            segments.as_slice(),
            [crate::danmaku::rich::TextSegment::Emoticon { .. }]
        ),
        "{segments:?}"
    );
}

#[test]
fn emoji_sheet_default_path_prefers_the_explicit_override_then_executable_assets() {
    use image::ImageEncoder;
    let directory = tempfile::tempdir().unwrap();
    let exe_dir = directory.path().join("exe");
    let cwd = directory.path().join("cwd");
    std::fs::create_dir_all(exe_dir.join("assets")).unwrap();
    std::fs::create_dir_all(cwd.join("assets")).unwrap();
    let write_png = |path: &Path| {
        let mut pixels = vec![0u8; 2 * 2 * 4];
        for (index, byte) in pixels.iter_mut().enumerate() {
            if index % 4 == 3 {
                *byte = 255;
            }
        }
        let file = std::fs::File::create(path).unwrap();
        image::codecs::png::PngEncoder::new(file)
            .write_image(&pixels, 2, 2, image::ExtendedColorType::Rgba8)
            .unwrap();
    };
    // Nothing present yet.
    assert_eq!(resolve_emoji_sheet(None, Some(&exe_dir), Some(&cwd)), None);
    // The executable's assets/ wins over the current directory.
    write_png(&exe_dir.join("assets").join("emoji-sheet.png"));
    write_png(&cwd.join("assets").join("emoji-sheet.png"));
    assert_eq!(
        resolve_emoji_sheet(None, Some(&exe_dir), Some(&cwd)),
        Some(exe_dir.join("assets").join("emoji-sheet.png"))
    );
    // An explicit path still wins, but only when it exists.
    let explicit = cwd.join("custom.png");
    assert_eq!(
        resolve_emoji_sheet(Some(&explicit), Some(&exe_dir), Some(&cwd)),
        Some(exe_dir.join("assets").join("emoji-sheet.png"))
    );
    write_png(&explicit);
    assert_eq!(
        resolve_emoji_sheet(Some(&explicit), Some(&exe_dir), Some(&cwd)),
        Some(explicit)
    );
    // A plain emoji-sheet.png next to the executable is also accepted.
    let bare = directory.path().join("bare");
    std::fs::create_dir_all(&bare).unwrap();
    write_png(&bare.join("emoji-sheet.png"));
    assert_eq!(
        resolve_emoji_sheet(None, Some(&bare), None),
        Some(bare.join("emoji-sheet.png"))
    );
}

#[test]
fn bundled_colour_emoji_sheet_loads_with_its_manifest() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("emoji-sheet.png");
    if !path.is_file() {
        // The asset is supplied by the packaging step; absence is not a failure
        // of this unit test.
        return;
    }
    let context = egui::Context::default();
    let sheet = ColorEmojiSheet::load(&context, &path).expect("bundled sheet decodes");
    assert!(
        sheet.width >= 1024 && sheet.height >= 1024,
        "{}x{}",
        sheet.width,
        sheet.height
    );
    assert_eq!(sheet.manifest.cell, 40);
    assert_eq!(sheet.manifest.columns, 48);
    assert!(sheet.manifest.plain_count > 3000);
    let (x, y) = sheet.manifest.cell_for(0x1F600, false).expect("known cell");
    assert!(sheet.cell(x, y).is_some());
    assert!(sheet.manifest.sequence_count > 100);
    // egui caps texture side at 2048: the 1920x3360 sheet must be tiled, and
    // a cell in a later tile must still resolve to a valid texture.
    assert_eq!(sheet.rows_per_tile, 51 * 40);
    assert_eq!(sheet.tiles.len(), 2);
    assert!(
        sheet
            .tiles
            .iter()
            .all(|tile| tile.height as usize <= MAX_TEXTURE_SIDE
                && tile.top + tile.height <= sheet.height as u32)
    );
    let (last_x, last_y) = sheet
        .manifest
        .cell_at(sheet.manifest.plain_count.saturating_sub(1))
        .expect("last plain cell");
    assert!(last_y >= sheet.rows_per_tile, "y={last_y}");
    assert!(sheet.cell(last_x, last_y).is_some());
}

#[test]
fn transparent_emoji_uses_text_in_danmaku_sc_and_painted_labels() {
    use egui::epaint::Shape;
    let ctx = egui::Context::default();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/emoji-sheet.png");
    let sheet = ColorEmojiSheet::load(&ctx, &path).expect("bundled sheet");
    assert_eq!(sheet.manifest.cell_for('★' as u32, false), Some((200, 0)));
    assert!(sheet.cell(200, 0).is_none());
    let (smile, _) = sheet.cell(0, 2080).expect("😀 in the second texture");
    let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
    overlay.color_emoji = Some(sheet);
    overlay.options.show_color_emoji = true;
    overlay.options.show_user_name = true;
    overlay.options.behavior.show_images = false;
    overlay.options.behavior.merge_duplicates = false;
    let mut message = chat_message("★a😀");
    message.user = "U★".into();
    let label = message_label(&message, &overlay.options);
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let font = FontId::proportional(25.0);
        let expected = painter
            .layout_no_wrap("U★: ★a".into(), font.clone(), Color32::WHITE)
            .size()
            .x
            + font.size * 1.18;
        let reserved = overlay.scheduled_message_width(&painter, &message, &font);
        assert!((reserved - expected - 8.0).abs() < 0.01);
        assert!((overlay.sc_text_width(&painter, &label, &font) - expected).abs() < 0.01);
        assert_eq!(
            overlay.wrap_sc_lines(&painter, &label, &font, expected + 0.1, 1),
            vec![label.clone()]
        );
        let painted = paint_label_segments(
            &painter,
            Pos2::ZERO,
            &label,
            &font,
            Color32::WHITE,
            &overlay.options,
            &[],
            overlay.color_emoji.as_ref(),
            None,
            overlay.color_emoji.as_ref().map(|sheet| &sheet.manifest),
            &mut overlay.image_textures,
            &overlay.image_loader,
        );
        assert!((painted - expected).abs() < 0.01);
    });
    assert!(output.shapes.iter().any(|shape| {
        matches!(&shape.shape, Shape::Text(text) if text.galley.text() == "U★: ★a")
    }));
    assert!(
        output
            .shapes
            .iter()
            .any(|shape| { matches!(&shape.shape, Shape::Mesh(mesh) if mesh.texture_id == smile) })
    );
}

#[test]
fn colour_emoji_sheet_loads_from_an_explicit_local_file_with_manifest() {
    use image::ImageEncoder;
    let directory = tempfile::tempdir().unwrap();
    let sheet_path = directory.path().join("emoji-sheet.png");
    let manifest_path = directory.path().join("emoji-sheet.txt");
    let mut pixels = vec![0u8; 4 * 4 * 4];
    for (index, byte) in pixels.iter_mut().enumerate() {
        if index % 4 == 3 {
            *byte = 255;
        }
    }
    let file = std::fs::File::create(&sheet_path).unwrap();
    image::codecs::png::PngEncoder::new(file)
        .write_image(&pixels, 4, 4, image::ExtendedColorType::Rgba8)
        .unwrap();
    std::fs::write(
        &manifest_path,
        "CELL=2
COLUMNS=2
PLAINCOUNT=2
PLAIN=2764-2765
VS=2764-2764
",
    )
    .unwrap();
    let ctx = egui::Context::default();
    let sheet = ColorEmojiSheet::load(&ctx, &sheet_path).expect("sheet");
    assert_eq!((sheet.width, sheet.height), (4, 4));
    // The sibling manifest is picked up automatically.
    assert_eq!(sheet.manifest.cell, 2);
    let (_, uv) = sheet.cell(0, 0).expect("cell");
    assert!(uv.min.x == 0.0 && uv.max.x > uv.min.x);
    assert!(sheet.cell(2, 0).is_some());
    assert!(sheet.cell(4, 4).is_none());
    // An undecodable sheet stays disabled instead of crashing.
    std::fs::write(&sheet_path, b"not an image").unwrap();
    assert!(ColorEmojiSheet::load(&ctx, &sheet_path).is_none());
}

#[test]
fn crowded_scaling_and_fixed_overflow_policies_are_pure() {
    assert_eq!(crowd_scale(0, 150, true, 85), 1.0);
    assert_eq!(crowd_scale(10, 150, true, 85), 1.0);
    // 80% occupancy or more shrinks to the configured percentage.
    assert!((crowd_scale(120, 150, true, 85) - 0.85).abs() < 1e-4);
    assert_eq!(crowd_scale(150, 150, false, 85), 1.0);
    assert_eq!(crowd_scale(150, 0, true, 85), 1.0);
    assert!((crowd_scale(150, 150, true, 255) - 1.0).abs() < 1e-4);
    assert!((crowd_scale(150, 150, true, 0) - 0.7).abs() < 1e-4);

    let scroll = danmaku::DanmakuMode::Scroll;
    let top = danmaku::DanmakuMode::Top;
    let bottom = danmaku::DanmakuMode::Bottom;
    let reverse = danmaku::DanmakuMode::Reverse;
    assert_eq!(effective_mode(top, 100.0, 500.0, true), top);
    assert_eq!(effective_mode(top, 600.0, 500.0, true), scroll);
    assert_eq!(effective_mode(bottom, 600.0, 500.0, true), scroll);
    assert_eq!(effective_mode(bottom, 600.0, 500.0, false), bottom);
    assert_eq!(effective_mode(scroll, 600.0, 500.0, true), scroll);
    assert_eq!(effective_mode(reverse, 600.0, 500.0, true), reverse);
}

#[test]
fn full_sc_layout_cache_reuses_live_cards_and_rewraps_only_affected_text() {
    const URL: &str = "https://i0.hdslb.com/synthetic-layout.png";
    let ctx = egui::Context::default();
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        let painter = ctx.layer_painter(egui::LayerId::background());
        let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
        overlay.options.behavior.show_images = true;
        overlay.emoticons.clear();
        assert!(overlay.emoticons.add("[x]", URL));
        let mut message = super_chat("", "viewer", "original", 3000, 60);
        message.message_trans = "[x]".repeat(16);
        let image_id = overlay.super_chats.push(0.0, &message).unwrap().display_id;
        for _ in 1..MAX_SC_CARDS {
            overlay
                .super_chats
                .push(0.0, &super_chat("", "viewer", "plain", 3000, 60))
                .unwrap();
        }
        let plain_id = overlay.super_chats.cards()[1].display_id;
        let initial = overlay.sc_body_heights(&painter, 1.0, 270.0);
        assert_eq!(initial.len(), MAX_SC_CARDS);
        let image = overlay.sc_bodies[&image_id].body.clone();
        let plain = overlay.sc_bodies[&plain_id].body.clone();
        for _ in 0..10 {
            assert_eq!(overlay.sc_body_heights(&painter, 1.0, 270.0), initial);
            assert!(Arc::ptr_eq(&overlay.sc_bodies[&plain_id].body, &plain));
            assert!(Arc::ptr_eq(&overlay.sc_bodies[&image_id].body, &image));
        }
        let wide = ctx.load_texture(
            "synthetic-sc",
            egui::ColorImage::filled([195, 60], Color32::RED),
            egui::TextureOptions::LINEAR,
        );
        overlay.image_textures.insert(URL.into(), wide, false);
        assert_eq!(overlay.sc_body_heights(&painter, 1.0, 270.0), initial);
        assert!(overlay.image_textures.begin_frame());
        let with_image = overlay.sc_body_heights(&painter, 1.0, 270.0);
        assert_ne!(with_image, initial);
        assert!(!Arc::ptr_eq(&overlay.sc_bodies[&image_id].body, &image));
        assert!(Arc::ptr_eq(&overlay.sc_bodies[&plain_id].body, &plain));
        overlay.emoticons.clear();
        overlay.emoticons_version += 1;
        assert_eq!(overlay.sc_body_heights(&painter, 1.0, 270.0), initial);
        overlay.super_chats.dismiss(image_id);
        overlay.sc_body_heights(&painter, 1.5, 405.0);
        assert!(!overlay.sc_bodies.contains_key(&image_id));
        assert!(!Arc::ptr_eq(&overlay.sc_bodies[&plain_id].body, &plain));
        overlay.super_chats.prune(100.0);
        overlay.sc_body_heights(&painter, 1.5, 405.0);
        assert!(overlay.sc_bodies.is_empty());
    });
}

#[test]
fn paid_cards_fit_portrait_and_short_players_at_high_scale() {
    for size in [
        Vec2::new(240.0, 540.0),
        Vec2::new(640.0, 64.0),
        Vec2::new(96.0, 48.0),
        Vec2::new(72.0, 35.0),
    ] {
        let area = Rect::from_min_size(Pos2::new(11.0, 23.0), size);
        let bounds = area.expand(0.01);
        for corner in [
            ScCorner::TopLeft,
            ScCorner::TopRight,
            ScCorner::BottomLeft,
            ScCorner::BottomRight,
        ] {
            for px in [0.5, 1.0] {
                let scale = fitted_sc_scale(area, 4.0, px);
                let heights = [108.0 * scale; 6];
                let layout = sc_layout(area, corner, scale, &heights, 1, 0.0, px);
                let card = layout.cards[0];
                assert!(bounds.contains_rect(card.close));
                assert!(bounds.contains_rect(card.rect.intersect(layout.view)));
                assert_eq!(
                    resolve_sc_click(&layout.cards, card.close.center(), layout.view),
                    ScClick::Close(0)
                );
                let track = layout.scrollbar.unwrap();
                let thumb = layout.thumb.unwrap();
                assert!(bounds.contains_rect(track) && track.expand(0.01).contains_rect(thumb));
                assert!(track.height() > thumb.height());
                let badge = sc_badge_rect(area, corner, scale, 650.0, 20.0, px);
                assert!(bounds.contains_rect(badge));
            }
        }
    }
    let wide = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
    assert_eq!(fitted_sc_scale(wide, 4.0, 1.0), 4.0);
}

#[test]
fn paid_message_layout_matches_the_legacy_corner_geometry() {
    let area = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(400.0, 300.0));
    let heights = [60.0, 50.0];
    let layout = sc_layout(area, ScCorner::TopRight, 1.0, &heights, 6, 0.0, 1.0);
    assert_eq!(layout.cards.len(), 2);
    // 270 wide, 10 margin, 12 top gap (legacy ScViewTop for top corners).
    assert!((layout.cards[0].rect.right() - 390.0).abs() < 1e-3);
    assert!((layout.cards[0].rect.left() - 120.0).abs() < 1e-3);
    assert!((layout.cards[0].rect.top() - 12.0).abs() < 1e-3);
    assert!((layout.cards[1].rect.top() - (12.0 + 60.0 + 4.0)).abs() < 1e-3);
    // 16 px close button inset 6 px from the card top-right corner.
    let close = layout.cards[0].close;
    assert!((close.width() - 16.0).abs() < 1e-3);
    assert!((close.right() - 384.0).abs() < 1e-3);
    assert!((close.top() - 18.0).abs() < 1e-3);
    // A click inside a card toggles the form; the close hotspot wins.
    assert_eq!(
        resolve_sc_click(&layout.cards, layout.cards[0].rect.center(), layout.view),
        ScClick::Toggle(0)
    );
    assert_eq!(
        resolve_sc_click(&layout.cards, close.center(), layout.view),
        ScClick::Close(0)
    );
    assert_eq!(
        resolve_sc_click(&layout.cards, Pos2::new(5.0, 250.0), layout.view),
        ScClick::None
    );
    assert_eq!(
        resolve_sc_click(&layout.cards, Pos2::new(900.0, 10.0), layout.view),
        ScClick::None
    );
    // Bottom corners stick to the lower edge and the content anchors bottom.
    let bottom = sc_layout(area, ScCorner::BottomLeft, 1.0, &heights, 6, 0.0, 1.0);
    // The legacy stack total includes a trailing gap, so the last card
    // bottom sits one gap above the view bottom.
    assert!((bottom.cards[1].rect.bottom() - 286.0).abs() < 1e-3);
    assert!((bottom.cards[0].rect.bottom() - (286.0 - 50.0 - 4.0)).abs() < 1e-3);
    assert!((bottom.cards[0].rect.left() - 10.0).abs() < 1e-3);
    assert!((bottom.view.bottom() - 290.0).abs() < 1e-3);
}

#[test]
fn paid_message_scroll_threshold_and_wheel_are_bounded() {
    let area = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(400.0, 300.0));
    // 10 cards of 40 + 4 gap = 440 content; threshold 3 => 132 view height.
    let heights: Vec<f32> = (0..10).map(|_| 40.0).collect();
    let layout = sc_layout(area, ScCorner::TopRight, 1.0, &heights, 3, 0.0, 1.0);
    assert!((layout.view.height() - 132.0).abs() < 1e-3);
    assert!(layout.max_scroll > 0.0);
    assert!(layout.scrollbar.is_some() && layout.thumb.is_some());
    // Positive wheel delta shows newer cards (scroll offset decreases), at
    // 0.6 px per notch, clamped to [0, max].
    // One legacy notch (raw delta 120) moves a card 72 points; the recorded
    // value is notches, so 1.0 must move 72 points and 10 notches hit the cap.
    assert!((sc_scroll_after(100.0, 1.0, 200.0) - 28.0).abs() < 1e-3);
    assert_eq!(sc_scroll_after(0.0, -1.0, 200.0), 72.0);
    assert_eq!(sc_scroll_after(100.0, 10.0, 200.0), 0.0);
    assert_eq!(sc_scroll_after(500.0, 0.0, 200.0), 200.0);
    assert_eq!(sc_scroll_after(f32::NAN, f32::NAN, 200.0), 0.0);
    // Two cards fit: no scrollbar and no scrolling.
    let short = sc_layout(area, ScCorner::TopRight, 1.0, &[40.0, 40.0], 6, 0.0, 1.0);
    assert!(short.scrollbar.is_none());
    assert_eq!(short.max_scroll, 0.0);
    // A scrolled layout moves the newest card up with the offset.
    let scrolled = sc_layout(area, ScCorner::TopRight, 1.0, &heights, 3, 20.0, 1.0);
    assert!((scrolled.cards[0].rect.top() - (12.0 - 20.0)).abs() < 1e-3);
    assert_eq!(scrolled.scroll, 20.0);
}

#[test]
fn paid_message_badge_is_content_sized_and_hugs_the_chosen_corner() {
    let area = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(400.0, 300.0));
    // The legacy badge is a content-sized pill: text + 20 px / 10 px padding.
    let badge = sc_badge_rect(area, ScCorner::BottomRight, 1.0, 100.0, 20.0, 1.0);
    assert!((badge.width() - 120.0).abs() < 1e-3);
    // Legacy drawn pill height: text + 13*scale padding (~57 px at 2x).
    assert!((badge.height() - 33.0).abs() < 1e-3);
    assert!((badge.right() - 390.0).abs() < 1e-3);
    assert!((badge.bottom() - 290.0).abs() < 1e-3);
    let top_left = sc_badge_rect(area, ScCorner::TopLeft, 1.0, 100.0, 20.0, 1.0);
    assert!((top_left.left() - 10.0).abs() < 1e-3);
    assert!((top_left.top() - 12.0).abs() < 1e-3);
    // 200 % scale doubles text and margins; the 12 px top offset is a fixed
    // physical pixel value, so it becomes 6 points at 200 % DPI.
    let scaled = sc_badge_rect(area, ScCorner::TopLeft, 2.0, 100.0, 20.0, 0.5);
    assert!((scaled.width() - 140.0).abs() < 1e-3);
    assert!((scaled.height() - 46.0).abs() < 1e-3);
    assert!((scaled.left() - 20.0).abs() < 1e-3);
    assert!((scaled.top() - 6.0).abs() < 1e-3);
}

#[test]
fn paid_message_reserved_band_and_progress_are_bounded() {
    assert_eq!(
        sc_reserved_band(ScMode::Off, ScCorner::TopRight, 2, 500.0, 10.0, 20.0),
        None
    );
    assert_eq!(
        sc_reserved_band(ScMode::Full, ScCorner::TopRight, 0, 500.0, 10.0, 20.0),
        None
    );
    let top = sc_reserved_band(ScMode::Full, ScCorner::TopRight, 2, 500.0, 10.0, 20.0).unwrap();
    assert_eq!(top.0, 0.0);
    assert!(top.1 <= 500.0);
    let bottom_band =
        sc_reserved_band(ScMode::Compact, ScCorner::BottomLeft, 2, 500.0, 10.0, 20.0).unwrap();
    assert_eq!(bottom_band.1, 500.0);
    assert!(bottom_band.0 >= 0.0);
    // A tall stack never reserves more than 60% of the picture.
    let huge = sc_reserved_band(ScMode::Full, ScCorner::TopRight, 100, 500.0, 10.0, 40.0).unwrap();
    assert!(huge.1 - huge.0 <= 300.0 + 10.0 + 1e-3);

    assert!((sc_progress_ratio(0.0, 10.0, 0.0) - 1.0).abs() < 1e-6);
    assert!((sc_progress_ratio(0.0, 10.0, 5.0) - 0.5).abs() < 1e-6);
    assert_eq!(sc_progress_ratio(0.0, 10.0, 20.0), 0.0);
    assert_eq!(sc_progress_ratio(10.0, 5.0, 6.0), 1.0);
    assert_eq!(sc_progress_ratio(f64::NAN, 5.0, 1.0), 1.0);
}

fn chat_message(text: &str) -> DanmakuMessage {
    DanmakuMessage {
        image_url: None,
        id: text.into(),
        user: "合成".into(),
        text: text.into(),
        color: 0xffffff,
        mode: danmaku::DanmakuMode::Scroll,
        font_size: 25,
        user_id: 0,
        user_level: 0,
        guard_level: 0,
        medal: None,
        image_width: 0,
        image_height: 0,
        image_large: false,
    }
}

#[test]
fn time_sequenced_scrolls_never_share_a_lane_while_visible() {
    // Regression: the path check must compare both messages at the same
    // instant. Sampling their entry positions made every later message look
    // clear of the one already flying on that lane (the user's "same lane
    // overlap" screenshot).
    let mut scheduler = LaneScheduler::new(1280.0, 720.0, 25.0, 8.0);
    let mut now = 0.0_f64;
    for index in 0..48 {
        let _ = scheduler.push_measured(
            chat_message(&format!("msg {index} 长时间文案用于占用轨道与验证")),
            420.0,
            now,
        );
        now += 0.26;
        scheduler.advance(now);
    }
    for sample in [0.5_f64, 2.0, 4.0, 6.5, 9.0] {
        let items: Vec<&danmaku::FlyingDanmaku> = scheduler
            .active()
            .iter()
            .filter(|item| item.start <= sample && item.visible(sample))
            .collect();
        for (index, left) in items.iter().enumerate() {
            for right in items.iter().skip(index + 1) {
                if left.lane != right.lane {
                    continue;
                }
                let (l0, l1) = (left.x(sample), left.x(sample) + left.width);
                let (r0, r1) = (right.x(sample), right.x(sample) + right.width);
                assert!(
                    l1 <= r0 + 0.5 || r1 <= l0 + 0.5,
                    "lane {} overlaps at t={sample}: {l0}..{l1} vs {r0}..{r1}",
                    left.lane
                );
            }
        }
    }
    // A resize keeps the lanes and must not create same-lane overlap.
    scheduler.refit(900.0, 540.0, now);
    for sample in [now, now + 0.5, now + 1.5] {
        let items: Vec<&danmaku::FlyingDanmaku> = scheduler
            .active()
            .iter()
            .filter(|item| item.visible(sample))
            .collect();
        let mut lanes = std::collections::BTreeMap::new();
        for item in items {
            if let Some(left) = lanes.insert(item.lane, item) {
                let right = item;
                let (l0, l1) = (left.x(sample), left.x(sample) + left.width);
                let (r0, r1) = (right.x(sample), right.x(sample) + right.width);
                assert!(
                    l1 <= r0 + 0.5 || r1 <= l0 + 0.5,
                    "lane {} overlaps after resize",
                    item.lane
                );
            }
        }
    }
}

#[test]
fn viewport_sync_makes_new_messages_enter_from_the_right_edge() {
    // The scheduler is constructed with the bootstrap size; a later viewport
    // sync (font-change path) must move the entry edge with the picture.
    let mut scheduler = LaneScheduler::new(640.0, 240.0, 25.0, 8.0);
    let early = scheduler
        .push_measured(chat_message("early"), 100.0, 0.0)
        .expect("placed");
    assert!((early.x(0.0) - 640.0).abs() < 1e-3);
    scheduler.set_viewport(1280.0, 576.0);
    assert_eq!(scheduler.viewport(), (1280.0, 576.0));
    let later = scheduler
        .push_measured(chat_message("later"), 100.0, 0.0)
        .expect("placed after sync");
    assert!(
        (later.x(0.0) - 1280.0).abs() < 1e-3,
        "new message must enter at the right edge, x={}",
        later.x(0.0)
    );
    assert!((later.speed - (1280.0 + 100.0) / 8.0).abs() < 1e-3);
}

#[test]
fn merged_growth_follows_the_legacy_heat_levels() {
    assert_eq!(merge_level(1), 0);
    assert_eq!(merge_level(2), 1);
    assert_eq!(merge_level(8), 3);
    assert_eq!(merge_level(32), 5);
    assert_eq!(merge_level(501), 5);
    assert!((merge_scale(1, 140) - 1.0).abs() < 1e-6);
    assert!((merge_scale(2, 140) - 1.08).abs() < 1e-6);
    assert!((merge_scale(8, 140) - 1.24).abs() < 1e-6);
    assert!((merge_scale(32, 140) - 1.4).abs() < 1e-6);
    assert!((merge_scale(32, 999) - 1.8).abs() < 1e-6);
}

#[test]
fn sc_track_click_and_fast_release_reach_the_expected_offset_at_double_dpi() {
    let (mut overlay, _, _) = chat_overlay(OverlaySettings {
        sc_clickable: false,
        ..Default::default()
    });
    overlay.sc_bar_track = Some(Rect::from_min_size(
        Pos2::new(50.0, 100.0),
        Vec2::new(8.0, 200.0),
    ));
    overlay.sc_bar_thumb = Some(Rect::from_min_size(
        Pos2::new(50.0, 100.0),
        Vec2::new(8.0, 60.0),
    ));
    overlay.sc_max_scroll = 240.0;
    {
        let mut input = overlay.interaction.lock().unwrap();
        input.enabled = true;
        input.bar_track = Some([100.0, 200.0, 116.0, 600.0]);
        input.bar_thumb = Some([100.0, 200.0, 116.0, 320.0]);
        assert!(!input.start_drag(80.0, 400.0));
        assert!(input.start_drag(108.0, 400.0));
        assert_eq!(input.bar_drag, Some((60.0, 400.0)));
        assert!(input.finish_drag(400.0));
    }
    overlay.drain_sc_interaction(2.0);
    assert_eq!(overlay.sc_scroll, 120.0);
    {
        let mut input = overlay.interaction.lock().unwrap();
        assert!(input.bar_drag.is_none() && input.bar_release.is_none());
        input.bar_thumb = Some([100.0, 340.0, 116.0, 460.0]);
        assert!(input.start_drag(108.0, 350.0));
        assert_eq!(input.bar_drag, Some((10.0, 350.0)));
        assert!(input.finish_drag(490.0));
    }
    overlay.drain_sc_interaction(2.0);
    assert_eq!(overlay.sc_scroll, 240.0);
}

#[test]
fn sc_input_is_discarded_on_hide_even_when_restored_before_the_next_paint() {
    for key in [OverlayHotkey::ToggleSuperChat, OverlayHotkey::ToggleOverlay] {
        let (mut overlay, _, keys) = chat_overlay(OverlaySettings::default());
        let ctx = egui::Context::default();
        let card = overlay
            .super_chats
            .push(0.0, &super_chat("paid", "viewer", "body", 3000, 60))
            .unwrap();
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(40.0));
        overlay
            .sc_cards
            .push((ScCardRect { rect, close: rect }, card.display_id));
        overlay.sc_area = rect;
        {
            let mut input = overlay.interaction.lock().unwrap();
            input.click = Some((10.0, 10.0));
            input.wheel = -1.0;
            input.bar_release = Some((8.0, 110.0));
        }
        keys.send(key).unwrap();
        keys.send(key).unwrap();
        overlay.apply_hotkeys(&ctx);
        let input = overlay.interaction.lock().unwrap();
        assert!(input.click.is_none() && input.bar_release.is_none());
        assert_eq!(input.wheel, 0.0);
        drop(input);
        overlay.drain_sc_interaction(1.0);
        assert_eq!(overlay.super_chats.len(), 1);
    }
}

#[test]
fn scrollbar_drag_maps_to_the_pixel_scroll_offset() {
    // Track 100..300, thumb 60 high, max scroll 240: drag to the middle.
    // travel = 200-60 = 140; y=170 is half way -> half of max_scroll.
    assert!((sc_bar_scroll_for(170.0, 0.0, 100.0, 200.0, 60.0, 240.0) - 120.0).abs() < 1e-3);
    assert_eq!(sc_bar_scroll_for(0.0, 0.0, 100.0, 200.0, 60.0, 240.0), 0.0);
    assert_eq!(
        sc_bar_scroll_for(9999.0, 0.0, 100.0, 200.0, 60.0, 240.0),
        240.0
    );
    // Grab offset keeps the thumb from jumping on mouse-down.
    // Grabbing 40 px below the thumb top keeps the thumb from jumping.
    assert!((sc_bar_scroll_for(180.0, 40.0, 100.0, 200.0, 60.0, 240.0) - 68.571_43).abs() < 1e-2);
    assert_eq!(sc_bar_scroll_for(120.0, 0.0, 100.0, 60.0, 60.0, 240.0), 0.0);
    assert_eq!(
        sc_bar_scroll_for(f32::NAN, 0.0, 100.0, 200.0, 60.0, 240.0),
        0.0
    );
}

#[test]
fn global_hotkey_actions_map_to_overlay_events() {
    use crate::hotkeys::HotkeyAction;
    assert_eq!(
        overlay_hotkey_for(HotkeyAction::ToggleDanmaku),
        OverlayHotkey::ToggleDanmaku
    );
    assert_eq!(
        overlay_hotkey_for(HotkeyAction::CycleSc),
        OverlayHotkey::CycleSuperChat
    );
    assert_eq!(
        overlay_hotkey_for(HotkeyAction::ToggleOverlay),
        OverlayHotkey::ToggleOverlay
    );
    assert_eq!(
        overlay_hotkey_for(HotkeyAction::AreaUp),
        OverlayHotkey::AreaLarger
    );
    assert_eq!(
        overlay_hotkey_for(HotkeyAction::SpeedDown),
        OverlayHotkey::SpeedSlower
    );
    assert_eq!(
        overlay_hotkey_for(HotkeyAction::DelayMore),
        OverlayHotkey::DelayMore
    );
    // Legacy steps stay sorted so the hotkeys walk them in order.
    assert!(DISPLAY_AREA_STEPS.windows(2).all(|pair| pair[0] > pair[1]));
    assert!(SPEED_STEPS.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn queued_hotkeys_from_both_ranges_require_the_current_player() {
    use crate::hotkeys::{FixedOverlayAction, HotkeyAction, HotkeyEvent};
    for action in HotkeyAction::ALL {
        let event = HotkeyEvent::Action(action);
        assert_eq!(active_overlay_hotkey(event, false), None);
        assert_eq!(
            active_overlay_hotkey(event, true),
            Some(overlay_hotkey_for(action))
        );
    }
    for action in FixedOverlayAction::ALL {
        let event = HotkeyEvent::Fixed(action);
        assert_eq!(active_overlay_hotkey(event, false), None);
        assert_eq!(
            active_overlay_hotkey(event, true),
            Some(fixed_overlay_hotkey_for(action))
        );
    }
}

#[test]
fn scheduler_uses_the_legacy_crossing_duration_and_track_height() {
    // Standard speed: every message crosses the picture in 8 s, so a long
    // message moves faster than a short one (legacy speed model).
    let mut scheduler = LaneScheduler::new(1000.0, 600.0, 20.0, 8.0);
    let short = scheduler
        .push_measured(chat_message("short"), 100.0, 0.0)
        .expect("short");
    let long = scheduler
        .push_measured(chat_message("a much longer message"), 400.0, 0.0)
        .expect("long");
    assert!((short.speed - (1000.0 + 100.0) / 8.0).abs() < 1e-3);
    assert!((long.speed - (1000.0 + 400.0) / 8.0).abs() < 1e-3);
    assert!(long.speed > short.speed);
    // Entry positions: scroll starts just off the right edge, reverse off
    // the left edge (legacy 4 px offset).
    assert!(short.x(0.0) >= 1000.0);
    let reverse = DanmakuMessage {
        mode: danmaku::DanmakuMode::Reverse,
        ..chat_message("reverse")
    };
    let placed = scheduler
        .push_measured(reverse, 100.0, 0.0)
        .expect("reverse");
    assert!(placed.x(0.0) <= 0.0);
    assert!(placed.x(1.0) > placed.x(0.0));
    // Track height is measured from the font box, not a bare 1.35 factor.
    assert!((danmaku::track_height_points(20.0, 100) - 33.0).abs() < 1e-3);
    assert!((danmaku::track_height_points(20.0, 150) - 49.5).abs() < 1e-3);
    assert!((danmaku::crossing_duration_secs(100) - 8.0).abs() < 1e-6);
    assert!((danmaku::crossing_duration_secs(200) - 4.0).abs() < 1e-6);
    assert!((danmaku::crossing_duration_secs(25) - 32.0).abs() < 1e-6);
}

#[test]
fn resize_preserves_flight_progress_and_track_instead_of_collapsing() {
    let mut scheduler = LaneScheduler::new(1240.0, 720.0, 20.0, 8.0);
    scheduler.set_fixed_layout(100, 100, 6);
    let mut placed = Vec::new();
    for index in 0..6 {
        placed.push(
            scheduler
                .push_measured(chat_message(&format!("keep-{index}")), 180.0, 0.0)
                .expect("six distinct lanes"),
        );
    }
    let lanes: Vec<usize> = placed.iter().map(|item| item.lane).collect();
    assert_eq!(lanes, vec![0, 1, 2, 3, 4, 5]);
    // Advance three seconds: each message has travelled 3/8 of its path.
    let now = 3.0;
    let progress_before: Vec<f32> = placed.iter().map(|item| item.progress(now)).collect();
    assert!((progress_before[0] - 3.0 / 8.0).abs() < 1e-3);
    scheduler.refit(1920.0, 1080.0, now);
    assert_eq!(scheduler.active().len(), 6, "resize must not drop danmaku");
    let after: Vec<&danmaku::FlyingDanmaku> = scheduler.active().iter().collect();
    let after_lanes: Vec<usize> = after.iter().map(|item| item.lane).collect();
    assert_eq!(after_lanes, vec![0, 1, 2, 3, 4, 5], "lanes must be kept");
    for (index, item) in after.iter().enumerate() {
        // Same completed fraction, but the speed belongs to the new width.
        assert!(
            (item.progress(now) - progress_before[index]).abs() < 0.02,
            "progress moved: {} vs {}",
            item.progress(now),
            progress_before[index]
        );
        assert!((item.viewport_width - 1920.0).abs() < 1e-3);
        assert!(
            (item.speed - (1920.0 + item.width) / 8.0).abs() < 1e-3,
            "speed not recomputed: {}",
            item.speed
        );
    }
    // No two messages on the same lane overlap after the resize.
    for (index, left) in after.iter().enumerate() {
        for right in after.iter().skip(index + 1) {
            if left.lane != right.lane {
                continue;
            }
            let (left_x, right_x) = (left.x(now), right.x(now));
            let (l0, l1) = (
                left_x.min(left_x + left.width),
                left_x.max(left_x + left.width),
            );
            let (r0, r1) = (
                right_x.min(right_x + right.width),
                right_x.max(right_x + right.width),
            );
            assert!(l1 <= r0 || r1 <= l0, "same-lane overlap after resize");
        }
    }
    assert_eq!(scheduler.active()[0].y, 0.0);
    // A shrink then restore keeps the layer bounded and the lanes unique.
    scheduler.refit(800.0, 450.0, now + 0.5);
    scheduler.refit(1240.0, 720.0, now + 1.0);
    let mut seen = std::collections::BTreeSet::new();
    for item in scheduler.active() {
        assert!(seen.insert(item.lane), "duplicate lane after resize");
        assert!(item.y + item.height <= 720.0 + 0.5);
    }
}

#[test]
fn fixed_zones_limits_and_four_second_lifetime_are_enforced() {
    // Font 20 => 33 pt tracks. A 100 % top zone keeps every row legal.
    let mut scheduler = LaneScheduler::new(500.0, 400.0, 20.0, 8.0);
    scheduler.set_fixed_layout(100, 100, 1);
    let top = DanmakuMessage {
        mode: danmaku::DanmakuMode::Top,
        ..chat_message("top")
    };
    let placed = scheduler
        .push_measured(top.clone(), 100.0, 0.0)
        .expect("first top");
    // Fixed rows live for the legacy 4 seconds.
    assert!(placed.visible(3.9));
    assert!(!placed.visible(4.0));
    assert!(scheduler.push_measured(top, 100.0, 0.0).is_none());

    let mut scheduler = LaneScheduler::new(500.0, 400.0, 20.0, 8.0);
    scheduler.set_fixed_layout(100, 100, 6);
    let bottom = DanmakuMessage {
        mode: danmaku::DanmakuMode::Bottom,
        ..chat_message("bottom")
    };
    for _ in 0..6 {
        assert!(scheduler.push_measured(bottom.clone(), 80.0, 0.0).is_some());
    }
    assert!(scheduler.push_measured(bottom, 80.0, 0.0).is_none());
    // Bottom rows hug the lower edge.
    let lowest = scheduler
        .active()
        .iter()
        .max_by(|a, b| a.y.total_cmp(&b.y))
        .expect("bottom rows");
    assert!((lowest.y + lowest.height - 400.0).abs() < 0.5);
}

#[test]
fn status_avoids_bottom_fixed_chat_at_each_scale_without_moving_chat() {
    use egui::epaint::Shape;
    let ctx = egui::Context::default();
    let paint = |overlay: &Overlay, canvas: Rect, dpi: f32| {
        let frame = ctx.run(egui::RawInput::default(), |ctx| {
            overlay.paint_status(&ctx.layer_painter(egui::LayerId::background()), canvas, dpi);
        });
        let hint = hint_text(&overlay.settings);
        [
            hint.as_str(),
            overlay.status.as_str(),
            overlay.feedback.as_str(),
        ]
        .map(|expected| {
            frame
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    Shape::Text(text) if text.galley.text() == expected => {
                        Some(Rect::from_min_size(text.pos, text.galley.size()))
                    }
                    _ => None,
                })
                .fold(Rect::NOTHING, Rect::union)
        })
    };
    let (mut overlay, _, _) = chat_overlay(OverlaySettings::default());
    overlay.options.scale_with_window = false;
    overlay.options.show_shortcut_hint = false;
    overlay.status = "斗鱼弹幕服务器已连接，等待新消息".into();
    let bottom = DanmakuMessage {
        mode: danmaku::DanmakuMode::Bottom,
        ..chat_message("😀★😀")
    };
    for (dpi, safe) in [(1.0, 0), (1.5, 0), (2.0, 0), (1.0, 20), (2.0, 20)] {
        let canvas = Rect::from_min_size(Pos2::new(13.0, 17.0), Vec2::new(320.0, 480.0) / dpi);
        overlay.options.behavior.bottom_safe_percent = safe;
        overlay.update_metrics(canvas, dpi, 0.0);
        overlay.status_at = Instant::now();
        let before = paint(&overlay, canvas, dpi)[1];
        let row = overlay
            .scheduler
            .push_measured(bottom.clone(), 90.0 / dpi, 0.0)
            .unwrap();
        let after = paint(&overlay, canvas, dpi)[1];
        assert!(before.is_positive() && after.is_positive());
        assert_eq!(before.left(), after.left());
        let fixed = Rect::from_min_size(
            canvas.min + Vec2::new(row.x(0.0), row.y),
            Vec2::new(row.width, row.height),
        );
        assert_eq!(before.intersect(fixed).is_positive(), safe == 0);
        assert!(
            !after.intersect(fixed).is_positive(),
            "dpi={dpi} safe={safe} hint={after:?} row={fixed:?}"
        );
        if safe == 0 {
            assert!(after.bottom() <= fixed.top() + 0.01);
            assert!(after.top() < before.top());
        } else {
            assert!(after.top() >= fixed.bottom());
            assert_eq!(after, before);
        }
        assert_eq!(overlay.scheduler.active()[0].y, row.y);
        overlay.scheduler.advance(danmaku::FIXED_LIFETIME_SECS);
        assert!(overlay.scheduler.active().is_empty());
        assert_eq!(paint(&overlay, canvas, dpi)[1], before);
    }

    // Preserve all three lines and their relative positions, including errors.
    overlay.options.show_shortcut_hint = true;
    overlay.options.behavior.bottom_safe_percent = 0;
    overlay.status = "弹幕连接中断，正在重试".into();
    overlay.feedback = "保存失败".into();
    overlay.status_at = Instant::now();
    overlay.feedback_at = Instant::now();
    let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 480.0));
    overlay.update_metrics(canvas, 1.0, 0.0);
    let before = paint(&overlay, canvas, 1.0);
    for _ in 0..3 {
        overlay
            .scheduler
            .push_measured(bottom.clone(), 120.0, 0.0)
            .unwrap();
    }
    let after = paint(&overlay, canvas, 1.0);
    let lift = before[0].top() - after[0].top();
    assert!(lift > 0.0);
    for (original, moved) in before.into_iter().zip(after) {
        assert!(moved.is_positive() && (original.top() - moved.top() - lift).abs() < 0.01);
        assert!(
            overlay
                .scheduler
                .active()
                .iter()
                .all(|row| moved.bottom() <= row.y + 0.01)
        );
    }
    overlay.status_at -= Duration::from_secs(6);
    overlay.feedback_at -= Duration::from_secs(3);
    let expired = paint(&overlay, canvas, 1.0);
    assert!(expired[0].is_positive() && !expired[1].is_positive() && !expired[2].is_positive());
}

#[test]
fn status_lift_respects_individual_line_widths_gaps_and_tiny_windows() {
    let mut scheduler = LaneScheduler::new(200.0, 200.0, 20.0, 8.0);
    let mut row = scheduler
        .push_measured(
            DanmakuMessage {
                mode: danmaku::DanmakuMode::Bottom,
                ..chat_message("bottom")
            },
            80.0,
            0.0,
        )
        .unwrap();
    row.y = 160.0;
    row.height = 20.0;
    let canvas = Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0));
    let narrow = Rect::from_min_size(Pos2::new(10.0, 169.0), Vec2::new(20.0, 10.0));
    let wide = Rect::from_min_size(Pos2::new(10.0, 128.0), Vec2::new(80.0, 17.0));
    assert_eq!(
        status_lift(canvas, &[narrow, wide], std::slice::from_ref(&row), None),
        0.0
    );
    let line = Rect::from_min_size(narrow.min, Vec2::new(80.0, 10.0));
    let mut upper = row.clone();
    upper.y = 105.0;
    // Leave the line in the first available gap even with unordered rows.
    assert_eq!(
        status_lift(canvas, &[line], &[upper.clone(), row.clone()], None),
        19.0
    );
    upper.y = 139.0;
    assert_eq!(
        status_lift(canvas, &[line], &[upper, row.clone()], None),
        40.0
    );
    let sc = Rect::from_min_size(Pos2::new(8.0, 126.0), Vec2::new(46.0, 60.0));
    assert_eq!(status_lift(canvas, &[line], &[], Some(sc)), 53.0);
    row.message.mode = danmaku::DanmakuMode::Scroll;
    assert_eq!(
        status_lift(canvas, &[line], std::slice::from_ref(&row), None),
        0.0
    );
    row.message.mode = danmaku::DanmakuMode::Bottom;
    row.viewport_width = 24.0;
    row.y = 0.0;
    let tiny = Rect::from_min_size(Pos2::ZERO, Vec2::new(24.0, 20.0));
    let error = Rect::from_min_size(Pos2::new(6.0, 4.0), Vec2::new(140.0, 10.0));
    assert_eq!(status_lift(tiny, &[error], &[row], None), 0.0);
}

#[test]
fn reserved_areas_become_lane_bands_in_points() {
    let areas = vec![
        PercentRect {
            x: 0,
            y: 0,
            width: 100,
            height: 8,
        },
        PercentRect {
            x: 0,
            y: 85,
            width: 100,
            height: 15,
        },
    ];
    let bands = reserved_bands_from_areas(&areas, 1000.0);
    assert_eq!(bands.len(), 2);
    assert!((bands[0].0 - 0.0).abs() < 1e-3 && (bands[0].1 - 80.0).abs() < 1e-3);
    assert!((bands[1].0 - 850.0).abs() < 1e-3 && (bands[1].1 - 1000.0).abs() < 1e-3);
    assert!(reserved_bands_from_areas(&areas, 0.0).is_empty());
    assert!(reserved_bands_from_areas(&areas, f32::NAN).is_empty());

    let mut scheduler = LaneScheduler::new(500.0, 200.0, 20.0, 8.0);
    scheduler.set_line_gap_percent(100);
    scheduler.set_reserved_bands(vec![(0.0, 33.0)]);
    let placed = scheduler
        .push_measured(chat_message("reserved"), 100.0, 0.0)
        .expect("lane below the reserved band");
    assert!(placed.y >= 33.0, "y={}", placed.y);
    scheduler.set_reserved_bands(vec![(0.0, 200.0)]);
    assert!(
        scheduler
            .push_measured(chat_message("blocked"), 100.0, 0.0)
            .is_none()
    );
    scheduler.set_reserved_bands(Vec::new());
    scheduler.set_line_gap_percent(200);
    assert!((scheduler.line_height() - 33.0 * 2.0).abs() < 1e-3);
}

#[test]
fn multi_row_messages_reserve_every_row_they_occupy() {
    let mut scheduler = LaneScheduler::new(500.0, 300.0, 20.0, 8.0);
    let rows = scheduler
        .push_measured_rows(chat_message("large emote"), 120.0, 2, 0.0)
        .expect("place multi-row");
    assert!((rows.height - 2.0 * 33.0).abs() < 1e-3);
    // A second message must not overlap the two rows it claimed.
    let next = scheduler
        .push_measured(chat_message("next"), 120.0, 0.0)
        .expect("place after multi-row");
    assert!(
        next.y >= rows.y + rows.height - 0.1 || next.y + next.height <= rows.y + 0.1,
        "rows overlap: {} vs {}",
        next.y,
        rows.y
    );
    // A fixed message wider than the picture is refused (legacy converts it
    // to a scrolling message before this point).
    let wide = DanmakuMessage {
        mode: danmaku::DanmakuMode::Top,
        ..chat_message("too wide")
    };
    assert!(scheduler.push_measured(wide, 9999.0, 0.0).is_none());
}

#[test]
fn super_chat_mode_visibility_count_lifetime_and_corners_are_bounded() {
    assert_eq!(effective_sc_mode(false, ScMode::Full), ScMode::Off);
    assert_eq!(effective_sc_mode(true, ScMode::Compact), ScMode::Compact);
    assert_eq!(sc_visible_count(ScMode::Off, 9, 6), 0);
    assert_eq!(sc_visible_count(ScMode::Badge, 9, 6), 1);
    assert_eq!(sc_visible_count(ScMode::Full, 9, 6), 6);
    assert_eq!(sc_visible_count(ScMode::Full, 9, 0), 9);
    assert_eq!(sc_visible_count(ScMode::Compact, 0, 6), 0);
    // The platform duration is used as-is at 100 % and scales in bounds.
    assert!((sc_card_lifetime(60, 100) - 60.0).abs() < 1e-6);
    assert!((sc_card_lifetime(4, 100) - 4.0).abs() < 1e-6);
    assert!((sc_card_lifetime(4, 50) - 2.0).abs() < 1e-6);
    assert!((sc_card_lifetime(4, 999) - 16.0).abs() < 1e-6);
    assert!((sc_card_lifetime(1, 20) - 0.5).abs() < 1e-6);
    // The visible window is a scroll threshold, not a drop cap.
    assert_eq!(sc_visible_count(ScMode::Full, 9, 6), 6);
    assert_eq!(sc_visible_count(ScMode::Full, 3, 6), 3);
    assert!(ScCorner::TopRight.left() == false);
    assert!(ScCorner::BottomLeft.left() && ScCorner::BottomLeft.bottom());
    assert!(ScCorner::TopLeft.left() && !ScCorner::TopLeft.bottom());
}

#[test]
fn scaled_super_chat_push_keeps_rich_fields_and_lifetime() {
    let mut stack = ScCardStack::new();
    let card = stack
        .push_with_scale(0.0, &super_chat("id", "用户", "内容", 3000, 8), 50)
        .expect("card");
    assert!((card.expires - 4.0).abs() < 1e-6);
    assert!(
        stack
            .push_with_scale(f64::NAN, &super_chat("x", "u", "t", 1, 1), 100)
            .is_none()
    );
}

#[test]
fn live_event_labels_match_the_legacy_wording_and_settings_gate_them() {
    let event = |kind, user: &str, text: &str, count| LiveEvent {
        source: Default::default(),
        id: String::new(),
        kind,
        user: user.into(),
        text: text.into(),
        count,
    };
    assert_eq!(
        live_event_label(&event(LiveEventKind::Gift, "甲", "礼物", 3)),
        "甲 赠送 礼物 ×3"
    );
    assert_eq!(
        live_event_label(&event(LiveEventKind::Enter, "甲", "进入直播间", 1)),
        "甲 进入直播间"
    );
    assert_eq!(
        live_event_label(&event(LiveEventKind::Follow, "甲", "", 1)),
        "甲 关注了主播"
    );
    assert_eq!(
        live_event_label(&event(LiveEventKind::Guard, "甲", "开通提督", 1)),
        "甲 开通提督"
    );
    assert_eq!(
        live_event_label(&event(LiveEventKind::Notice, "", "合成公告", 1)),
        "公告：合成公告"
    );
    assert_eq!(
        live_event_label(&event(LiveEventKind::Status, "", "看过 1234", 1)),
        "看过 1234"
    );
    let behavior = crate::core::DanmakuBehavior::default();
    // Legacy defaults: gift/guard/notice hint cards are off.
    assert!(!live_event_visible(
        &event(LiveEventKind::Gift, "甲", "礼物", 1),
        &behavior
    ));
    let gifts_on = crate::core::DanmakuBehavior {
        show_gifts: true,
        ..crate::core::DanmakuBehavior::default()
    };
    assert!(live_event_visible(
        &event(LiveEventKind::Gift, "甲", "礼物", 1),
        &gifts_on
    ));
    assert!(!live_event_visible(
        &event(LiveEventKind::Enter, "甲", "进入", 1),
        &behavior
    ));
    assert!(!live_event_visible(
        &event(LiveEventKind::Notice, "", "公告", 1),
        &behavior
    ));
    assert!(!live_event_visible(
        &event(LiveEventKind::Status, "", "看过 1", 1),
        &behavior
    ));
    let all = crate::core::DanmakuBehavior {
        show_gifts: true,
        show_enters: true,
        show_guards: true,
        show_notice: true,
        show_live_stats: true,
        ..crate::core::DanmakuBehavior::default()
    };
    for kind in [
        LiveEventKind::Gift,
        LiveEventKind::Enter,
        LiveEventKind::Guard,
        LiveEventKind::Notice,
        LiveEventKind::Status,
        LiveEventKind::Follow,
    ] {
        assert!(
            live_event_visible(&event(kind, "甲", "x", 1), &all),
            "{kind:?}"
        );
    }
}

#[test]
fn event_band_obeys_the_display_area_and_reloads_visibility() {
    let mut options = OverlaySettings {
        display_area_percent: 10,
        scale_with_window: false,
        ..Default::default()
    };
    options.behavior.show_live_stats = true;
    options.behavior.show_gifts = true;
    let (mut overlay, _, _) = chat_overlay(options.clone());
    let event = |kind, text: &str| LiveEvent {
        source: Default::default(),
        id: String::new(),
        kind,
        user: "viewer".into(),
        text: text.into(),
        count: 1,
    };
    overlay.admit_live_event(event(LiveEventKind::Gift, "flower"), 1.0);
    overlay.admit_live_event(event(LiveEventKind::Status, "看过 12"), 1.0);
    let rect = Rect::from_min_size(Pos2::new(15.0, 12.0), Vec2::new(640.0, 400.0));
    assert!(overlay.event_band_rect(rect).is_none());
    options.behavior.blocked_keywords = vec!["flower".into()];
    overlay.apply_options(options.clone());
    assert!(overlay.live_events.is_empty());
    assert!(overlay.event_band_rect(rect).unwrap().bottom() <= rect.top() + 40.0);
    options.behavior.show_live_stats = false;
    overlay.apply_options(options);
    assert!(overlay.live_status.is_empty());
    assert!(overlay.event_band_rect(rect).is_none());
}

#[test]
fn gift_rows_respect_uid_merge_delta_and_total_and_free_expired_slots() {
    let mut options = OverlaySettings::default();
    options.behavior.show_gifts = true;
    options.behavior.blocked_users = vec!["uid:42".into()];
    options.behavior.event_duration_secs = 4;
    options.behavior.event_max_visible = 2;
    let (_, events) = danmaku::bounded_channel(16);
    let (_, keys) = std::sync::mpsc::channel();
    let mut overlay = Overlay::new(
        &eframe::CreationContext::_new_kittest(egui::Context::default()),
        events,
        Cancellation::new(),
        Default::default(),
        options.clone(),
        true,
        keys,
        shared_options(options),
        None,
    );
    let gift = |command, uid, tx, count| {
        let json = serde_json::json!({"cmd":command, "data":{
            "uid":uid, "uname":"guest", "tid":tx, "giftName":"flower", "num":count
        }});
        let packet = danmaku::bili_packet(5, 0, json.to_string().as_bytes()).unwrap();
        let decoded = danmaku::decode_bili(&packet).unwrap();
        let [DanmakuEvent::Live(event)] = decoded.as_slice() else {
            panic!("expected gift")
        };
        event.clone()
    };
    overlay.admit_live_event(gift("SEND_GIFT", 42, 100, 1), 0.0);
    assert!(overlay.live_events.is_empty());
    overlay.admit_live_event(gift("SEND_GIFT", 1, 101, 1), 0.0);
    overlay.admit_live_event(gift("SEND_GIFT", 2, 102, 1), 1.0);
    overlay.admit_live_event(gift("SEND_GIFT", 1, 103, 1), 3.0);
    overlay.admit_live_event(gift("SEND_GIFT", 1, 103, 1), 3.1);
    assert_eq!(overlay.live_events[0].event.count, 2);
    overlay.admit_live_event(gift("COMBO_SEND", 1, 0, 3), 3.2);
    assert_eq!(overlay.live_events[0].event.count, 3);
    overlay.admit_live_event(gift("SEND_GIFT", 3, 104, 1), 6.0);
    let senders: Vec<_> = overlay
        .live_events
        .iter()
        .map(|row| row.event.source.user_id)
        .collect();
    assert_eq!(senders, vec![1, 3]);
}

#[test]
fn sc_header_and_body_tile_one_surface_at_fractional_dpi() {
    for dpi in [1., 1.25, 1.5, 1.75, 2.] {
        let rect = Rect::from_min_size(Pos2::new(1.33, 10.25), Vec2::new(222., 113.));
        let (top, bottom) = sc_surface_clips(rect, 50.5, dpi);
        assert_eq!(top.bottom(), bottom.top());
        assert_eq!(top.union(bottom), rect);
        assert!((top.bottom() * dpi - (top.bottom() * dpi).round()).abs() < 0.001);
    }
}
