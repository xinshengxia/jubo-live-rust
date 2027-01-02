//! Public Douyin live listings are a limited source of unverified accounts.
//! Never forward login cookies or infer a web room from an internal session ID.
use super::*;

fn fetch(url: Url, end: Instant) -> Result<Value> {
    ensure!(Instant::now() < end, "在播列表查询超时");
    let client = endpoint_client_with_deadline(&url, Some(end))?;
    let response = client
        .get(url)
        .header("Referer", "https://live.douyin.com/")
        .header("Accept", "application/json, text/plain, */*")
        .send()
        .map_err(|_| AdapterError::Transport)?;
    let root: Value = serde_json::from_str(&read_response(response)?)?;
    ensure!(
        int_field(&root, "status_code") == Some(0),
        "在播列表暂不可用"
    );
    Ok(root)
}

fn collect(root: &Value, term: &str, area: &str, rows: &mut Vec<LookupCandidate>) {
    let items = root["data"]
        .as_array()
        .or_else(|| root.pointer("/data/data").and_then(Value::as_array));
    let needle = term.trim().to_lowercase();
    if needle.is_empty() {
        return;
    }
    for item in items.into_iter().flatten().take(60) {
        if rows.len() >= 20 {
            break;
        }
        let data = item
            .get("room")
            .or_else(|| item.get("data"))
            .unwrap_or(&Value::Null);
        // The live directory also returns 0 for active listings. The room
        // page, checked on selection, is authoritative for live state.
        if !matches!(int_field(data, "status"), Some(0 | 2)) {
            continue;
        }
        let owner = &data["owner"];
        let name = clean_label(&str_field(owner, "nickname"));
        let handle = ["display_id", "unique_id"]
            .into_iter()
            .map(|key| str_field(owner, key))
            .find(|v| {
                !v.is_empty()
                    && v != "0"
                    && v.len() <= 64
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            });
        if name.trim().is_empty()
            || (!name.to_lowercase().contains(&needle)
                && !handle
                    .as_deref()
                    .is_some_and(|v| v.eq_ignore_ascii_case(&needle)))
        {
            continue;
        }
        let sec = str_field(owner, "sec_uid");
        let Some(room) =
            numeric(str_field(item, "web_rid")).or_else(|| numeric(str_field(owner, "web_rid")))
        else {
            continue;
        };
        if room == "0"
            || room.len() > 24
            || !valid_sec_uid(&sec)
            || rows
                .iter()
                .any(|old| old.room == room || old.sec_uid.as_ref() == Some(&sec))
        {
            continue;
        }
        let profile = format!("https://www.douyin.com/user/{sec}");
        rows.push(LookupCandidate {
            platform: Platform::Douyin,
            name: name.chars().take(128).collect(),
            room: room.clone(),
            sec_uid: Some(sec),
            title: clean_label(&str_field(data, "title"))
                .chars()
                .take(180)
                .collect(),
            account_handle: handle,
            profile_url: Some(profile),
            avatar_url: candidate_avatar(owner),
            category: area.to_owned(),
            live_status: (int_field(data, "status") == Some(2)).then(|| "live".into()),
            provider: "douyin_directory".into(),
            match_reasons: vec![format!("抖音在播列表 · {area}，昵称或账号匹配，房间待核验")],
            sources: vec![LookupSource {
                url: format!("https://live.douyin.com/{room}"),
                title: format!("抖音在播列表 · {area}"),
                retrieved_at: retrieval_timestamp(),
                supports: vec!["列表中的主播与房间线索".into()],
                ..Default::default()
            }],
            ..Default::default()
        });
    }
}

pub(crate) fn search_douyin_with_area(
    keyword: &str,
    area: &str,
    vault: &CookieVault,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<LookupCandidate>> {
    let term = keyword.trim();
    let term = term
        .strip_prefix("抖音号：")
        .or_else(|| term.strip_prefix("抖音号:"))
        .or_else(|| term.strip_prefix('@'))
        .unwrap_or(term)
        .trim();
    ensure!(
        !term.is_empty() && term.chars().count() <= 200,
        "请输入主播昵称或抖音号"
    );
    let direct = with_authenticated_session(Platform::Douyin, vault, || {
        search_page_with_cookie(Platform::Douyin, term, None, 1)
    });
    if direct.as_ref().is_ok_and(|rows| !rows.is_empty()) || cancelled() {
        return direct;
    }
    let end = Instant::now() + Duration::from_secs(5);
    let mut rows = Vec::new();
    let area = area.trim();
    if !area.is_empty() && area.chars().count() <= 64 {
        let url = endpoint(
            "https://live.douyin.com/webcast/web/partition/search/",
            &[("aid", "6383".into()), ("keyword", area.into())],
        )?;
        if let Ok(result) = fetch(url, end) {
            let mut sections = Vec::new();
            for entry in result
                .pointer("/data/SearchResult")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .take(20)
            {
                let section = &entry["partition"];
                let label = str_field(section, "title");
                let Some(id) = numeric(str_field(section, "id_str")) else {
                    continue;
                };
                let Some(kind @ 0..=99) = int_field(section, "type") else {
                    continue;
                };
                if !label.to_lowercase().contains(&area.to_lowercase())
                    || label.chars().count() > 64
                    || id.len() > 24
                {
                    continue;
                }
                sections.push((!label.eq_ignore_ascii_case(area), id, kind, label));
            }
            sections.sort();
            sections.dedup();
            for (_, id, kind, label) in sections.into_iter().take(3) {
                if cancelled() || Instant::now() >= end || rows.len() >= 20 {
                    break;
                }
                let mut list = Url::parse(
                    "https://webcast.amemv.com/webcast/web/partition/detail/room/v2/?aid=6383&app_name=douyin_web&live_id=1&device_platform=web&language=zh-CN&browser_language=zh-CN&browser_platform=Win32&browser_name=Chrome&browser_version=120.0.0.0&cookie_enabled=true&screen_width=1920&screen_height=1080&count=30&offset=0",
                )?;
                list.query_pairs_mut()
                    .append_pair("partition", &id)
                    .append_pair("partition_type", &kind.to_string());
                if let Ok(body) = fetch(list, end) {
                    collect(&body, term, &label, &mut rows)
                }
            }
        }
    }
    if rows.is_empty() && !cancelled() && Instant::now() < end {
        let url = Url::parse(
            "https://live.douyin.com/webcast/feed/?aid=6383&app_name=douyin_web&need_map=1&is_draw=1&inner_from_drawer=0&enter_source=web_homepage_hot_web_live_card&source_key=web_homepage_hot_web_live_card",
        )?;
        if let Ok(body) = fetch(url, end) {
            collect(&body, term, "推荐直播", &mut rows)
        }
    }
    if cancelled() {
        bail!("已取消查询")
    }
    if rows.is_empty() {
        return direct;
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn directory_requires_a_live_matching_owner_and_a_public_web_room() {
        let room = serde_json::json!({"id_str":"888","status":0,"owner":{"nickname":"Demo主播","sec_uid":"MS4wLjfixture","display_id":"sample_2","web_rid":"1234"}});
        let mut out = vec![];
        let feed = serde_json::json!({"data":[{"data":room.clone()}]});
        let area = serde_json::json!({"data":{"data":[{"room":room.clone()}]}});
        collect(&area, "游戏", "游戏", &mut out);
        assert!(out.is_empty());
        collect(&area, "demo", "游戏", &mut out);
        collect(&feed, "sample_2", "推荐直播", &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].room, "1234");
        assert_eq!(out[0].verified_at, 0);
        out.clear();
        collect(&feed, "sample_2", "推荐直播", &mut out);
        assert_eq!(out.len(), 1);
        let mut bad = feed.clone();
        bad["data"][0]["data"]["owner"]["web_rid"] = Value::Null;
        out.clear();
        collect(&bad, "demo", "推荐直播", &mut out);
        assert!(out.is_empty());
        bad["data"][0]["data"]["owner"]["web_rid"] = serde_json::json!("567");
        bad["data"][0]["data"]["status"] = serde_json::json!(4);
        collect(&bad, "demo", "推荐直播", &mut out);
        assert!(out.is_empty());
    }
}
