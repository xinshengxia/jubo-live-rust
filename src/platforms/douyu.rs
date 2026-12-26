use super::*;

/// Numeric IDs go straight through. An alias must be matched by the official
/// room object, never by a recommended room elsewhere in the same response.
pub(crate) fn douyu_room_id(room: &str) -> Result<String> {
    douyu_room_id_with(room, || {
        public_json_get(
            Url::parse(&format!("https://www.douyu.com/betard/{room}"))?,
            "https://www.douyu.com/",
        )
    })
}

fn douyu_room_id_with(room: &str, fetch: impl FnOnce() -> Result<Value>) -> Result<String> {
    let target = Target::new(Platform::Douyu, room)?;
    ensure!(room == target.room, "斗鱼房间别名无效");
    if room.bytes().all(|b| b.is_ascii_digit()) {
        ensure!(room.bytes().any(|b| b != b'0'), "斗鱼房间号不能为零");
        return Ok(room.to_owned());
    }
    douyu_id_from_reply(&fetch()?)
}

fn douyu_id_from_reply(root: &Value) -> Result<String> {
    ensure!(
        root.get("error").is_none() || int_field(root, "error") == Some(0),
        "斗鱼房间接口未确认别名"
    );
    valid_room(&str_field(&root["room"], "room_id"))
        .filter(|id| id.bytes().any(|b| b != b'0'))
        .context("斗鱼未返回有效数字房间号")
}

pub(super) fn verified_douyu_room(input: &str, direct: bool, reply: &Value) -> Result<String> {
    let room = douyu_id_from_reply(reply)?;
    ensure!(
        input == room || (direct && !input.bytes().all(|b| b.is_ascii_digit())),
        "斗鱼返回了不同房间"
    );
    Ok(room)
}

#[test]
fn only_direct_douyu_aliases_may_resolve_to_a_different_room_text() {
    let response = serde_json::json!({"room":{"room_id":456}});
    assert_eq!(
        verified_douyu_room("fixture_1", true, &response).unwrap(),
        "456"
    );
    assert_eq!(verified_douyu_room("456", false, &response).unwrap(), "456");
    assert!(verified_douyu_room("fixture_1", false, &response).is_err());
    assert!(verified_douyu_room("123", true, &response).is_err());
    let blocked = serde_json::json!({"error":1, "room":{"room_id":456}});
    assert!(verified_douyu_room("fixture_1", true, &blocked).is_err());
}

fn douyu_alias_retry(target: &Target, reply: &Value) -> Option<Target> {
    if target.room.bytes().all(|b| b.is_ascii_digit())
        || crate::room_state::parse_douyu(reply).state != crate::room_state::RoomState::Live
    {
        return None;
    }
    Some(Target {
        room: douyu_id_from_reply(reply).ok()?,
        ..target.clone()
    })
}

#[test]
fn douyu_alias_requires_the_official_room_id_and_numeric_input_is_local() {
    let no_lookup = || -> Result<Value> { panic!("must not fetch") };
    assert_eq!(douyu_room_id_with("123", no_lookup).unwrap(), "123");
    for invalid in ["", "0", "000", "a/b", "foo?bar", " #"] {
        assert!(douyu_room_id_with(invalid, no_lookup).is_err());
    }
    let resolve = |reply: Value| douyu_room_id_with("alias-1", || Ok(reply));
    assert_eq!(
        resolve(serde_json::json!({"related":{"room_id":456},"room":{"room_id":123}})).unwrap(),
        "123"
    );
    for id in ["", "0", "000", "x", "12/3", "1234567890123456789012345"] {
        assert!(resolve(serde_json::json!({"room":{"room_id":id}})).is_err());
    }
    assert!(resolve(serde_json::json!({"related":{"room_id":456}})).is_err());
    assert!(resolve(serde_json::json!({"error":1,"room":{"room_id":"123"}})).is_err());
    let mut alias = Target::parse("douyu:alias-1").unwrap();
    alias.quality = Quality::Low;
    let live = serde_json::json!({"room":{"room_id":"123","show_status":1}});
    let retry = douyu_alias_retry(&alias, &live).unwrap();
    assert_eq!(retry.room, "123");
    assert_eq!(retry.quality, Quality::Low);
    assert!(douyu_alias_retry(&retry, &live).is_none());
    for state in [0, 2, 99] {
        let unavailable = serde_json::json!({"room":{"room_id":"123","show_status":state}});
        assert!(douyu_alias_retry(&alias, &unavailable).is_none());
    }
}

pub fn douyu_auth(
    room: &str,
    timestamp: u64,
    key: &str,
    random: &str,
    rounds: usize,
    special: bool,
) -> Result<String> {
    ensure!(
        rounds <= 1000 && key.len() <= 1024 && random.len() <= 1024,
        "斗鱼签名参数超出上限"
    );
    let mut chain = random.to_owned();
    for _ in 0..rounds {
        chain = format!("{:x}", md5::compute(format!("{chain}{key}")));
    }
    let suffix = if special {
        String::new()
    } else {
        format!("{room}{timestamp}")
    };
    Ok(format!(
        "{:x}",
        md5::compute(format!("{chain}{key}{suffix}"))
    ))
}

pub fn pick_douyu_rate(data: &Value, quality: &Quality) -> i64 {
    if matches!(quality, Quality::Best) {
        return 0;
    }
    let mut seen = HashSet::new();
    let mut rates: Vec<(i64, i64)> = data
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let rate = int_field(item, "rate")?;
            let bit = int_field(item, "bit")?;
            (rate > 0 && bit > 0 && u32::try_from(bit).is_ok() && seen.insert(rate))
                .then_some((bit, rate))
        })
        .collect();
    rates.sort_unstable();
    if rates.is_empty() {
        return 0;
    }
    rates[if matches!(quality, Quality::Low) {
        0
    } else {
        rates.len() / 2
    }]
    .1
}

pub(super) fn bitrate_for_rate(data: &Value, wanted: i64) -> Option<u32> {
    data.as_array()?.iter().find_map(|item| {
        let rate = int_field(item, "rate")?;
        let bit = u32::try_from(int_field(item, "bit")?).ok()?;
        (rate == wanted && bit > 0).then_some(bit)
    })
}

fn play_address(play: &Value) -> Option<String> {
    let host = play["rtmp_url"].as_str()?.trim().trim_end_matches('/');
    let path = play["rtmp_live"].as_str()?.trim().trim_start_matches('/');
    if host.is_empty() || path.is_empty() || path.starts_with('?') {
        return None;
    }
    Some(format!("{host}/{path}"))
}

fn valid_play_address(play: &Value) -> bool {
    play_address(play).is_some_and(|url| validate_media_address_syntax(&url).is_ok())
}

/// Only the validated numeric quality selection is reused. Signed links,
/// request parameters and player responses always belong to the new resolve.
#[derive(Clone)]
struct RateHint {
    room: String,
    quality: Quality,
    rate: i64,
    at: Instant,
}

static RATES: Mutex<Vec<RateHint>> = Mutex::new(Vec::new());

fn select_play(
    target: &Target,
    hints: &Mutex<Vec<RateHint>>,
    fetch: impl Fn(i64) -> Result<Value>,
) -> Result<(Value, Option<u32>)> {
    let same = |h: &RateHint| h.room == target.room && h.quality == target.quality;
    let saved = if target.quality == Quality::Best {
        None
    } else {
        let mut entries = hints.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|h| h.at.elapsed() < Duration::from_secs(60));
        entries.iter().find(|h| same(h)).map(|h| h.rate)
    };
    if let Some(rate) = saved {
        match fetch(rate) {
            Ok(play)
                if int_field(&play, "rate") == Some(rate)
                    && pick_douyu_rate(&play["multirates"], &target.quality) == rate
                    && valid_play_address(&play) =>
            {
                let kbps = bitrate_for_rate(&play["multirates"], rate);
                return Ok((play, kbps));
            }
            Err(error) => {
                hints
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|h| !same(h));
                return Err(error);
            }
            Ok(_) => hints
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|h| !same(h)),
        }
    }
    let original = fetch(0)?;
    let selected = pick_douyu_rate(&original["multirates"], &target.quality);
    let original_rate = int_field(&original, "rate")
        .filter(|r| *r >= 0)
        .unwrap_or(0);
    let original_kbps = bitrate_for_rate(&original["multirates"], original_rate);
    if selected == 0 || (original_rate == selected && valid_play_address(&original)) {
        return Ok((original, original_kbps));
    }
    // An empty second response must not discard a usable URL from this same
    // resolve. Explicit offline, replay and verification errors still propagate.
    let play = match fetch(selected) {
        Ok(play) => play,
        Err(error)
            if matches!(
                error.downcast_ref::<AdapterError>(),
                Some(AdapterError::Transport)
            ) && valid_play_address(&original) =>
        {
            return Ok((original, original_kbps));
        }
        Err(error) => return Err(error),
    };
    if !valid_play_address(&play) && valid_play_address(&original) {
        return Ok((original, original_kbps));
    }
    let actual = int_field(&play, "rate")
        .filter(|r| *r >= 0)
        .unwrap_or_else(|| {
            if play_address(&play) == play_address(&original) {
                original_rate
            } else {
                selected
            }
        });
    let kbps = bitrate_for_rate(&play["multirates"], actual)
        .or_else(|| bitrate_for_rate(&original["multirates"], actual));
    if int_field(&play, "rate") == Some(selected)
        && pick_douyu_rate(&play["multirates"], &target.quality) == selected
        && valid_play_address(&play)
    {
        let mut entries = hints.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|h| !same(h) && h.at.elapsed() < Duration::from_secs(60));
        if entries.len() >= 32 {
            entries.remove(0);
        }
        entries.push(RateHint {
            room: target.room.clone(),
            quality: target.quality,
            rate: selected,
            at: Instant::now(),
        });
    }
    Ok((play, kbps))
}

#[test]
fn duplicate_douyu_rates_do_not_shift_quality_or_repeat_a_matching_request() {
    let mut target = Target::parse("douyu:123").unwrap();
    target.quality = Quality::High;
    let original = serde_json::json!({
        "rate": 2, "rtmp_url":"https://media.example.test/", "rtmp_live":"selected.flv",
        "multirates":[{"rate":0,"bit":8000},{"rate":1,"bit":1000},{"rate":2,"bit":2000},
            {"rate":3,"bit":4000},{"rate":3,"bit":4000}]
    });
    let (play, bitrate) = select_play(&target, &Mutex::new(Vec::new()), |rate| {
        assert_eq!(rate, 0);
        Ok(original.clone())
    })
    .unwrap();
    assert_eq!(play, original);
    assert_eq!(bitrate, Some(2000));

    target.quality = Quality::Low;
    for failure in [
        AdapterError::Transport,
        AdapterError::VerificationRequired,
        AdapterError::RateLimited,
        AdapterError::Offline,
        AdapterError::ReplayUnavailable,
    ] {
        let result = select_play(&target, &Mutex::new(Vec::new()), |rate| match rate {
            0 => Ok(original.clone()),
            1 => Err(failure.clone().into()),
            _ => panic!("unexpected rate"),
        });
        if failure == AdapterError::Transport {
            assert_eq!(result.unwrap(), (original.clone(), Some(2000)));
        } else {
            assert_eq!(
                result.unwrap_err().downcast_ref::<AdapterError>(),
                Some(&failure)
            );
        }
    }
}

#[test]
fn douyu_bitrate_describes_the_returned_stream_and_empty_selection_falls_back() {
    let mut target = Target::parse("douyu:123").unwrap();
    target.quality = Quality::Low;
    let original = serde_json::json!({
        "rate": 0, "rtmp_url":"https://media.example.test/", "rtmp_live":"original.flv",
        "multirates":[{"rate":0,"bit":8000},{"rate":-1,"bit":5},{"rate":2,"bit":1200}]
    });
    assert_eq!(
        douyu_selected_bitrate(&original["multirates"], &Quality::Low),
        Some(1200)
    );
    let select = |second: Value| {
        select_play(&target, &Mutex::new(Vec::new()), |rate| match rate {
            0 => Ok(original.clone()),
            2 => Ok(second.clone()),
            _ => panic!("invalid rate"),
        })
        .unwrap()
    };
    let (play, kbps) = select(serde_json::json!({"rate":2,"rtmp_live":"   "}));
    assert_eq!(play, original);
    assert_eq!(kbps, Some(8000));
    let (play, kbps) = select(serde_json::json!({
        "rate":0, "rtmp_url":"https://media.example.test/", "rtmp_live":"/other.flv"
    }));
    assert_eq!(
        play_address(&play).as_deref(),
        Some("https://media.example.test/other.flv")
    );
    assert_eq!(kbps, Some(8000));
    let (_, kbps) = select(serde_json::json!({
        "rate":2, "rtmp_url":"https://media.example.test/", "rtmp_live":"selected.flv",
        "multirates":[{"rate":2,"bit":1650}]
    }));
    assert_eq!(kbps, Some(1650));
    let result = select_play(&target, &Mutex::new(Vec::new()), |rate| {
        if rate == 0 {
            Ok(original.clone())
        } else {
            Err(AdapterError::Offline.into())
        }
    });
    assert!(matches!(
        result.unwrap_err().downcast_ref::<AdapterError>(),
        Some(AdapterError::Offline)
    ));
}

#[test]
fn repeat_launch_rechecks_quality_and_refreshes_stale_or_expired_rate_hints() {
    let mut target = Target::parse("douyu:123").unwrap();
    target.quality = Quality::Low;
    let cache = Mutex::new(Vec::new());
    let calls = std::cell::RefCell::new(Vec::new());
    let try_rate = |rate: i64, selected: i64| {
        calls.borrow_mut().push(rate);
        Ok(
            serde_json::json!({"rate":rate, "multirates":[{"rate":selected,"bit":1200}],
           "rtmp_url":"https://media.example.test","rtmp_live":"sample.flv"}),
        )
    };
    for selected in [2, 2, 3] {
        let (play, kbps) = select_play(&target, &cache, |rate| try_rate(rate, selected)).unwrap();
        assert_eq!(int_field(&play, "rate"), Some(selected));
        assert_eq!(kbps, Some(1200));
    }
    assert_eq!(*calls.borrow(), [0, 2, 2, 2, 0, 3]);
    cache.lock().unwrap()[0].at = Instant::now() - Duration::from_secs(61);
    calls.borrow_mut().clear();
    select_play(&target, &cache, |rate| try_rate(rate, 3)).unwrap();
    assert_eq!(*calls.borrow(), [0, 3]);
    calls.borrow_mut().clear();
    let result = select_play(&target, &cache, |rate| {
        calls.borrow_mut().push(rate);
        Err(AdapterError::Offline.into())
    });
    assert!(result.is_err());
    assert_eq!(*calls.borrow(), [3]);
}

fn douyu_unavailable(state: crate::room_state::RoomState) -> AdapterError {
    use crate::room_state::RoomState;
    match state {
        RoomState::Replay => AdapterError::ReplayUnavailable,
        RoomState::Offline => AdapterError::Offline,
        RoomState::Live => AdapterError::InvalidResponse("斗鱼直播中，但当前线路未返回可用视频"),
        RoomState::Unknown => AdapterError::InvalidResponse("斗鱼取流不可用，房态待确认"),
    }
}

#[test]
fn douyu_unavailable_only_classifies_confirmed_room_states_as_terminal() {
    use crate::room_state::RoomState;
    assert!(matches!(
        douyu_unavailable(RoomState::Offline),
        AdapterError::Offline
    ));
    assert!(matches!(
        douyu_unavailable(RoomState::Replay),
        AdapterError::ReplayUnavailable
    ));
    for state in [RoomState::Live, RoomState::Unknown] {
        assert!(matches!(
            douyu_unavailable(state),
            AdapterError::InvalidResponse(_)
        ));
    }
}

pub(super) fn resolve_douyu(target: &Target) -> Result<(ResolvedStream, StreamHints)> {
    let did = "10000000000000000000000000001501"; // Synthetic anonymous protocol value, not a device identifier.
    let encryption = public_json_get(
        endpoint(
            "https://www.douyu.com/wgapi/livenc/liveweb/websec/getEncryption",
            &[("did", did.into())],
        )?,
        "https://www.douyu.com/",
    )?;
    ensure!(
        int_field(&encryption, "error") == Some(0),
        "斗鱼签名接口受阻"
    );
    let data = &encryption["data"];
    let timestamp = epoch_millis() / 1000;
    let key = str_field(data, "key");
    let random = str_field(data, "rand_str");
    let encrypted = str_field(data, "enc_data");
    ensure!(
        !key.is_empty() && !random.is_empty() && !encrypted.is_empty(),
        "斗鱼未返回完整签名参数"
    );
    let rounds = int_field(data, "enc_time")
        .filter(|rounds| *rounds >= 0)
        .ok_or_else(|| anyhow!("斗鱼签名轮数无效"))? as usize;
    let auth = douyu_auth(
        &target.room,
        timestamp,
        &key,
        &random,
        rounds,
        int_field(data, "is_special") == Some(1),
    )?;
    let url = Url::parse(&format!(
        "https://www.douyu.com/lapi/live/getH5PlayV1/{}",
        target.room
    ))?;
    // Only used on the failure path: one official read decides whether the room is
    // a looping recording instead of an offline room.
    let room_info = || {
        Url::parse(&format!("https://www.douyu.com/betard/{}", target.room))
            .ok()
            .and_then(|url| public_json_get(url, "https://www.douyu.com/").ok())
            .unwrap_or(Value::Null)
    };
    let fetch = |rate: i64| -> Result<Value> {
        let rate_text = rate.to_string();
        let timestamp_text = timestamp.to_string();
        let root = public_post_form_json(
            url.clone(),
            "https://www.douyu.com/",
            &[
                ("enc_data", encrypted.as_str()),
                ("tt", timestamp_text.as_str()),
                ("did", did),
                ("auth", auth.as_str()),
                ("cdn", ""),
                ("rate", rate_text.as_str()),
                ("hevc", "0"),
                ("fa", "0"),
                ("ive", "0"),
            ],
        )?;
        match int_field(&root, "error") {
            Some(0) => Ok(root["data"].clone()),
            Some(102) | Some(104) => {
                Err(douyu_unavailable(crate::room_state::parse_douyu(&room_info()).state).into())
            }
            _ => Err(AdapterError::InvalidResponse("斗鱼取流失败，可能需要登录或网页验证").into()),
        }
    };
    let (play, bitrate_kbps) = select_play(target, &RATES, fetch)?;
    let Some(address) = play_address(&play) else {
        // Reuse the status read only after an empty successful response. A
        // rejected request is never retried and numeric rooms cannot recurse.
        let info = room_info();
        if let Some(canonical) = douyu_alias_retry(target, &info) {
            return resolve_douyu(&canonical);
        }
        return Err(douyu_unavailable(crate::room_state::parse_douyu(&info).state).into());
    };
    let anchor = clean_title(&str_field(&play, "nickname"));
    let room_title = clean_title(&str_field(&play, "room_name"));
    let title = join_title(anchor.clone(), room_title.clone())
        .unwrap_or_else(|| format!("斗鱼 · {}", target.room));
    let stream = stream(address, title, "https://www.douyu.com/")?;
    Ok((
        stream,
        StreamHints {
            anchor,
            room_title,
            bitrate_kbps,
        },
    ))
}
