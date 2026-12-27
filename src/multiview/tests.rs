use super::*;
use crate::core::Platform;
use crate::sessions::SessionRoomState;

fn synthetic(id: &str) -> SessionSnapshot {
    let now = jiff::Timestamp::now();
    SessionSnapshot {
        id: id.into(),
        target: Target::new(Platform::Bili, id).unwrap(),
        player: Player::Mpv,
        title: "synthetic-only".into(),
        player_pid: Some(211),
        phase: SessionPhase::Playing,
        error: None,
        potplayer_style_fell_back: false,
        started_at: now,
        updated_at: now,
        ended_at: None,
        room_state: SessionRoomState::Live,
        room_note: String::new(),
        room_observed_at: Some(now),
        relay: None,
    }
}

#[test]
fn combinations_skip_inactive_and_duplicate_rooms_and_never_persist_player_identity() {
    let mut detached = synthetic("1001");
    detached.phase = SessionPhase::Detached;
    let mut pending = synthetic("1002");
    pending.player_pid = None;
    let active = synthetic("1003");
    let mut clone = active.clone();
    clone.target.quality = Quality::Low;
    let mut pot = synthetic("1004");
    pot.player = Player::PotPlayer;
    let rows = vec![
        detached,
        pending,
        active,
        clone,
        pot,
        synthetic("1005"),
        synthetic("1006"),
        synthetic("1007"),
    ];
    assert!(Group::capture(&rows[..4], 2).is_err());
    let group = Group::capture(&rows, 4).unwrap();
    assert_eq!(group.rooms.len(), 4);
    assert_eq!(group.rooms[0].room, "bili:1003");
    assert_eq!(group.rooms[0].quality, Quality::Best);
    assert_eq!(group.rooms[1].player, Player::PotPlayer);
    assert_eq!(group.rooms[3].room, "bili:1006");
    let root = tempfile::tempdir().unwrap();
    assert_eq!(Group::load(root.path()).unwrap(), None);
    group.save(root.path()).unwrap();
    let round = Group::load(root.path()).unwrap().unwrap();
    assert_eq!(group, round);
    let text = fs::read_to_string(root.path().join(FILE)).unwrap();
    for private in [
        "synthetic-only",
        "pid",
        "title",
        "session",
        "path",
        "device",
    ] {
        assert!(!text.contains(private));
    }
}

#[test]
fn invalid_or_future_combinations_are_not_replaced() {
    let baseline = r#"{"version":1,"layout":2,"rooms":[{"room":"bili:1001","player":"mpv","quality":"best"},{"room":"huya:demo","player":"potplayer","quality":"low"}]}"#;
    let group: Group = serde_json::from_str(baseline).unwrap();
    group.validate().unwrap();
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join(FILE);
    for bad in [
        baseline.replace("huya:demo", "bili:1001"),
        baseline.replace("huya:demo", "file:///test"),
        baseline.replace("huya:demo", "huya:demo/../../"),
        baseline.replace("mpv", "other"),
        baseline.replace("best", "65535"),
        baseline.replace("layout\":2", "layout\":99"),
        baseline.replace("version\":1", "version\":2"),
        " ".repeat(8193),
    ] {
        fs::write(&file, &bad).unwrap();
        assert!(Group::load(root.path()).is_err());
        assert!(group.save(root.path()).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), bad);
    }
}

#[test]
fn layout_tiles_the_work_area_exactly_on_landscape_and_portrait_monitors() {
    for area in [[-1921, 32, 1921, 1041], [1771, -401, 1081, 1841]] {
        let [left, top, width, height] = area;
        for layout in [2_u8, 4] {
            let mut total = 0;
            for index in 0..usize::from(layout) {
                let [x, y, w, h] = cell(area, layout, index).unwrap();
                assert!(x >= left && y >= top && x + w <= left + width && y + h <= top + height);
                total += w * h;
                for previous in 0..index {
                    let [px, py, pw, ph] = cell(area, layout, previous).unwrap();
                    assert!(px + pw <= x || py + ph <= y || x + w <= px || y + h <= py);
                }
            }
            assert_eq!(total, width * height);
            assert_eq!(cell(area, layout, layout as usize), None);
        }
    }
    assert_eq!(cell([0, 0, 100, 100], 4, 0), None);
    assert_eq!(cell([0, 0, 1024, 768], 3, 0), None);
}

#[test]
fn controls_require_recent_owned_playback_and_use_separate_bounded_messages() {
    let manager = SessionManager::new();
    let rows = [synthetic("1001"), synthetic("1002")];
    assert!(!available(&manager, &rows[0]));
    assert_eq!(send(&manager, &rows, Command::Close, None), 0);
    assert_eq!(send(&manager, &rows, Command::Quiet, Some("missing")), 0);
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("session");
    let now = jiff::Timestamp::now().as_second();
    for (state, age, expected) in [
        ("running", 0, Some(1)),
        ("paused", 0, Some(1)),
        ("buffering", 0, Some(1)),
        ("running", 7, None),
        ("detached", 0, None),
        ("retrying", 0, None),
        ("seeking", 0, None),
    ] {
        fs::write(
            root.path().join("session.metrics0"),
            format!("v3 {} 211 - - - - playing 1200 {state} 1\n", now - age),
        )
        .unwrap();
        assert_eq!(generation(&path, 211), expected);
        assert_eq!(generation(&path, 215), None);
        fs::write(
            root.path().join("session.metrics0"),
            format!("v3 {now} 211 - - - - waiting 1200 {state} 2\n"),
        )
        .unwrap();
        assert_eq!(generation(&path, 211), None);
    }
    for action in [
        Command::Quiet,
        Command::Economy,
        Command::Pause,
        Command::Resume,
        Command::Normal,
        Command::Close,
    ] {
        request(&path, 211, 1, action).unwrap();
        let (slot, name) = action.wire();
        let text = fs::read_to_string(root.path().join(format!("session.multi{slot}"))).unwrap();
        assert!(text.len() < 128 && text.ends_with('\n'));
        let parts: Vec<_> = text.split_whitespace().collect();
        assert_eq!(parts[0], "v1");
        assert_eq!(&parts[2..5], &["211", "1", name]);
        assert_eq!(parts[5].len(), 32);
    }
}
