use super::*;

pub(super) fn resolve_bili(
    target: &Target,
    cookie: Option<&str>,
) -> Result<(ResolvedStream, StreamHints)> {
    let init = json_get_with_cookie(
        endpoint(
            "https://api.live.bilibili.com/room/v1/Room/room_init",
            &[("id", target.room.clone())],
        )?,
        "https://live.bilibili.com/",
        cookie,
    )?;
    ensure!(
        int_field(&init, "code") == Some(0),
        "B站房间不存在或房间接口受阻"
    );
    let state = int_field(&init["data"], "live_status");
    match state {
        Some(0) => return Err(AdapterError::Offline.into()),
        Some(1 | 2) => (),
        _ => return Err(AdapterError::InvalidResponse("B站未确认房间状态，未当成下播").into()),
    }
    let room = str_field(&init["data"], "room_id");
    ensure!(!room.is_empty(), "B站未返回标准房间号");
    let quality = match target.quality {
        Quality::Best => "10000",
        Quality::High => "400",
        Quality::Low => "250",
    };
    let anchor = clean_title(&str_field(&init["data"], "uname"));
    let room_title = clean_title(&str_field(&init["data"], "title"));
    let title = join_title(anchor.clone(), room_title.clone())
        .unwrap_or_else(|| format!("B站 · {}", target.room));
    let data = json_get_with_cookie(
        endpoint(
            "https://api.live.bilibili.com/xlive/web-room/v2/index/getRoomPlayInfo",
            &[
                ("room_id", room),
                ("protocol", "0,1".into()),
                ("format", "0,1,2".into()),
                ("codec", "0".into()),
                ("qn", quality.into()),
                ("platform", "web".into()),
                ("ptype", "8".into()),
            ],
        )?,
        "https://live.bilibili.com/",
        cookie,
    )?;
    let result = parse_bili_play(&data, &title);
    if state == Some(2) && int_field(&data, "code") == Some(0) && result.is_err() {
        return Err(AdapterError::ReplayUnavailable.into());
    }
    result.map(|stream| {
        (
            stream,
            StreamHints {
                anchor,
                room_title,
                bitrate_kbps: None,
            },
        )
    })
}

/// Parse the official Bilibili play-info response, preferring FLV/H.264.
pub fn parse_bili_play(root: &Value, title: &str) -> Result<ResolvedStream> {
    if int_field(root, "code") != Some(0) {
        return Err(AdapterError::VerificationRequired.into());
    }
    let streams = root
        .pointer("/data/playurl_info/playurl/stream")
        .and_then(Value::as_array)
        .ok_or(AdapterError::InvalidResponse("B站没有返回直播流列表"))?;
    for wanted in ["flv", "fmp4", "ts"] {
        for transport in streams {
            for format in transport["format"].as_array().into_iter().flatten() {
                if format["format_name"].as_str() != Some(wanted) {
                    continue;
                }
                for codec in format["codec"].as_array().into_iter().flatten() {
                    if codec["codec_name"]
                        .as_str()
                        .is_some_and(|name| name != "avc")
                    {
                        continue;
                    }
                    for route in codec["url_info"].as_array().into_iter().flatten() {
                        let url = format!(
                            "{}{}{}",
                            str_field(route, "host"),
                            str_field(codec, "base_url"),
                            str_field(route, "extra")
                        );
                        if let Ok(result) = stream(url, title.into(), "https://live.bilibili.com/")
                        {
                            return Ok(result);
                        }
                    }
                }
            }
        }
    }
    Err(AdapterError::InvalidResponse("B站没有可用的 H.264 播放地址，可能需要登录").into())
}
