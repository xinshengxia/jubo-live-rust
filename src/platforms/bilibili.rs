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
        Quality::Best => 10000,
        Quality::High => 400,
        Quality::Low => 250,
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
                ("qn", quality.to_string()),
                ("platform", "web".into()),
                ("ptype", "8".into()),
            ],
        )?,
        "https://live.bilibili.com/",
        cookie,
    )?;
    let result = parse_bili_play_for_qn(&data, &title, Some(quality));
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
    parse_bili_play_for_qn(root, title, None)
}

fn parse_bili_play_for_qn(root: &Value, title: &str, qn: Option<i64>) -> Result<ResolvedStream> {
    if int_field(root, "code") != Some(0) {
        return Err(AdapterError::VerificationRequired.into());
    }
    let streams = root
        .pointer("/data/playurl_info/playurl/stream")
        .and_then(Value::as_array)
        .ok_or(AdapterError::InvalidResponse("B站没有返回直播流列表"))?;
    for wanted in ["flv", "fmp4", "ts"] {
        // Keep FLV first for relay compatibility. Within each format, try the
        // requested tier before an earlier downgraded entry or unknown tier.
        let mut codecs: Vec<_> = streams
            .iter()
            .flat_map(|item| item["format"].as_array().into_iter().flatten())
            .filter(|format| format["format_name"].as_str() == Some(wanted))
            .flat_map(|format| format["codec"].as_array().into_iter().flatten())
            .filter(|codec| {
                codec["codec_name"]
                    .as_str()
                    .is_none_or(|name| name == "avc")
            })
            .collect();
        if let Some(requested) = qn {
            // A lower tier is preferable to forcing a bandwidth-constrained
            // viewer onto source quality. Keep the CDN order within each tier.
            codecs.sort_by_key(|codec| match int_field(codec, "current_qn") {
                Some(tier) if tier > 0 && tier <= requested => (0, -tier),
                Some(tier) if tier > 0 => (1, tier),
                _ => (2, 0),
            });
        }
        for codec in codecs {
            let path = codec["base_url"].as_str().unwrap_or_default();
            if !path.starts_with('/')
                || path.len() == 1
                || path.starts_with("//")
                || path.starts_with("/?")
            {
                continue;
            }
            for route in codec["url_info"].as_array().into_iter().flatten() {
                let host = str_field(route, "host");
                let Ok(base) = validate_media_address_syntax(&host) else {
                    continue;
                };
                if base.path() != "/" || base.query().is_some() {
                    continue;
                }
                let url = format!(
                    "{}{path}{}",
                    host.trim_end_matches('/'),
                    str_field(route, "extra")
                );
                if let Ok(result) = stream(url, title.into(), "https://live.bilibili.com/") {
                    return Ok(result);
                }
            }
        }
    }
    Err(AdapterError::InvalidResponse("B站没有可用的 H.264 播放地址，可能需要登录").into())
}

#[test]
fn bili_skips_empty_media_paths_and_matches_quality_within_each_format() {
    let row = |path: &str, qn: i64| {
        serde_json::json!({
            "codec_name":"avc","current_qn":qn,"base_url":path,
            "url_info":[{"host":"https://cdn.bilivideo.com/","extra":"?synthetic=1"}]
        })
    };
    let reply = serde_json::json!({"code":0,"data":{"playurl_info":{"playurl":{"stream":[{"format":[
        {"format_name":"ts","codec":[row("/index.m3u8", 250)]},
        {"format_name":"flv","codec":[row("",10000),row("/",10000),row("/?wrong",10000),row("/high.flv",400)]},
        {"format_name":"flv","codec":[row("/full.flv",10000)]}
    ]}]}}}});
    let play = |qn| parse_bili_play_for_qn(&reply, "synthetic", qn).unwrap().url;
    assert_eq!(
        play(Some(10000)),
        "https://cdn.bilivideo.com/full.flv?synthetic=1"
    );
    assert_eq!(play(None), "https://cdn.bilivideo.com/high.flv?synthetic=1");
    assert_eq!(play(Some(250)), play(None));
    let mut fallback = reply.clone();
    let formats = &mut fallback["data"]["playurl_info"]["playurl"]["stream"][0]["format"];
    *formats = serde_json::json!([{"format_name":"flv","codec":[
        row("/unknown.flv",0),row("/full.flv",10000),row("/high.flv",400),row("/low.flv",150)
    ]}]);
    assert!(
        parse_bili_play_for_qn(&fallback, "synthetic", Some(250))
            .unwrap()
            .url
            .contains("/low.flv?")
    );
    fallback["data"]["playurl_info"]["playurl"]["stream"][0]["format"][0]["codec"][1]["base_url"] =
        serde_json::json!("/");
    assert!(
        parse_bili_play_for_qn(&fallback, "synthetic", Some(10000))
            .unwrap()
            .url
            .contains("/high.flv?")
    );
}
