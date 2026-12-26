use super::*;

/// How many Huya lines are probed before giving up: the room page usually lists
/// several CDN entries (al/tx/hw/hs), and the preferred line is frequently the
/// broken one. Four covers every line one page normally exposes; the overall
/// deadline in resolve_huya still bounds the time spent on a fully broken page.
const HUYA_PROBE_CANDIDATES: usize = 4;
/// Upper bound for probing candidate lines in one resolve. A healthy preferred
/// line returns after the first probe; this cap only matters when several CDNs
/// are unreachable, so one relay reconnect cannot stall on dead lines forever.
const HUYA_PROBE_DEADLINE: Duration = Duration::from_secs(10);

// Remember only one verified host for this room. Never keep a signed link,
// skip validation or move a slower rendition ahead of a chosen quality.
static LAST_ROUTE: Mutex<Option<(String, Quality, String, Instant)>> = Mutex::new(None);

fn hostname(stream: &ResolvedStream) -> Option<String> {
    Url::parse(&stream.url).ok()?.host_str().map(str::to_owned)
}

fn prefer_verified(
    target: &Target,
    candidates: &mut [ResolvedStream],
    previous: Option<&(String, Quality, String, Instant)>,
) {
    if let Some((room, quality, host, at)) = previous
        && room == &target.room
        && quality == &target.quality
        && at.elapsed() < Duration::from_secs(90)
        && let Some(index) = candidates
            .iter()
            .take(HUYA_PROBE_CANDIDATES)
            .position(|line| hostname(line).as_deref() == Some(host))
    {
        candidates[..=index].rotate_right(1);
    }
}

#[test]
fn preferred_route_only_reorders_current_candidates_for_same_quality() {
    let target = Target::parse("huya:example").unwrap();
    let preferred = (
        "example".into(),
        Quality::Best,
        "b.example.test".into(),
        Instant::now(),
    );
    let mut lines = ["a", "b", "c"].map(|name| ResolvedStream {
        url: format!("https://{name}.example.test/live.flv"),
        headers: Default::default(),
        title: String::new(),
    });
    let original = lines.clone();
    let mut low = target.clone();
    low.quality = Quality::Low;
    prefer_verified(&low, &mut lines, Some(&preferred));
    assert_eq!(lines, original);
    prefer_verified(&target, &mut lines, Some(&preferred));
    assert_eq!(
        lines,
        [
            original[1].clone(),
            original[0].clone(),
            original[2].clone()
        ]
    );
}

pub(super) fn resolve_huya(target: &Target) -> Result<(ResolvedStream, StreamHints)> {
    let url = Url::parse(&format!("https://www.huya.com/{}", target.room))?;
    let page = get(url, "https://www.huya.com/", None)?;
    let (mut candidates, hints) = match parse_huya_candidates_with_hints(
        &page,
        &target.quality,
        epoch_millis(),
        12_345_678,
    ) {
        Ok(candidates) => candidates,
        Err(error) => {
            // A page that explicitly announces a replay is not "offline": report a
            // replay-unavailable stream so the session can wait for the live feed.
            if huya_page_replay(&page) {
                return Err(AdapterError::ReplayUnavailable.into());
            }
            return Err(error);
        }
    };
    // Probe the preferred lines in order and use the first one that answers a
    // validated media request. This mirrors the legacy launcher's candidate
    // probing: one broken CDN no longer makes the room unplayable, and every
    // rejected line leaves a redacted host and reason for diagnostics.
    prefer_verified(
        target,
        &mut candidates,
        LAST_ROUTE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref(),
    );
    let mut failures: Vec<String> = Vec::new();
    let mut chosen: Option<ResolvedStream> = None;
    let probe_deadline = Instant::now() + HUYA_PROBE_DEADLINE;
    for candidate in candidates.iter().take(HUYA_PROBE_CANDIDATES) {
        if Instant::now() >= probe_deadline {
            failures.push("探测时间预算已用完".into());
            break;
        }
        let budget = probe_deadline.saturating_duration_since(Instant::now());
        match crate::relay::probe_media_stream_with_timeout(candidate, budget) {
            Ok(()) => {
                if let Some(host) = hostname(candidate) {
                    *LAST_ROUTE.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((target.room.clone(), target.quality, host, Instant::now()));
                }
                chosen = Some(candidate.clone());
                break;
            }
            Err(error) => {
                let host = Url::parse(&candidate.url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_owned))
                    .unwrap_or_else(|| "未知线路".into());
                let reason = crate::relay::upstream_failure_label(&error);
                crate::diag::log(
                    "platforms",
                    crate::diag::Level::Warn,
                    &format!(
                        "huya candidate {host} did not answer ({reason}); trying the next line"
                    ),
                );
                failures.push(format!("{host} {reason}"));
            }
        }
    }
    let result = match chosen {
        Some(result) => result,
        None => {
            if huya_page_replay(&page) {
                return Err(AdapterError::ReplayUnavailable.into());
            }
            return Err(anyhow!(
                "虎牙候选线路均未响应（{}）；请稍后重试",
                failures.join("；")
            ));
        }
    };
    Ok((result, hints))
}
pub(super) fn extract_object(text: &str, start: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (index, &byte) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return text.get(start..=index);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

pub fn parse_huya_page(
    page: &str,
    quality: &Quality,
    timestamp_ms: u64,
    uid: u64,
) -> Result<ResolvedStream> {
    parse_huya_candidates(page, quality, timestamp_ms, uid)?
        .into_iter()
        .next()
        .ok_or_else(|| AdapterError::InvalidResponse("虎牙没有可用的 FLV 地址或签名参数").into())
}

/// Every signed FLV candidate from one Huya room page, preferred line first.
/// The live page lists the same stream on several CDNs (al/tx/hw/hs); the legacy
/// launcher probes them in order because a specific CDN can be broken while the
/// room is healthy, so playback probing happens in `resolve_huya` on this list.
pub fn parse_huya_candidates(
    page: &str,
    quality: &Quality,
    timestamp_ms: u64,
    uid: u64,
) -> Result<Vec<ResolvedStream>> {
    Ok(parse_huya_candidates_with_hints(page, quality, timestamp_ms, uid)?.0)
}

fn parse_huya_candidates_with_hints(
    page: &str,
    quality: &Quality,
    timestamp_ms: u64,
    uid: u64,
) -> Result<(Vec<ResolvedStream>, StreamHints)> {
    let config = page
        .find("hyPlayerConfig")
        .ok_or(AdapterError::InvalidResponse(
            "虎牙页面没有播放器配置；可能未开播或页面已变化",
        ))?;
    static STREAM: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"[{,]\s*(?:stream|"stream"|'stream')\s*:\s*\{"#)
            .expect("valid Huya configuration key")
    });
    let start = STREAM
        .find_at(page, config)
        .ok_or(AdapterError::InvalidResponse("虎牙页面没有流配置"))?
        .end()
        - 1;
    let root: Value = serde_json::from_str(
        extract_object(page, start).ok_or(AdapterError::InvalidResponse("虎牙流配置截断"))?,
    )?;
    let first = root["data"]
        .as_array()
        .and_then(|items| items.first())
        .ok_or_else(|| match huya_page_state(page) {
            crate::room_state::RoomState::Offline => AdapterError::Offline,
            crate::room_state::RoomState::Replay => AdapterError::ReplayUnavailable,
            _ => AdapterError::InvalidResponse("虎牙未返回流列表，房态待确认"),
        })?;
    let mut rates: Vec<u64> = first["vMultiStreamInfo"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| int_field(item, "iBitRate"))
        .filter_map(|rate| u64::try_from(rate).ok())
        .collect();
    // Zero is the source rendition. A positive maximum is only the best
    // transcode when source is listed separately.
    let has_source = rates.contains(&0);
    rates.retain(|rate| *rate > 0);
    rates.sort_unstable();
    rates.dedup();
    let bitrate = if rates.is_empty() || (has_source && *quality == Quality::Best) {
        0
    } else {
        match quality {
            Quality::Best => *rates.last().unwrap(),
            Quality::High => rates[rates.len() / 2],
            Quality::Low => rates[0],
        }
    };
    let mut entries: Vec<&Value> = first["gameStreamInfoList"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    // The legacy launcher observed that hs.flv.huya.com is the stable line while
    // al/tx lines can 302/403; keep that preference, then probe all candidates.
    entries.sort_by_key(|entry| !str_field(entry, "sFlvUrl").contains("hs."));
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    let mut last_error = None;
    let (anchor, room_title) = huya_title_parts_from_json(&first["gameLiveInfo"]);
    let title = join_title(anchor.clone(), room_title.clone()).unwrap_or_else(|| "虎牙直播".into());
    for entry in entries {
        match huya_signed_url(entry, bitrate, timestamp_ms, uid)
            .and_then(|url| stream(url, title.clone(), "https://www.huya.com/"))
        {
            Ok(candidate) => {
                // Duplicate lines must not exhaust the four probes before a
                // different CDN is tried.
                if seen.insert(candidate.url.clone()) {
                    candidates.push(candidate);
                }
            }
            // Keep the concrete rejection (for example an unlisted CDN family)
            // instead of hiding it behind a generic "no FLV address".
            Err(error) => last_error = Some(error),
        }
    }
    if candidates.is_empty() {
        return Err(last_error.unwrap_or_else(|| {
            AdapterError::InvalidResponse("虎牙没有可用的 FLV 地址或签名参数").into()
        }));
    }
    Ok((
        candidates,
        StreamHints {
            anchor,
            room_title,
            bitrate_kbps: None,
        },
    ))
}

#[test]
fn huya_preserves_source_and_deduplicates_identical_probe_routes() {
    let entry = |host: &str| {
        serde_json::json!({
            "sFlvUrl": format!("https://{host}.flv.huya.com/src"),
            "sStreamName":"synthetic", "sFlvUrlSuffix":"flv",
            "sFlvAntiCode":"wsTime=synthetic-time&fm=cHJlZml4X3N5bnRoZXRpYw%3D%3D"
        })
    };
    let config = serde_json::json!({"data":[{
        "gameStreamInfoList":[entry("hs"),entry("hs"),entry("hs"),entry("hs"),entry("tx")],
        "vMultiStreamInfo":[{"iBitRate":0},{"iBitRate":1000},{"iBitRate":2000},{"iBitRate":4000}]
    }]});
    let page = format!(r#"hyPlayerConfig = {{upstream: {{}}, "stream" : {config}}}"#);
    for (quality, ratio) in [
        (Quality::Best, "0"),
        (Quality::High, "2000"),
        (Quality::Low, "1000"),
    ] {
        let lines = parse_huya_candidates(&page, &quality, 1_700_000_000_000, 12_345_678).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(hostname(&lines[1]).as_deref(), Some("tx.flv.huya.com"));
        for line in lines {
            assert!(
                Url::parse(&line.url)
                    .unwrap()
                    .query_pairs()
                    .any(|(k, v)| k == "ratio" && v == ratio)
            );
        }
    }
}

pub fn huya_signed_url(entry: &Value, bitrate: u64, timestamp_ms: u64, uid: u64) -> Result<String> {
    let anti = str_field(entry, "sFlvAntiCode");
    let params: BTreeMap<String, String> = url::form_urlencoded::parse(anti.as_bytes())
        .into_owned()
        .collect();
    let ws_time = params.get("wsTime").ok_or_else(|| anyhow!("缺少 wsTime"))?;
    let fm = STANDARD.decode(params.get("fm").ok_or_else(|| anyhow!("缺少 fm"))?)?;
    let prefix = std::str::from_utf8(&fm)?
        .split('_')
        .next()
        .unwrap_or_default();
    ensure!(!prefix.is_empty(), "无效 fm 前缀");
    let ctype = params
        .get("ctype")
        .map(String::as_str)
        .unwrap_or("huya_live");
    let fs = params.get("fs").map(String::as_str).unwrap_or("");
    let stream_name = str_field(entry, "sStreamName");
    let extension = str_field(entry, "sFlvUrlSuffix");
    ensure!(
        !stream_name.is_empty() && !stream_name.contains(['/', '?', '#']) && extension == "flv",
        "无效虎牙流名称"
    );
    let rotated = ((uid << 8) | (uid >> 24)) & 0xffff_ffff;
    let sequence = uid
        .checked_add(timestamp_ms)
        .ok_or_else(|| anyhow!("签名时间溢出"))?;
    let hash = format!("{:x}", md5::compute(format!("{sequence}|{ctype}|100")));
    let secret = format!(
        "{:x}",
        md5::compute(format!("{prefix}_{rotated}_{stream_name}_{hash}_{ws_time}"))
    );
    let base = str_field(entry, "sFlvUrl");
    let mut url = validate_media_url(&format!(
        "{}/{stream_name}.{extension}",
        base.trim_end_matches('/')
    ))?;
    url.query_pairs_mut().extend_pairs([
        ("wsSecret", secret),
        ("wsTime", ws_time.clone()),
        ("ctype", ctype.into()),
        ("fs", fs.into()),
        ("seqid", sequence.to_string()),
        ("u", rotated.to_string()),
        ("sdk_sid", timestamp_ms.to_string()),
        ("ratio", bitrate.to_string()),
        ("t", "100".into()),
        ("ver", "1".into()),
        ("sv", "2401090219".into()),
        ("codec", "264".into()),
    ]);
    Ok(url.to_string())
}
