use super::*;

static DOUYIN_FETCH_TEST_LOCK: Mutex<()> = Mutex::new(());

fn lock_douyin_tests() -> std::sync::MutexGuard<'static, ()> {
    let guard = DOUYIN_FETCH_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    reset_douyin_fetch_state_for_test();
    guard
}

struct FakeDouyinTransport {
    calls: std::sync::atomic::AtomicUsize,
    paths: Mutex<Vec<DouyinPagePath>>,
    delay: Duration,
    respond: Box<dyn Fn(DouyinPagePath, usize) -> Result<DouyinPageResponse> + Send + Sync>,
}

impl FakeDouyinTransport {
    fn new(
        delay: Duration,
        respond: impl Fn(DouyinPagePath, usize) -> Result<DouyinPageResponse> + Send + Sync + 'static,
    ) -> Self {
        Self {
            calls: std::sync::atomic::AtomicUsize::new(0),
            paths: Mutex::new(Vec::new()),
            delay,
            respond: Box::new(respond),
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn paths(&self) -> Vec<DouyinPagePath> {
        self.paths
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl DouyinPageTransport for FakeDouyinTransport {
    fn get(
        &self,
        _url: &Url,
        _referer: &str,
        _cookie: Option<&str>,
        path: DouyinPagePath,
    ) -> Result<DouyinPageResponse> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        self.paths
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(path);
        if !self.delay.is_zero() {
            thread::sleep(self.delay);
        }
        (self.respond)(path, index)
    }
}

fn response(status: u16, body: &str) -> DouyinPageResponse {
    DouyinPageResponse {
        status,
        location: None,
        body: body.to_owned(),
    }
}

fn redirect(status: u16, location: &str) -> DouyinPageResponse {
    DouyinPageResponse {
        status,
        location: Some(location.to_owned()),
        body: String::new(),
    }
}

fn room_page(status: i64) -> String {
    let room = serde_json::json!({"room":{"status":status,"title":"synthetic","stream_url":{"flv_pull_url":{"FULL_HD1":"https://pull-flv-l1.douyincdn.com/synthetic.flv"}}}});
    let payload = format!(
        "7:{}",
        serde_json::json!({"state":{"roomStore":{"roomInfo":room}}})
    );
    format!(
        "self.__pace_f.push([1,{}])</script>",
        serde_json::to_string(&payload).unwrap()
    )
}

fn shell_page() -> String {
    let payload = format!(
        "7:{}",
        serde_json::json!({"state":{"roomStore":{"roomInfo":{}}}})
    );
    format!(
        "self.__pace_f.push([1,{}])</script>",
        serde_json::to_string(&payload).unwrap()
    )
}

fn captcha_page() -> String {
    "<html><title>验证码中间页</title><script src=\"sec_sdk_build/captcha/index.js\"></script></html>"
        .to_owned()
}

fn adapter_kind(error: &anyhow::Error) -> Option<AdapterError> {
    error.downcast_ref::<AdapterError>().cloned()
}

#[test]
fn douyin_room_page_tries_alternate_route_after_a_200_captcha_page() {
    let _guard = lock_douyin_tests();
    let transport = FakeDouyinTransport::new(Duration::ZERO, |path, _| match path {
        DouyinPagePath::PinnedIpv4 => Ok(response(200, &captcha_page())),
        _ => Ok(response(200, &room_page(2))),
    });
    let page = douyin_room_page_fresh_with(&transport, "123456", None)
        .expect("second route must supply the real page");
    assert!(douyin_page_has_room(&page));
    assert_eq!(
        transport.paths(),
        vec![DouyinPagePath::PinnedIpv4, DouyinPagePath::Hostname]
    );
    // The captcha on the direct route moves the system proxy to the front of
    // the next read, mirroring the legacy launcher.
    assert!(DOUYIN_NEEDS_PROXY.load(Ordering::Acquire));
}

#[test]
fn douyin_room_page_classifies_exhausted_routes() {
    let _guard = lock_douyin_tests();
    let captcha =
        FakeDouyinTransport::new(Duration::ZERO, |_, _| Ok(response(200, &captcha_page())));
    let error = douyin_room_page_fresh_with(&captcha, "123", None).unwrap_err();
    assert!(matches!(
        adapter_kind(&error),
        Some(AdapterError::VerificationRequired)
    ));
    assert_eq!(captcha.calls(), 3, "at most three routes per read");

    reset_douyin_fetch_state_for_test();
    let shell = FakeDouyinTransport::new(Duration::ZERO, |_, _| Ok(response(200, &shell_page())));
    let error = douyin_room_page_fresh_with(&shell, "123", None).unwrap_err();
    assert!(matches!(
        adapter_kind(&error),
        Some(AdapterError::RateLimited)
    ));
    assert_eq!(
        shell.calls(),
        6,
        "one bounded shell retry over three routes"
    );
    // The retry armed the risk-control cooldown: the next read must not send.
    let after = FakeDouyinTransport::new(Duration::ZERO, |_, _| Ok(response(200, &room_page(2))));
    let error = douyin_room_page_fresh_with(&after, "123", None).unwrap_err();
    assert!(matches!(
        adapter_kind(&error),
        Some(AdapterError::RateLimited)
    ));
    assert_eq!(after.calls(), 0, "cooldown must suppress the request");

    reset_douyin_fetch_state_for_test();
    let forbidden = FakeDouyinTransport::new(Duration::ZERO, |_, _| {
        Err(AdapterError::VerificationRequired.into())
    });
    let error = douyin_room_page_fresh_with(&forbidden, "123", None).unwrap_err();
    assert!(matches!(
        adapter_kind(&error),
        Some(AdapterError::VerificationRequired)
    ));
    assert!(
        DOUYIN_NEEDS_PROXY.load(Ordering::Acquire),
        "an HTTP 401/403 verification response must also prefer the system proxy next time"
    );

    reset_douyin_fetch_state_for_test();
    let network =
        FakeDouyinTransport::new(Duration::ZERO, |_, _| Err(AdapterError::Transport.into()));
    let error = douyin_room_page_fresh_with(&network, "123", None).unwrap_err();
    assert!(matches!(
        adapter_kind(&error),
        Some(AdapterError::Transport)
    ));
    assert_eq!(network.calls(), 3);

    reset_douyin_fetch_state_for_test();
    let mixed = FakeDouyinTransport::new(Duration::ZERO, |path, _| {
        if path == DouyinPagePath::PinnedIpv4 {
            Ok(response(200, &captcha_page()))
        } else {
            Ok(response(200, &shell_page()))
        }
    });
    let error = douyin_room_page_fresh_with(&mixed, "123", None).unwrap_err();
    assert!(
        matches!(
            adapter_kind(&error),
            Some(AdapterError::VerificationRequired)
        ),
        "a captcha observed on any route must offer the recovery path; the silent-refresh gate bounds the cost"
    );
}

#[test]
fn douyin_room_page_starts_with_the_system_proxy_after_a_captcha() {
    let _guard = lock_douyin_tests();
    DOUYIN_NEEDS_PROXY.store(true, Ordering::Release);
    let transport = FakeDouyinTransport::new(Duration::ZERO, |path, _| {
        if path == DouyinPagePath::SystemProxy {
            Ok(response(200, &room_page(2)))
        } else {
            Ok(response(200, &captcha_page()))
        }
    });
    douyin_room_page_fresh_with(&transport, "123", None).expect("proxy route");
    assert_eq!(transport.paths(), vec![DouyinPagePath::SystemProxy]);
    // The legacy preference is sticky: only a verification refresh or a new
    // credential write clears it, not a successful indirect page read.
    assert!(DOUYIN_NEEDS_PROXY.load(Ordering::Acquire));
}

#[test]
fn douyin_offline_page_is_definitive_and_stops_the_route_loop() {
    let _guard = lock_douyin_tests();
    let transport = FakeDouyinTransport::new(Duration::ZERO, |path, _| {
        if path == DouyinPagePath::PinnedIpv4 {
            Ok(response(200, &room_page(4)))
        } else {
            Ok(response(200, &captcha_page()))
        }
    });
    let page = douyin_room_page_fresh_with(&transport, "123", None).expect("parsed room");
    assert!(matches!(
        parse_douyin_page(&page, &Quality::Best)
            .unwrap_err()
            .downcast_ref::<AdapterError>(),
        Some(AdapterError::Offline)
    ));
    assert_eq!(transport.paths(), vec![DouyinPagePath::PinnedIpv4]);
}

#[test]
fn douyin_room_page_follows_only_allowlisted_https_redirects() {
    let _guard = lock_douyin_tests();
    let same_host = FakeDouyinTransport::new(Duration::ZERO, |_, index| {
        if index == 0 {
            Ok(redirect(302, "https://live.douyin.com/123456"))
        } else {
            Ok(response(200, &room_page(2)))
        }
    });
    assert!(douyin_room_page_fresh_with(&same_host, "123456", None).is_ok());
    assert_eq!(same_host.calls(), 2);

    reset_douyin_fetch_state_for_test();
    let foreign = FakeDouyinTransport::new(Duration::ZERO, |_, _| {
        Ok(redirect(302, "https://example.invalid/room"))
    });
    let error = douyin_room_page_fresh_with(&foreign, "123", None).unwrap_err();
    assert!(
        matches!(adapter_kind(&error), Some(AdapterError::InvalidResponse(_))),
        "foreign redirect host must not be followed: {error:?}"
    );

    reset_douyin_fetch_state_for_test();
    let http_redirect = FakeDouyinTransport::new(Duration::ZERO, |_, _| {
        Ok(redirect(302, "http://live.douyin.com/123"))
    });
    let error = douyin_room_page_fresh_with(&http_redirect, "123", None).unwrap_err();
    assert!(matches!(
        adapter_kind(&error),
        Some(AdapterError::InvalidResponse(_))
    ));

    reset_douyin_fetch_state_for_test();
    let looping = FakeDouyinTransport::new(Duration::ZERO, |_, _| {
        Ok(redirect(302, "https://live.douyin.com/123"))
    });
    let error = douyin_room_page_fresh_with(&looping, "123", None).unwrap_err();
    assert!(matches!(
        adapter_kind(&error),
        Some(AdapterError::InvalidResponse(_))
    ));
}

#[test]
fn douyin_shared_page_merges_concurrent_requests_and_reuses_until_expiry() {
    let _guard = lock_douyin_tests();
    let transport = Arc::new(FakeDouyinTransport::new(
        Duration::from_millis(120),
        |_, _| Ok(response(200, &room_page(2))),
    ));
    let worker = |transport: Arc<FakeDouyinTransport>| {
        thread::spawn(move || douyin_room_page_shared_with(transport.as_ref(), "777", None))
    };
    let first = worker(Arc::clone(&transport));
    let second = worker(Arc::clone(&transport));
    first.join().unwrap().unwrap();
    second.join().unwrap().unwrap();
    assert_eq!(transport.calls(), 1, "same-room single flight");
    // Short reuse serves the following status/title/avatar reads.
    douyin_room_page_shared_with(transport.as_ref(), "777", None).unwrap();
    assert_eq!(transport.calls(), 1);
    // Playback resolution never reuses a page: it must read a fresh one.
    douyin_room_page_fresh_with(transport.as_ref(), "777", None).unwrap();
    assert_eq!(transport.calls(), 2);
}

#[test]
fn playback_only_joins_a_fresh_request_for_the_same_room_and_identity() {
    let _guard = lock_douyin_tests();
    let transport = Arc::new(FakeDouyinTransport::new(
        Duration::from_millis(120),
        |_, _| Ok(response(200, &room_page(2))),
    ));
    let gate = Arc::new(std::sync::Barrier::new(2));
    let run = || {
        let t = transport.clone();
        let barrier = gate.clone();
        thread::spawn(move || {
            barrier.wait();
            douyin_playback_page_with(t.as_ref(), "fresh-room", Some("synthetic=first"))
        })
    };
    let first = run();
    let second = run();
    assert_eq!(
        first.join().unwrap().unwrap(),
        second.join().unwrap().unwrap()
    );
    assert_eq!(transport.calls(), 1);
    douyin_playback_page_with(transport.as_ref(), "fresh-room", Some("synthetic=first")).unwrap();
    assert_eq!(transport.calls(), 2);
    douyin_room_page_shared_with(transport.as_ref(), "fresh-room", Some("synthetic=first"))
        .unwrap();
    assert_eq!(transport.calls(), 2);
    douyin_playback_page_with(transport.as_ref(), "fresh-room", Some("synthetic=other")).unwrap();
    assert_eq!(transport.calls(), 3);
}

#[test]
fn douyin_shared_page_cache_expires_and_follows_credential_changes() {
    let _guard = lock_douyin_tests();
    let transport =
        FakeDouyinTransport::new(Duration::ZERO, |_, _| Ok(response(200, &room_page(2))));
    douyin_room_page_shared_with(&transport, "888", Some("synthetic=a")).unwrap();
    assert_eq!(transport.calls(), 1);
    douyin_room_page_shared_with(&transport, "888", Some("synthetic=a")).unwrap();
    assert_eq!(transport.calls(), 1);
    // A different credential marker (login, logout or a refreshed vault) must
    // never reuse the previous session's page.
    douyin_room_page_shared_with(&transport, "888", Some("synthetic=b")).unwrap();
    assert_eq!(transport.calls(), 2);
    invalidate_douyin_page_cache();
    douyin_room_page_shared_with(&transport, "888", Some("synthetic=b")).unwrap();
    assert_eq!(transport.calls(), 3);
}

#[test]
fn douyin_page_cache_ttl_is_four_seconds() {
    let _guard = lock_douyin_tests();
    douyin_store_page("ttl-room", "cached-page", 7, 1_000);
    assert_eq!(
        douyin_cached_page("ttl-room", 7, 3_000).as_deref(),
        Some("cached-page")
    );
    assert_eq!(douyin_cached_page("ttl-room", 7, 5_001), None);
    assert_eq!(douyin_cached_page("ttl-room", 8, 2_000), None);
}

#[test]
fn windows_system_proxy_parser_and_bypass_rules() {
    assert_eq!(
        proxy_server_for_scheme("127.0.0.1:7890", true).as_deref(),
        Some("http://127.0.0.1:7890/")
    );
    assert_eq!(
        proxy_server_for_scheme("http=1.2.3.4:80;https=5.6.7.8:8443", true).as_deref(),
        Some("http://5.6.7.8:8443/")
    );
    assert_eq!(
        proxy_server_for_scheme("http=1.2.3.4:8080;https=5.6.7.8:8443", false).as_deref(),
        Some("http://1.2.3.4:8080/")
    );
    assert_eq!(proxy_server_for_scheme("socks=1.2.3.4:1080", true), None);
    assert_eq!(proxy_server_for_scheme("127.0.0.1:0", true), None);
    assert!(windows_proxy_bypassed(&["*".into()], "live.douyin.com"));
    assert!(!windows_proxy_bypassed(
        &["<local>".into()],
        "live.douyin.com"
    ));
    assert!(windows_proxy_bypassed(&["<local>".into()], "intranet"));
    assert!(windows_proxy_bypassed(
        &["*.douyin.com".into()],
        "live.douyin.com"
    ));
    assert!(windows_proxy_bypassed(&["10.*".into()], "10.1.2.3"));
    assert!(!windows_proxy_bypassed(
        &["*.example.com".into()],
        "live.douyin.com"
    ));
}

/// Explicit live acceptance for the system-proxy connection route (opt-in):
/// real Windows Internet Settings, real proxy, real Douyin page. Ignored by
/// default so the offline suite never reads the user's proxy configuration or
/// contacts the platform. Run with:
///   LIVE_HUB_ACCEPT_DOUYIN_PROXY_ROOM=<web_rid> cargo test --lib \
///     live_system_proxy_room_page_acceptance -- --ignored
#[test]
#[ignore = "uses the real Windows system proxy and the real Douyin site"]
fn live_system_proxy_room_page_acceptance() {
    let Ok(room) = std::env::var("LIVE_HUB_ACCEPT_DOUYIN_PROXY_ROOM") else {
        return;
    };
    let url = Url::parse(&format!("https://live.douyin.com/{room}")).expect("room url");
    let client = endpoint_client_system_proxy(&url).expect("system proxy route available");
    let cookie = douyin_page_cookie(&url, None).expect("page cookie");
    let mut request = client
        .get(url.clone())
        .header("User-Agent", DOUYIN_USER_AGENT)
        .header("Referer", "https://live.douyin.com/")
        .header(
            "Accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header("Accept-Language", "zh-CN,zh;q=0.9");
    if let Some(value) = cookie {
        request = request.header("Cookie", value);
    }
    let response = request.send().expect("proxy request");
    assert_eq!(response.status().as_u16(), 200);
    let body = read_response(response).expect("page body");
    assert!(body.len() > 1000, "unexpected page length {}", body.len());
    assert!(
        douyin_page_has_room(&body) || douyin_page_is_captcha(&body),
        "system-proxy page is neither a room page nor the captcha interstitial"
    );
}

#[test]
fn douyin_captcha_detection_only_runs_when_no_room_was_found() {
    let _guard = lock_douyin_tests();
    assert_eq!(classify_douyin_page(&room_page(2)), DouyinPageClass::Room);
    assert_eq!(classify_douyin_page(&shell_page()), DouyinPageClass::Shell);
    assert_eq!(
        classify_douyin_page(&captcha_page()),
        DouyinPageClass::Captcha
    );
    assert_eq!(
        classify_douyin_page("<html>unexpected</html>"),
        DouyinPageClass::Unknown
    );
    // A large format-change page that merely mentions captcha/verify in its
    // scripts must not be read as a captcha page (that would open a browser).
    let large_format_change = format!(
        "<html>{}{}</html>",
        "x".repeat(30_000),
        "<script>verifyFp captcha</script>"
    );
    assert_eq!(
        classify_douyin_page(&large_format_change),
        DouyinPageClass::Unknown
    );
    // Regression: a real room page carries captcha SDK strings in its scripts.
    let room_with_script = format!(
        "<script>sec_sdk_build/captcha/index.js verifyFp</script>{}",
        room_page(2)
    );
    assert_eq!(
        classify_douyin_page(&room_with_script),
        DouyinPageClass::Room
    );
}
