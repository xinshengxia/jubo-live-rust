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

/// RSC Flight payloads embedded in a Douyin room/account page.
///
/// Douyin serves the same inline payload through more than one script name. The
/// legacy page uses self.__pace_f, while newer Next.js builds can emit
/// self.__next_f (and window-qualified variants); the danmaku page parser already
/// accepts both. Collecting only one marker made the alternate pages look like
/// "page format changed" and fail even though the room payload was present.
pub(crate) fn pace_payloads(page: &str) -> Vec<String> {
    const MARKERS: [&str; 4] = [
        "self.__pace_f.push([",
        "self.__next_f.push([",
        "window.__pace_f.push([",
        "window.__next_f.push([",
    ];
    let mut values = Vec::new();
    for marker in MARKERS {
        collect_pace_payloads(page, marker, &mut values);
    }
    values
}

fn collect_pace_payloads(page: &str, marker: &str, values: &mut Vec<String>) {
    let bytes = page.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let Some(found) = page[index..].find(marker) else {
            break;
        };
        index += found + marker.len();
        let mut cursor = index;
        while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
            cursor += 1;
        }
        let first_digit = cursor;
        while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
        if cursor == first_digit {
            continue;
        }
        while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b',') {
            continue;
        }
        cursor += 1;
        while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b'"') {
            continue;
        }
        let start = cursor;
        cursor += 1;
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
        if let Ok(payload) = serde_json::from_str::<String>(&page[start..end]) {
            values.push(payload);
        }
        index = end;
    }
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
