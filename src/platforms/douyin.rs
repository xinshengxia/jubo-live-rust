use super::*;

pub(super) fn resolve_douyin(
    target: &Target,
    cookie: Option<&str>,
) -> Result<(ResolvedStream, StreamHints)> {
    // Playback resolution goes through the same gated room-page read as direct
    // room verification (shell retry, request gate, cooldown, route failover),
    // but it always reads a fresh page: a cached page could carry a stale media
    // URL, and a fresh media address is the whole point of a new resolve.
    let page = douyin_playback_page_with(&HTTP_DOUYIN_PAGE_TRANSPORT, &target.room, cookie)?;
    parse_douyin_page_with_hints(&page, &target.quality)
}

/// Decode roomStore records without evaluating the page's inline scripts.
pub(crate) fn pace_payloads(page: &str) -> Vec<String> {
    limited_pace_payloads(page, usize::MAX)
}

/// Text pushes can contain several newline-delimited Flight records or only
/// part of one. Keep complete legacy pushes (which may omit the newline) and
/// rebuild split records within each queue. self and window alias one another.
pub(crate) fn limited_pace_payloads(page: &str, limit: usize) -> Vec<String> {
    if page.len() > MAX_BODY {
        return Vec::new();
    }
    static HEAD: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"\b(?:self|window)\.__(pace|next)_f\.push\(\[\s*([0-9]+)\s*,\s*""#)
            .expect("valid Flight push header")
    });
    let bytes = page.as_bytes();
    let mut values = Vec::new();
    let mut channels = [String::new(), String::new()];
    let mut index = 0;
    for _ in 0..limit {
        let Some(head) = HEAD.captures_at(page, index) else {
            break;
        };
        let start = head.get(0).unwrap().end() - 1;
        let mut cursor = start + 1;
        let mut escaped = false;
        let mut end = None;
        while cursor < bytes.len() {
            let byte = bytes[cursor];
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                end = Some(cursor + 1);
                break;
            }
            cursor += 1;
        }
        let Some(end) = end else {
            break;
        };
        index = end;
        let Ok(payload) = serde_json::from_str::<String>(&page[start..end]) else {
            continue;
        };
        if &head[2] == "1" {
            channels[usize::from(&head[1] == "next")].push_str(&payload);
        }
        if payload.contains("roomStore") {
            values.push(payload);
        }
    }
    let mut seen: HashSet<&str> = values.iter().map(|s| s.trim()).collect();
    let extra: Vec<_> = channels
        .iter()
        .flat_map(|text| text.lines())
        .map(str::trim)
        .filter(|line| line.contains("roomStore") && seen.insert(line))
        .take(limit.saturating_sub(values.len()))
        .map(str::to_owned)
        .collect();
    values.extend(extra);
    values
}

pub fn parse_douyin_page(page: &str, quality: &Quality) -> Result<ResolvedStream> {
    parse_douyin_page_with_hints(page, quality).map(|(stream, _)| stream)
}

/// Room page parser that also returns the anchor/room-title hints. The legacy
/// launcher labeled a Douyin window "主播 - 直播间标题"; the stream title stays the
/// room title so existing session/history text is unchanged.
pub fn parse_douyin_page_with_hints(
    page: &str,
    quality: &Quality,
) -> Result<(ResolvedStream, StreamHints)> {
    let mut missing_room = false;
    for payload in pace_payloads(page) {
        if !payload.contains("roomStore") {
            continue;
        }
        let json = payload
            .find(':')
            .filter(|index| payload[..*index].chars().all(|c| c.is_ascii_alphanumeric()))
            .map_or(payload.as_str(), |index| &payload[index + 1..]);
        let Ok(root) = serde_json::from_str::<Value>(json) else {
            continue;
        };
        let entries: Vec<&Value> = root
            .as_array()
            .map(|values| values.iter().collect())
            .unwrap_or_else(|| vec![&root]);
        for entry in entries {
            let room_info = entry.pointer("/state/roomStore/roomInfo");
            let Some(info) = room_info else {
                continue;
            };
            let Some(room) = info.get("room").filter(|value| value.is_object()) else {
                missing_room = true;
                continue;
            };
            match int_field(room, "status") {
                Some(2) => (),
                // 4 is the platform's explicit "not live" value.
                Some(4) => return Err(AdapterError::Offline.into()),
                // Missing or other values stay unknown: a page change must never
                // turn an actually-live room into "offline".
                _ => {
                    return Err(
                        AdapterError::InvalidResponse("抖音房间状态异常，未当成下播").into(),
                    );
                }
            }
            let order = match quality {
                Quality::Best => ["FULL_HD1", "HD1", "SD1", "SD2"],
                Quality::High => ["HD1", "SD1", "SD2", "FULL_HD1"],
                Quality::Low => ["SD1", "SD2", "HD1", "FULL_HD1"],
            };
            // The anchor object is called "owner" on most pages and "anchor" on
            // some variants; both carry the public nickname the old launcher used.
            let anchor = room
                .get("owner")
                .or_else(|| room.get("anchor"))
                .and_then(|owner| owner.get("nickname"))
                .and_then(Value::as_str)
                .and_then(clean_title);
            let room_title = clean_title(&str_field(room, "title"));
            // The legacy launcher's PotPlayer title is "<anchor> - <room title>";
            // mpv gets the two parts separately through StreamHints. Keep the
            // resolved media title in the same combined form so PotPlayer never
            // starts with the room title alone.
            let stream_title = join_title(anchor.clone(), room_title.clone())
                .or_else(|| room_title.clone())
                .or_else(|| clean_title(&str_field(room, "title")))
                .unwrap_or_default();
            // The platform has returned lower/mixed-case quality keys on some page
            // variants; match them case-insensitively while keeping the same
            // priority order, then hand the address to the normal media policy.
            let flv_addresses: Vec<(String, String)> = room
                .pointer("/stream_url/flv_pull_url")
                .and_then(Value::as_object)
                .map(|urls| {
                    urls.iter()
                        .filter_map(|(key, value)| {
                            value
                                .as_str()
                                .map(|address| (key.to_ascii_uppercase(), address.to_owned()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut last_error = None;
            for name in order {
                if let Some((_, address)) = flv_addresses.iter().find(|(key, _)| key == name) {
                    match stream(
                        address.clone(),
                        stream_title.clone(),
                        "https://live.douyin.com/",
                    ) {
                        Ok(stream) => {
                            return Ok((
                                stream,
                                StreamHints {
                                    anchor,
                                    room_title,
                                    bitrate_kbps: None,
                                },
                            ));
                        }
                        // Keep the concrete rejection (e.g. a CDN family outside the
                        // allowlist) instead of hiding it behind "no address": that
                        // message is what an operator needs to extend the allowlist.
                        Err(error) => last_error = Some(error),
                    }
                }
            }
            return Err(last_error.unwrap_or_else(|| {
                AdapterError::InvalidResponse("抖音直播中但未返回可用 FLV 地址").into()
            }));
        }
    }
    if missing_room {
        return Err(AdapterError::RateLimited.into());
    }
    if douyin_page_is_captcha(&page) {
        return Err(AdapterError::VerificationRequired.into());
    }
    Err(AdapterError::InvalidResponse("抖音页面格式变化或未返回房间信息").into())
}
