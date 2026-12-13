use super::*;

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
    let mut rates: Vec<(i64, i64)> = data
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let rate = int_field(item, "rate")?;
            let bit = int_field(item, "bit")?;
            (rate > 0 && bit > 0).then_some((bit, rate))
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
    let room_state = || -> crate::room_state::RoomState {
        Url::parse(&format!("https://www.douyu.com/betard/{}", target.room))
            .ok()
            .and_then(|url| public_json_get(url, "https://www.douyu.com/").ok())
            .map_or(crate::room_state::RoomState::Unknown, |root| {
                crate::room_state::parse_douyu(&root).state
            })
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
            Some(102) | Some(104) => Err(douyu_unavailable(room_state()).into()),
            _ => Err(AdapterError::InvalidResponse("斗鱼取流失败，可能需要登录或网页验证").into()),
        }
    };
    let mut play = fetch(0)?;
    // The rate-0 response carries the full multirates table: the selected rate is
    // used for the second request, while its nominal kbps becomes the bitrate hint
    // (Douyu FLV metadata has no videodatarate, exactly like the legacy launcher).
    let selected = pick_douyu_rate(&play["multirates"], &target.quality);
    let bitrate_kbps = douyu_selected_bitrate(&play["multirates"], &target.quality);
    if selected > 0 {
        play = fetch(selected)?;
    }
    let base = str_field(&play, "rtmp_url");
    let path = str_field(&play, "rtmp_live");
    if base.is_empty() || path.is_empty() {
        return Err(douyu_unavailable(room_state()).into());
    }
    let anchor = clean_title(&str_field(&play, "nickname"));
    let room_title = clean_title(&str_field(&play, "room_name"));
    let title = join_title(anchor.clone(), room_title.clone())
        .unwrap_or_else(|| format!("斗鱼 · {}", target.room));
    let stream = stream(
        format!("{}/{path}", base.trim_end_matches('/')),
        title,
        "https://www.douyu.com/",
    )?;
    Ok((
        stream,
        StreamHints {
            anchor,
            room_title,
            bitrate_kbps,
        },
    ))
}
