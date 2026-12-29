use live_hub_rust::core::{Store, Target, transfer::Options};
use serde_json::{Value, json};
use std::fs;
const FIXTURE: &str = include_str!("fixtures/transfer-v1.json");
fn fresh() -> (tempfile::TempDir, Store) {
    let d = tempfile::tempdir().unwrap();
    let s = Store::open(d.path().join("data")).unwrap();
    (d, s)
}
#[test]
fn portable_roundtrip_has_four_platforms_but_no_private_state() {
    let (_d, mut s) = fresh();
    let plan = s.preview_favorites(FIXTURE).unwrap();
    assert_eq!((plan.added, plan.profiles), (4, 4));
    assert!(s.favorites().is_empty());
    assert!(!s.root().join("state.json").exists());
    s.apply_favorites(plan, Options::preferences()).unwrap();
    let file = s.root().join("room-preferences.json");
    let mut data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    data["rooms"]["bili:81001"]["playback"]["audio_device"] =
        json!("wasapi/{00000000-0000-0000-0000-000000000000}");
    fs::write(&file, data.to_string()).unwrap();
    let text = s.export_transfer(Options::preferences()).unwrap();
    assert!(!text.contains("wasapi"));
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        serde_json::from_str::<Value>(FIXTURE).unwrap()
    );
    let plan = s.preview_favorites(&text).unwrap();
    assert_eq!((plan.added, plan.unchanged), (0, 4));
    s.apply_favorites(plan, Options::preferences()).unwrap();
    assert!(fs::read_to_string(file).unwrap().contains("wasapi"));
    let compact = s
        .export_transfer(Options {
            groups: true,
            ..Default::default()
        })
        .unwrap();
    assert!(
        compact.contains("starred") && !compact.contains("notify") && !compact.contains("player")
    );
}
#[test]
fn preview_rejects_changed_favorites_and_profiles_and_resumes_a_partial_transfer() {
    let (_d, mut s) = fresh();
    let plan = s.preview_favorites(FIXTURE).unwrap();
    let mut second = Store::open(s.root().into()).unwrap();
    second
        .add_favorite("本地".into(), Target::parse("bili:88008").unwrap())
        .unwrap();
    assert!(s.apply_favorites(plan, Options::preferences()).is_err());
    let plan = s.preview_favorites(FIXTURE).unwrap();
    s.apply_favorites(plan, Options::default()).unwrap();
    assert_eq!(s.favorites().len(), 5);
    assert!(!s.root().join("room-preferences.json").exists());
    let resume = s.preview_favorites(FIXTURE).unwrap();
    let stale = second.preview_favorites(FIXTURE).unwrap();
    s.apply_favorites(resume, Options::preferences()).unwrap();
    assert!(
        second
            .apply_favorites(stale, Options::preferences())
            .is_err()
    );
    assert!(
        s.export_transfer(Options::preferences())
            .unwrap()
            .contains("smooth")
    );
    assert_eq!(s.favorites().len(), 5);
}
#[test]
fn mixed_history_is_opt_in_and_legacy_uses_last_name() {
    let (_d, mut s) = fresh();
    let file=json!({"favorites":[{"name":"旧","room":"bili:123"},{"name":"新","room":"bili:123"},{"name":"","room":"bili:456"}],
        "history":[{"name":"历史","target":{"platform":"huya","room":"123","quality":"best"}}]}).to_string();
    let plan = s.preview_favorites(&file).unwrap();
    assert_eq!(
        (plan.added, plan.duplicate, plan.invalid, plan.histories),
        (1, 1, 1, 1)
    );
    s.apply_favorites(plan, Options::default()).unwrap();
    assert_eq!(s.favorites()[0].name, "新");
    assert!(s.history().is_empty());
    let plan = s.preview_favorites(&file).unwrap();
    s.apply_favorites(
        plan,
        Options {
            history: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(s.history().len(), 1);
    let only =
        json!({"history":[{"name":"历史","target":{"platform":"bili","room":"456"}}]}).to_string();
    assert!(
        s.apply_favorites(s.preview_favorites(&only).unwrap(), Options::default())
            .is_err()
    );
    let map = s
        .preview_favorites(r#"{"history":"bili:7","favorites":"douyu:7"}"#)
        .unwrap();
    assert_eq!(map.added, 2);
}
#[test]
fn unsupported_transfer_data_is_rejected_before_changes() {
    let (_d, s) = fresh();
    for fragment in [
        FIXTURE.replace("\"version\": 1", "\"version\": 2"),
        FIXTURE.replace("\"quality\": \"high\"", "\"device\": \"remote\""),
        FIXTURE.replace("\"smooth\"", "\"unknown\""),
        FIXTURE.replace("\"douyu:81001\":", "\"douyu:99000\":"),
    ] {
        assert!(s.preview_favorites(&fragment).is_err());
    }
    assert!(s.favorites().is_empty());
}
