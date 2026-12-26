use super::*;

#[test]
fn empty_huya_stream_data_needs_an_explicit_offline_marker() {
    let page = r#"hyPlayerConfig = { stream: {"data":[]} }"#;
    for (marker, offline) in [
        ("", false),
        ("liveStatus-on", false),
        ("liveStatus-off", true),
    ] {
        let html = format!(r#"<div class="{marker}"></div>{page}"#);
        let error = parse_huya_candidates(&html, &Quality::Best, 0, 1).unwrap_err();
        assert_eq!(
            matches!(
                error.downcast_ref::<AdapterError>(),
                Some(AdapterError::Offline)
            ),
            offline
        );
    }
}

#[test]
fn huya_status_ignores_script_and_comment_templates() {
    use crate::room_state::RoomState;
    let placeholders = r#"<script>const tpl = '<div class="liveStatus-off">';</script>
        <!-- <span class='liveStatus-off'></span> --><span data-class='liveStatus-off'>"#;
    assert_eq!(huya_page_state(placeholders), RoomState::Unknown);
    assert_eq!(
        huya_page_state(&format!(
            "{placeholders}<span class='active liveStatus-replay'>"
        )),
        RoomState::Replay
    );
}

#[test]
fn bili_uid_binding_checks_canonical_room_alias_and_owner_identity() {
    assert_eq!(
        bili_account_room(&serde_json::json!({"code":0,"data":{"roomid":123}})).unwrap(),
        "123"
    );
    assert!(bili_account_room(&serde_json::json!({"code":0,"data":{"roomid":0}})).is_err());
    assert!(bili_account_room(&serde_json::json!({"code":-1,"data":{"roomid":123}})).is_err());
    let mut candidate = LookupCandidate {
        platform: Platform::Bili,
        room: "123".into(),
        account_id: Some("456".into()),
        ..Default::default()
    };
    let root = serde_json::json!({"code":0,"data":{"room_id":12345,"short_id":123,"uid":456}});
    assert_eq!(
        bili_room_identity(&candidate, &root).unwrap(),
        ("12345".into(), "456".into())
    );
    candidate.room = "12345".into();
    assert!(bili_room_identity(&candidate, &root).is_ok());
    candidate.account_id = Some("457".into());
    assert!(bili_room_identity(&candidate, &root).is_err());
    candidate.account_id = None;
    candidate.room = "124".into();
    assert!(bili_room_identity(&candidate, &root).is_err());
    candidate.room = "123".into();
    assert!(bili_room_identity(&candidate, &serde_json::json!({"code":-1})).is_err());
    assert!(
        bili_room_identity(
            &candidate,
            &serde_json::json!({"code":0,"data":{"room_id":123,"uid":0}})
        )
        .is_err()
    );
}

#[test]
fn external_resolver_arguments_only_carry_jar_path_and_ignore_ambient_configuration() {
    let target = Target::new(Platform::Bili, "12345").unwrap();
    let jar = std::path::Path::new("synthetic-private-jar.cookies");
    let command = ytdlp_command(
        std::path::Path::new("synthetic-yt-dlp.exe"),
        &target,
        Some(jar),
    );
    let args: Vec<_> = command
        .get_args()
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--cookies", "synthetic-private-jar.cookies"])
    );
    assert!(args.iter().any(|arg| arg == "--ignore-config"));
    assert!(args.iter().any(|arg| arg == "--no-cache-dir"));
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--add-header" || arg == "--cookies-from-browser")
    );
    assert_eq!(
        args.last().map(String::as_str),
        Some("https://live.bilibili.com/12345")
    );
    let _guard = SessionGuard::enter(Platform::Bili, Arc::new(BrokenCookies));
    assert!(resolver_cookie_file(Some("synthetic=must-not-fallback")).is_err());
}

#[test]
fn bili_ytdlp_uses_extractor_quality_names_for_every_tier() {
    let mut target = Target::new(Platform::Bili, "12345").unwrap();
    for (quality, prefix) in [
        (Quality::Best, "source"),
        (Quality::High, "blue_ray"),
        (Quality::Low, "ultra_high_res"),
    ] {
        target.quality = quality;
        let command = ytdlp_command(std::path::Path::new("synthetic-yt-dlp.exe"), &target, None);
        let selector = command
            .get_args()
            .skip_while(|arg| *arg != "-f")
            .nth(1)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(selector.starts_with(&format!("best[format_id^={prefix}][ext=flv][vcodec^=avc]/")));
    }
}

#[test]
fn douyin_web_rid_parser_accepts_plain_and_flight_escaped_payloads() {
    assert_eq!(
        extract_douyin_web_rid("{\"web_rid\":\"989125753255\"}").as_deref(),
        Some("989125753255")
    );
    assert_eq!(
        extract_douyin_web_rid("{\"\\\"web_rid\\\":\\\"6753235366\\\"}").as_deref(),
        Some("6753235366")
    );
    assert_eq!(extract_douyin_web_rid("{\"web_rid\":\"0\"}"), None);
    assert_eq!(extract_douyin_web_rid("no room here"), None);
}

#[test]
fn huya_alias_pages_expose_the_numeric_profile_room() {
    assert_eq!(
        extract_huya_profile_room("{\"profileRoom\":\"196645\"}").as_deref(),
        Some("196645")
    );
    assert_eq!(
        extract_huya_profile_room("window.__DATA__ = {\"profileRoom\":910323}").as_deref(),
        Some("910323")
    );
    assert_eq!(extract_huya_profile_room("{\"profileRoom\":0}"), None);
    assert_eq!(extract_huya_profile_room("{}"), None);
}

#[test]
fn avatar_room_validation_allows_huya_aliases_but_not_other_platform_aliases() {
    assert!(avatar_room_component(Platform::Huya, "clkimmy").is_ok());
    assert!(avatar_room_component(Platform::Bili, "7777").is_ok());
    assert!(avatar_room_component(Platform::Bili, "clkimmy").is_err());
    assert!(avatar_room_component(Platform::Douyin, "../../etc").is_err());
    assert!(avatar_room_component(Platform::Douyin, "989125753255").is_ok());
}

#[test]
fn media_allowlist_accepts_douyin_jomodns_redirect_targets() {
    let url = validate_media_url(
        "https://rt2016n.jomodns.com/pull-flv-q13.douyincdn.com/thirdgame/synthetic.flv?expire=1",
    )
    .expect("observed Douyin redirect CDN");
    assert_eq!(url.host_str(), Some("rt2016n.jomodns.com"));
    // Unknown-but-public CDNs are accepted; only a private answer is refused.
    assert!(
        validate_media_url_with_resolver("https://rt2016n.attacker.invalid/live.flv", &|_| {
            Some(vec!["8.8.8.8".parse().unwrap()])
        },)
        .is_ok()
    );
    let private =
        validate_media_url_detailed_with("https://rt2016n.attacker.invalid/live.flv", &|_| {
            Some(vec!["127.0.0.1".parse().unwrap()])
        })
        .expect_err("private answer");
    assert_eq!(private.rule, "media-host-not-public");
}

#[test]
fn media_allowlist_accepts_bili_smtcdns_redirect_targets() {
    let url = validate_media_url(
        "https://3edc55ba2a75e6efb8adc1bd58417fc8.v.smtcdns.net/d1--cn-gotcha04.bilivideo.com/live-bvc/synthetic.flv?expire=1",
    )
    .expect("observed Bili redirect CDN");
    assert_eq!(
        url.host_str(),
        Some("3edc55ba2a75e6efb8adc1bd58417fc8.v.smtcdns.net")
    );
    assert!(
        validate_media_url_with_resolver("https://smtcdns.net.attacker.invalid/live.flv", &|_| {
            Some(vec!["8.8.8.8".parse().unwrap()])
        },)
        .is_ok()
    );
    assert!(
        validate_media_url_detailed_with("https://smtcdns.net.attacker.invalid/live.flv", &|_| {
            Some(vec!["10.0.0.7".parse().unwrap()])
        },)
        .is_err()
    );
}

#[test]
fn public_requests_have_no_cookie_and_stay_on_the_endpoint_allowlist() {
    let ok = Url::parse("https://www.iesdouyin.com/web/api/v2/user/info/").unwrap();
    let request = public_request(&ok, "https://www.douyin.com/")
        .unwrap()
        .build()
        .unwrap();
    assert!(request.headers().get("cookie").is_none());
    assert!(request.headers().get("user-agent").is_some());
    let bad = Url::parse("https://example.com/").unwrap();
    assert!(public_request(&bad, "https://www.douyin.com/").is_err());
}

struct ExactHostCookies {
    host: &'static str,
    cookie: &'static str,
}
impl CookieSource for ExactHostCookies {
    fn header_for_url(&self, _platform: Platform, url: &str) -> Result<Option<String>> {
        Ok((Url::parse(url)?.host_str() == Some(self.host)).then(|| self.cookie.into()))
    }
}

#[test]
fn scoped_requests_resolve_each_destination_and_never_fall_back_to_a_raw_header() {
    let source = Arc::new(ExactHostCookies {
        host: "live.bilibili.com",
        cookie: "synthetic=live-only",
    });
    let _guard = SessionGuard::enter(Platform::Bili, source);
    let live = Url::parse("https://live.bilibili.com/123").unwrap();
    let api = Url::parse("https://api.live.bilibili.com/room/v1/Room/room_init").unwrap();
    assert_eq!(
        cookie_for_request(&live, None).unwrap().as_deref(),
        Some("synthetic=live-only")
    );
    assert_eq!(
        cookie_for_request(&api, Some("synthetic=must-not-cross-host")).unwrap(),
        None
    );
    assert_eq!(
        cookie_for_request(
            &Url::parse("https://cdn.bilivideo.com/live.flv").unwrap(),
            None
        )
        .unwrap(),
        None
    );
}

#[test]
fn session_guard_restores_nested_scope_and_does_not_cross_threads() {
    let url = Url::parse("https://api.bilibili.com/x/test").unwrap();
    let _outer = SessionGuard::enter(
        Platform::Bili,
        Arc::new(ExactHostCookies {
            host: "api.bilibili.com",
            cookie: "synthetic=outer",
        }),
    );
    {
        let _inner = SessionGuard::enter(
            Platform::Bili,
            Arc::new(ExactHostCookies {
                host: "api.bilibili.com",
                cookie: "synthetic=inner",
            }),
        );
        assert_eq!(
            cookie_for_request(&url, None).unwrap().as_deref(),
            Some("synthetic=inner")
        );
    }
    assert_eq!(
        cookie_for_request(&url, None).unwrap().as_deref(),
        Some("synthetic=outer")
    );
    assert_eq!(
        thread::spawn(move || cookie_for_request(&url, None).unwrap())
            .join()
            .unwrap(),
        None
    );
}

struct BrokenCookies;
impl CookieSource for BrokenCookies {
    fn header_for_url(&self, _platform: Platform, _url: &str) -> Result<Option<String>> {
        bail!("synthetic encrypted vault failure")
    }
}
#[test]
fn tun_fake_ip_answers_are_accepted_for_pinned_platform_hosts_only() {
    // Anonymous live-platform resolution behind a TUN proxy (Clash fake-IP
    // mode) must not be rejected as "no public address": the fixed host
    // allowlist and TLS hostname still bound the request. Private/loopback
    // answers stay rejected, as do real public answers.
    assert!(!is_public("198.18.1.53".parse().unwrap()));
    assert!(is_proxy_fake_ip("198.18.1.53".parse().unwrap()));
    assert!(is_proxy_fake_ip("198.19.255.254".parse().unwrap()));
    assert!(!is_proxy_fake_ip("8.8.8.8".parse().unwrap()));
    assert!(!is_proxy_fake_ip("127.0.0.1".parse().unwrap()));
    assert!(!is_proxy_fake_ip("10.0.0.1".parse().unwrap()));
    assert!(!is_proxy_fake_ip("2001:2::f5".parse().unwrap()));
    assert!(is_proxy_fake_ip("198.18.0.1".parse().unwrap()));
    assert!(!is_proxy_fake_ip("198.20.0.1".parse().unwrap()));
}

#[test]
fn vault_failure_is_reported_without_plaintext_or_anonymous_fallback() {
    let _guard = SessionGuard::enter(Platform::Bili, Arc::new(BrokenCookies));
    assert!(
        cookie_for_request(
            &Url::parse("https://api.bilibili.com/x/test").unwrap(),
            Some("synthetic=raw-fallback")
        )
        .is_err()
    );
    let settings = Settings {
        yt_dlp: Some("synthetic-not-an-executable".into()),
        ..Default::default()
    };
    let error = resolve(&Target::new(Platform::Bili, "123").unwrap(), &settings).unwrap_err();
    assert_eq!(error.to_string(), "synthetic encrypted vault failure");
}

#[test]
fn douyin_search_url_matches_the_official_web_request_shape() {
    let url = douyin_search_url("花小龙").expect("valid query");
    assert_eq!(url.host_str(), Some("www.douyin.com"));
    assert_eq!(url.path(), "/aweme/v1/web/discover/search/");
    let query: std::collections::BTreeMap<String, String> =
        url.query_pairs().into_owned().collect();
    assert_eq!(query.get("keyword").map(String::as_str), Some("花小龙"));
    assert_eq!(
        query.get("search_channel").map(String::as_str),
        Some("aweme_user_web")
    );
    assert_eq!(query.get("offset").map(String::as_str), Some("0"));
    assert_eq!(query.get("count").map(String::as_str), Some("10"));
    assert_eq!(query.get("browser_name").map(String::as_str), Some("Edge"));
    assert_eq!(query.get("platform").map(String::as_str), Some("PC"));
    assert!(
        query
            .get("pc_search_top_1_params")
            .is_some_and(|value| value.contains("enable_ai_search_top_1"))
    );
    assert!(query.get("cpu_core_num").is_some());
    assert!(query.get("device_memory").is_some());
}

#[test]
fn douyin_search_result_maps_profile_identity() {
    let root = serde_json::json!({
        "status_code": 0,
        "user_list": [{
            "user_info": {
                "uid": "1125513249165984",
                "short_id": "3842869016",
                "nickname": "花小龙",
                "signature": "synthetic signature",
                "sec_uid": "MS4wLjABAAAA_synthetic",
                "unique_id": "huaxiaolong"
            }
        }]
    });
    let rows = parse_douyin_search(&root).expect("parsed");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].platform, Platform::Douyin);
    assert_eq!(rows[0].name, "花小龙");
    assert_eq!(
        rows[0].profile_url.as_deref(),
        Some("https://www.douyin.com/user/MS4wLjABAAAA_synthetic")
    );
    assert_eq!(rows[0].account_id.as_deref(), Some("1125513249165984"));
    assert_eq!(rows[0].sec_uid.as_deref(), Some("MS4wLjABAAAA_synthetic"));
}

#[test]
fn media_allowlist_reports_the_rejected_rule_and_host_without_the_query() {
    for allowed in [
        "https://v26-web.douyinvod.com/abcdef/live.flv?expire=1",
        "https://p3-sign.douyinpic.com/tos-cn-i/synthetic~tplv.jpeg",
        "https://p3-sign.byteimg.com/tos-cn-i/synthetic~tplv.jpeg",
        "https://v5-dy-o.zjcdn.com/abcdef/live.flv",
        "https://al.flv.huya.com/src/synthetic.flv",
        "https://hw-tct.douyucdn.cn/live/synthetic.flv",
        "https://cn-gotcha.bilivideo.com/live-bvc/synthetic.flv",
        "https://d1--cn-gotcha.acgvideo.com/live-bvc/synthetic.flv",
    ] {
        assert!(validate_media_url(allowed).is_ok(), "rejected {allowed}");
    }
    // A new public CDN is accepted; an unknown host that resolves into the
    // private range is still refused, and the record never carries the query.
    assert!(
        validate_media_url_with_resolver(
            "https://media.attacker.invalid/live.flv?token=synthetic",
            &|_| Some(vec!["8.8.8.8".parse().unwrap()]),
        )
        .is_ok()
    );
    assert!(
        validate_media_url_with_resolver(
            "https://media.attacker.invalid/live.flv?token=synthetic",
            &|_| None,
        )
        .is_ok(),
        "unresolvable hosts stay a connection error, not a policy one"
    );
    let rejection = validate_media_url_detailed_with(
        "https://media.attacker.invalid/live.flv?token=synthetic",
        &|_| Some(vec!["192.168.1.9".parse().unwrap()]),
    )
    .expect_err("private DNS answer");
    assert_eq!(rejection.rule, "media-host-not-public");
    assert_eq!(rejection.host.as_deref(), Some("media.attacker.invalid"));
    assert!(
        !rejection.message.contains("synthetic"),
        "signed query leaked: {}",
        rejection.message
    );
    // No forced scheme upgrade: an http media target keeps its protocol.
    assert_eq!(
        validate_media_url("http://cdn.bilivideo.com/live.flv")
            .unwrap()
            .scheme(),
        "http"
    );
    let credentials =
        validate_media_url_detailed("https://user:password@v26-web.douyinvod.com/live.flv")
            .expect_err("embedded credentials");
    assert_eq!(credentials.rule, "media-credentials");
    assert_eq!(credentials.host.as_deref(), Some("v26-web.douyinvod.com"));
    let fragment = validate_media_url_detailed("https://v26-web.douyinvod.com/live.flv#synthetic")
        .expect_err("fragment");
    assert_eq!(fragment.rule, "media-fragment");
}

#[test]
fn huya_candidate_list_keeps_every_line_preferred_first() {
    let anti = "wsTime=synthetic-time&fm=cHJlZml4X3N5bnRoZXRpYw%3D%3D&ctype=huya_live&fs=";
    let entry = |host: &str, name: &str| {
        serde_json::json!({
            "sFlvUrl": host,
            "sStreamName": name,
            "sFlvUrlSuffix": "flv",
            "sFlvAntiCode": anti,
        })
    };
    let configuration = serde_json::json!({"data":[{
        "gameStreamInfoList":[
            entry("https://al.flv.huya.com/src", "synthetic-room"),
            entry("https://hs.flv.huya.com/src", "synthetic-room"),
            entry("https://tx.flv.huya.com/src", "synthetic-room"),
        ],
        "vMultiStreamInfo":[{"iBitRate":1000},{"iBitRate":2000}],
    }]});
    let page = format!("var hyPlayerConfig = {{stream:{configuration}, other:1}};");
    let candidates = parse_huya_candidates(&page, &Quality::Best, 1_700_000_000_000, 12_345_678)
        .expect("candidates");
    assert_eq!(candidates.len(), 3);
    assert_eq!(
        url::Url::parse(&candidates[0].url).unwrap().host_str(),
        Some("hs.flv.huya.com")
    );
    assert_eq!(
        url::Url::parse(&candidates[1].url).unwrap().host_str(),
        Some("al.flv.huya.com")
    );
    assert_eq!(
        url::Url::parse(&candidates[2].url).unwrap().host_str(),
        Some("tx.flv.huya.com")
    );
    // The single-page parser still returns the preferred candidate only.
    let preferred = parse_huya_page(&page, &Quality::Best, 1_700_000_000_000, 12_345_678)
        .expect("preferred candidate");
    assert_eq!(
        url::Url::parse(&preferred.url).unwrap().host_str(),
        Some("hs.flv.huya.com")
    );
    assert!(preferred.url.contains("ratio=2000"));
}

#[test]
fn douyin_flight_payloads_are_found_under_every_inline_script_marker() {
    let body = format!(
        "7:{}",
        serde_json::json!({"state":{"roomStore":{"roomInfo":{"room":{
            "status": 2,
            "title": "synthetic",
            "stream_url": {"flv_pull_url": {
                "FULL_HD1": "https://pull-flv-l1.douyincdn.com/synthetic.flv"
            }}
        }}}}})
    );
    for marker in [
        "self.__pace_f.push([1,",
        "self.__next_f.push([1,",
        "window.__pace_f.push([1,",
        "window.__next_f.push([1,",
    ] {
        let page = format!(
            "<script>{marker}{}]</script>",
            serde_json::to_string(&body).unwrap()
        );
        let parsed = parse_douyin_page(&page, &Quality::Best)
            .unwrap_or_else(|error| panic!("marker {marker}: {error}"));
        assert!(parsed.url.contains("douyincdn.com"), "marker {marker}");
    }
}

#[test]
fn douyin_flight_rows_survive_split_and_combined_pushes() {
    fn chunk(marker: &str, data: &str) -> String {
        let literal = serde_json::to_string(data).unwrap();
        format!("<script>{marker}.push([ 1 , {literal}])</script>")
    }
    let body = format!(
        "7:{}",
        serde_json::json!({"state":{"roomStore":{"roomInfo":{"room":{
            "status": 2, "title": "合成 \"A\"",
            "stream_url": {"flv_pull_url": {
                "HD1": "https://pull-flv-l1.douyincdn.com/synthetic.flv"
            }}
        }}}}})
    );
    let cut = body.find("roomStore").unwrap() + 4;
    let head = chunk("window.__next_f", &format!("6:{{}}\n{}", &body[..cut]));
    let tail = chunk("self.__next_f", &format!("{}\n8:{{}}\n", &body[cut..]));
    let other = chunk("self.__pace_f", "1:{}\n");
    let split = format!("{head}{other}{tail}sec_sdk_build");
    let packed = chunk("window.__pace_f", &format!("1:{{}}\n{body}\n2:{{}}\n"));
    for page in [&split, &packed] {
        assert_eq!(classify_douyin_page(page), DouyinPageClass::Room);
        let parsed = parse_douyin_page(page, &Quality::High).unwrap();
        assert!(parsed.url.ends_with("/synthetic.flv"));
        assert_eq!(parsed.title, "合成 \"A\"");
        assert_eq!(
            crate::room_state::parse_douyin_page(page).state,
            crate::room_state::RoomState::Live
        );
    }
    assert!(!douyin_page_has_room(
        &(head + &tail.replace("__next_f", "__pace_f"))
    ));
    assert!(limited_pace_payloads(&split, 2).is_empty());
    assert!(pace_payloads(&packed.replace("window.", "notwindow.")).is_empty());
    assert!(pace_payloads(&(packed + &"x".repeat(MAX_BODY))).is_empty());
}

#[test]
fn douyin_shell_page_is_distinguished_from_real_and_captcha_pages() {
    fn page(room: serde_json::Value) -> String {
        let body = format!(
            "7:{}",
            serde_json::json!({"state":{"roomStore":{"roomInfo": room}}})
        );
        format!(
            "self.__pace_f.push([1,{}])",
            serde_json::to_string(&body).unwrap()
        )
    }
    assert!(douyin_page_missing_room(&page(serde_json::json!({}))));
    let mixed = page(serde_json::json!({"room":null}))
        + &page(serde_json::json!({"room":{"status":2,"title":"synthetic"}}));
    assert_eq!(
        crate::room_state::parse_douyin_page(&mixed).state,
        crate::room_state::RoomState::Live
    );
    assert!(!douyin_page_missing_room(&page(
        serde_json::json!({"room":{"status":2,"title":"synthetic"}})
    )));
    assert!(!douyin_page_missing_room("<html>captcha</html>"));
    assert!(!douyin_page_missing_room(""));
}
