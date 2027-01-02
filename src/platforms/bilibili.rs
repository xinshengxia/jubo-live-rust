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
                ("room_id", room.clone()),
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
    let mut result = rank_with_tier(
        &data,
        &title,
        Some(quality),
        prefer_flv,
        deferred,
        relay_only,
    );
    if !relay_only
        && state == Some(1)
        && quality >= 400
        && let Ok((_, Some(current))) = &result
        && *current > 0
        && *current < quality
        && let Ok(session) = cookie_for_request(
            &Url::parse("https://api.live.bilibili.com/xlive/web-room/v2/index/getRoomPlayInfo")?,
            cookie,
        )
        && !session
            .as_deref()
            .unwrap_or_default()
            .split(';')
            .any(|pair| pair.trim().starts_with("SESSDATA="))
        && let Some(better) = guest_upgrade(&data, &room, &title, *current, quality, deferred)
    {
        result = Ok((better, None));
    }
    if state == Some(2) && int_field(&data, "code") == Some(0) && result.is_err() {
        return Err(AdapterError::ReplayUnavailable.into());
    }
    result.map(|(stream, _)| {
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
    rank_with_tier(root, title, qn, prefer_flv, deferred, relay_only).map(|(stream, _)| stream)
}

fn rank_with_tier(
    root: &Value,
    title: &str,
    qn: Option<i64>,
    prefer_flv: bool,
    deferred: &[String],
    relay_only: bool,
) -> Result<(ResolvedStream, Option<i64>)> {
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
                    return Ok((result, int_field(codec, "current_qn")));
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

// Only a platform-advertised upgrade may replace an already playable rendition.
fn master_upgrades(body: &str, current: i64, requested: i64) -> Vec<(i64, bool, String)> {
    let mut lines = body.lines();
    if body.len() > 262144 || lines.next().map(str::trim) != Some("#EXTM3U") {
        return Vec::new();
    }
    let mut pending = None;
    let mut out = Vec::new();
    for line in lines.map(str::trim).filter(|s| !s.is_empty()) {
        if line.starts_with('#') {
            pending = line
                .strip_prefix("#EXT-X-STREAM-INF:")
                .filter(|s| s.len() <= 2048);
            continue;
        }
        let Some(attributes) = pending.take() else {
            continue;
        };
        let mut tiers = attributes
            .split(',')
            .filter_map(|s| s.strip_prefix("BILI-QN="));
        let Some(qn @ (400 | 10000)) = tiers.next().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        if tiers.next().is_some()
            || qn <= current
            || qn > requested
            || line.len() > 4096
            || line.contains(['\\', '#'])
            || line.contains(char::is_whitespace)
        {
            continue;
        }
        let Some((codecs, _)) = attributes
            .split_once("CODECS=\"")
            .and_then(|(_, v)| v.split_once('"'))
        else {
            continue;
        };
        let av1 = if codecs.contains("avc1") {
            false
        } else if codecs.contains("av01") {
            true
        } else {
            continue;
        };
        let Ok(url) = validate_media_address_syntax(line) else {
            continue;
        };
        let host = url.host_str().unwrap_or_default();
        if url.scheme() != "https"
            || url.port().is_some()
            || !url.path().ends_with(".m3u8")
            || ![".bilivideo.com", ".bilivideo.cn", ".bilivideo.net"]
                .iter()
                .any(|suffix| host.ends_with(suffix))
        {
            continue;
        }
        let mut ids = url.query_pairs().filter(|(key, _)| key == "qn");
        if ids
            .next()
            .is_some_and(|(_, v)| v.parse::<i64>().ok() != Some(qn))
            || ids.next().is_some()
        {
            continue;
        }
        out.push((qn, av1, line.to_owned()));
        if out.len() == 16 {
            break;
        }
    }
    out
}

fn guest_upgrade(
    data: &Value,
    room: &str,
    title: &str,
    current: i64,
    requested: i64,
    deferred: &[String],
) -> Option<ResolvedStream> {
    let streams = data
        .pointer("/data/playurl_info/playurl/stream")?
        .as_array()?;
    let mut names = Vec::new();
    for codec in streams
        .iter()
        .flat_map(|s| s["format"].as_array().into_iter().flatten())
        .flat_map(|f| f["codec"].as_array().into_iter().flatten())
    {
        let Some(kind @ ("avc" | "av1")) = codec["codec_name"].as_str() else {
            continue;
        };
        let Some(path) = codec["base_url"].as_str() else {
            continue;
        };
        let path = path.split('?').next().unwrap_or_default();
        let mut parts = path.rsplit('/');
        let Some(file) = parts.next() else { continue };
        let name = if file == "index.m3u8" {
            parts.next().unwrap_or_default()
        } else {
            file.split('.').next().unwrap_or_default()
        };
        if !name.is_empty()
            && name.len() <= 180
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            && !names.iter().any(|(_, n)| *n == name)
        {
            names.push((kind != "avc", name));
        }
    }
    names.sort_by_key(|(av1, _)| *av1);
    let end = Instant::now() + Duration::from_millis(2600);
    let mut choices = Vec::new();
    for (_, name) in names.into_iter().take(3) {
        if Instant::now() >= end {
            break;
        }
        let url=Url::parse(&format!("https://api.live.bilibili.com/xlive/play-gateway/master/url?cid={room}&mid=0&pt=web&p2p_type=1&net=0&free_type=0&build=0&feature=0&qn={requested}&drm_type=0,1,2,3&cam_id=0&stream_name={name}&try_look=1")).ok()?;
        let Ok(client) = endpoint_client_with_deadline(&url, Some(end)) else {
            break;
        };
        let Ok(res) = client
            .get(url)
            .header("Referer", "https://live.bilibili.com/")
            .send()
        else {
            continue;
        };
        if !res.status().is_success() {
            continue;
        }
        let mut text = String::new();
        if res.take(262145).read_to_string(&mut text).is_err() {
            continue;
        }
        choices.extend(master_upgrades(&text, current, requested));
        if choices.iter().any(|(qn, av1, _)| *qn == requested && !av1) {
            break;
        }
    }
    choices.sort_by_key(|(qn, av1, url)| {
        let failed = Url::parse(url)
            .ok()
            .is_some_and(|u| deferred.iter().any(|h| u.host_str() == Some(h.as_str())));
        (-qn, *av1, failed)
    });
    choices
        .into_iter()
        .take(4)
        .find_map(|(_, _, url)| stream(url, title.into(), "https://live.bilibili.com/").ok())
}

#[test]
fn guest_master_only_upgrades_safe_matching_renditions() {
    let master = "#EXTM3U\n#EXT-X-STREAM-INF:CODECS=\"mp4a.40.2,avc1.640032\",BILI-QN=10000\nhttps://cdn.bilivideo.com/a.m3u8?qn=10000\n";
    assert_eq!(master_upgrades(master, 400, 10000).len(), 1);
    assert!(master_upgrades(master, 250, 400).is_empty());
    for bad in [
        master.replace("qn=10000", "qn=250"),
        master.replace(".com/", ".com.example/"),
        master.replace("https://", "http://"),
        master.replace("10000", "400"),
        master.replace("avc1", "junk"),
    ] {
        assert!(master_upgrades(&bad, 400, 10000).is_empty());
    }
}
