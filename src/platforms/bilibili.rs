use super::*;

pub(super) fn resolve_bili(
    target: &Target,
    cookie: Option<&str>,
    prefer_flv: bool,
    deferred: &[String],
    relay_only: bool,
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
                ("codec", if relay_only { "0" } else { "0,2" }.into()),
                ("qn", quality.to_string()),
                ("platform", "web".into()),
                ("ptype", "8".into()),
            ],
        )?,
        "https://live.bilibili.com/",
        cookie,
    )?;
    let result = ranked_bili_stream(
        &data,
        &title,
        Some(quality),
        prefer_flv,
        deferred,
        relay_only,
    );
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
    parse_bili_play_for_qn(root, title, None, true)
}

fn parse_bili_play_for_qn(
    root: &Value,
    title: &str,
    qn: Option<i64>,
    prefer_flv: bool,
) -> Result<ResolvedStream> {
    ranked_bili_stream(root, title, qn, prefer_flv, &[], false)
}

fn ranked_bili_stream(
    root: &Value,
    title: &str,
    qn: Option<i64>,
    prefer_flv: bool,
    deferred: &[String],
    relay_only: bool,
) -> Result<ResolvedStream> {
    if int_field(root, "code") != Some(0) {
        return Err(AdapterError::VerificationRequired.into());
    }
    let streams = root
        .pointer("/data/playurl_info/playurl/stream")
        .and_then(Value::as_array)
        .ok_or(AdapterError::InvalidResponse("B站没有返回直播流列表"))?;
    let mut codecs = Vec::new();
    for format in streams
        .iter()
        .flat_map(|item| item["format"].as_array().into_iter().flatten())
    {
        let order = match format["format_name"].as_str() {
            Some("flv") => 0,
            Some("fmp4") => 1,
            Some("ts") => 2,
            _ => continue,
        };
        for codec in format["codec"].as_array().into_iter().flatten() {
            if relay_only && order != 0 {
                continue;
            }
            let av1 = match codec["codec_name"].as_str() {
                None | Some("avc") => false,
                Some("av1")
                    if order == 1
                        && str_field(codec, "base_url")
                            .split('?')
                            .next()
                            .is_some_and(|path| path.ends_with(".m3u8")) =>
                {
                    true
                }
                _ => continue,
            };
            let quality = match (qn, int_field(codec, "current_qn")) {
                (Some(requested), Some(tier)) if tier > 0 && tier <= requested => (0, -tier),
                (Some(_), Some(tier)) if tier > 0 => (1, tier),
                _ => (2, 0),
            };
            // Direct players can use HLS at the requested quality. Preserve
            // the FLV relay path when enabled and keep CDN order for ties.
            let keep_flv = prefer_flv && qn.is_none_or(|requested| requested <= 250);
            codecs.push(((keep_flv && order != 0, quality, order, av1), codec));
        }
    }
    codecs.sort_by_key(|(rank, _)| *rank);
    for (_, codec) in codecs {
        let path = codec["base_url"].as_str().unwrap_or_default();
        if !path.starts_with('/')
            || path.len() == 1
            || path.starts_with("//")
            || path.starts_with("/?")
        {
            continue;
        }
        // Prefer a same-rendition alternative to a host that just failed.
        // If none exists, keep the original quality and allow a normal retry.
        for retry_deferred in [false, true] {
            if retry_deferred && deferred.is_empty() {
                break;
            }
            for route in codec["url_info"].as_array().into_iter().flatten() {
                let host = str_field(route, "host");
                let Ok(base) = validate_media_address_syntax(&host) else {
                    continue;
                };
                if base.path() != "/" || base.query().is_some() {
                    continue;
                }
                let recently_failed = base
                    .host_str()
                    .is_some_and(|name| deferred.iter().any(|h| h == name));
                if recently_failed != retry_deferred {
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
    Err(AdapterError::InvalidResponse("B站没有可用的播放地址，可能需要登录").into())
}

#[cfg(test)]
#[path = "player_parity.rs"]
mod player_parity;

#[test]
fn bili_retry_prefers_same_encoding_and_quality_without_reviving_a_stale_url() {
    let host = |name| serde_json::json!({"host":name,"extra":"?current=1"});
    let row = |qn: i32, path: &str, routes: Vec<Value>| serde_json::json!({"codec_name":"avc","current_qn":qn,"base_url":path,"url_info":routes});
    let root = serde_json::json!({"code":0,"data":{"playurl_info":{"playurl":{"stream":[{"format":[{
        "format_name":"flv","codec":[
            row(400, "/high.flv", vec![host("https://a.bilivideo.com"),host("https://b.bilivideo.com")]),
            row(250, "/low.flv", vec![host("https://c.bilivideo.com")])
        ]
    }]}]}}}});
    let select = |skip: &[String]| {
        ranked_bili_stream(&root, "fixture", Some(400), true, skip, false)
            .unwrap()
            .url
    };
    assert_eq!(select(&[]), "https://a.bilivideo.com/high.flv?current=1");
    assert_eq!(
        select(&["a.bilivideo.com".into()]),
        "https://b.bilivideo.com/high.flv?current=1"
    );
    assert_eq!(
        select(&["a.bilivideo.com".into(), "b.bilivideo.com".into()]),
        "https://a.bilivideo.com/high.flv?current=1"
    );
}

#[test]
fn bili_direct_players_rank_all_avc_formats_without_starving_the_flv_relay() {
    use crate::core::{PlaybackPreferences, Player};
    let codec = |name, path, current_qn| {
        serde_json::json!({
            "codec_name":name, "base_url":path, "current_qn":current_qn,
            "url_info":[{"host":"https://cdn.bilivideo.com", "extra":"?synthetic=1"}]
        })
    };
    let mut flv = vec![codec("avc", "/source.flv", 10000); 8];
    flv.extend(vec![codec("hevc", "/hevc.flv", 150); 2]);
    let mut reply = serde_json::json!({"code":0, "data":{"playurl_info":{"playurl":{"stream":[
        {"format":[{"format_name":"flv","codec":flv}]},
        {"format":[{"format_name":"fmp4","codec":[codec("avc","/low.m3u8",150)]}]}
    ]}}}});
    let target = Target::new(Platform::Bili, "123").unwrap();
    for relay_bili in [false, true] {
        let preferences = PlaybackPreferences {
            relay_bili,
            ..Default::default()
        };
        let stream = parse_bili_play_for_qn(&reply, "synthetic", Some(250), relay_bili).unwrap();
        let expected = if relay_bili {
            "/source.flv?"
        } else {
            "/low.m3u8?"
        };
        assert!(stream.url.contains(expected));
        assert_eq!(
            crate::playback::uses_relay(&target, &stream, &preferences),
            relay_bili
        );
        if !relay_bili {
            for player in [Player::Mpv, Player::PotPlayer] {
                let plan = crate::playback::plan_with_preferences(
                    player,
                    "synthetic.exe".into(),
                    &stream,
                    &preferences,
                )
                .unwrap();
                assert!(
                    plan.arguments
                        .iter()
                        .any(|arg| arg.to_str() == Some(stream.url.as_str()))
                );
            }
        }
    }
    let low = "/data/playurl_info/playurl/stream/1/format/0/codec/0/base_url";
    *reply.pointer_mut(low).unwrap() = serde_json::json!("/");
    let fallback = parse_bili_play_for_qn(&reply, "synthetic", Some(250), false).unwrap();
    assert!(fallback.url.contains("/source.flv?"));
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
    let play = |qn| {
        parse_bili_play_for_qn(&reply, "synthetic", qn, true)
            .unwrap()
            .url
    };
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
        parse_bili_play_for_qn(&fallback, "synthetic", Some(250), true)
            .unwrap()
            .url
            .contains("/low.flv?")
    );
    fallback["data"]["playurl_info"]["playurl"]["stream"][0]["format"][0]["codec"][1]["base_url"] =
        serde_json::json!("/");
    assert!(
        parse_bili_play_for_qn(&fallback, "synthetic", Some(10000), true)
            .unwrap()
            .url
            .contains("/high.flv?")
    );
}

#[test]
fn hd_guest_stream_uses_av1_without_sending_hls_to_the_relay() {
    let video = |name, path, tier| {
        serde_json::json!({
            "codec_name":name,"current_qn":tier,"base_url":path,
            "url_info":[{"host":"https://cdn.bilivideo.com"}]
        })
    };
    let root = serde_json::json!({"code":0,"data":{"playurl_info":{"playurl":{"stream":[{"format":[
        {"format_name":"flv","codec":[video("avc","/low.flv",250)]},
        {"format_name":"fmp4","codec":[video("av1","/hd.m3u8?fixture=1",400)]}
    ]}]}}}});
    for (tier, relay, suffix) in [
        (10000, false, "hd.m3u8?fixture=1"),
        (400, false, "hd.m3u8?fixture=1"),
        (250, false, "low.flv"),
        (10000, true, "low.flv"),
    ] {
        let stream = ranked_bili_stream(&root, "test", Some(tier), true, &[], relay).unwrap();
        assert!(stream.url.ends_with(suffix));
    }
}
