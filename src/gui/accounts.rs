use super::*;
use std::time::Instant;

pub(super) fn qr_image(payload: &str) -> Result<egui::ColorImage> {
    ensure!(payload.len() <= 4096, "二维码内容过长");
    let qr = qrcode::QrCode::new(payload.as_bytes()).map_err(|_| anyhow!("无法编码登录二维码"))?;
    let width = qr.width();
    let side = (width + 8) * 4;
    let mut image = egui::ColorImage::new([side, side], vec![Color32::WHITE; side * side]);
    for y in 0..width {
        for x in 0..width {
            if qr[(x, y)] == qrcode::Color::Dark {
                for dy in 0..4 {
                    for dx in 0..4 {
                        image.pixels[((y + 4) * 4 + dy) * side + (x + 4) * 4 + dx] = Color32::BLACK;
                    }
                }
            }
        }
    }
    Ok(image)
}

// Both the persistent Douyin window and the other dedicated login
// windows follow the same polling, save, cancellation and close rules.
fn await_browser_login(
    cancel: &login::Cancellation,
    retry: &AtomicBool,
    send: &impl Fn(LoginUpdate),
    mut capture: impl FnMut() -> Result<login::LoginHealth>,
) -> Result<bool> {
    use login::HealthState;
    let mut due = Instant::now() + Duration::from_millis(500);
    let mut previous = String::new();
    let mut failures = 0u32;
    let mut checked_account = false;
    while !cancel.is_cancelled() {
        if !retry.swap(false, Ordering::AcqRel) && Instant::now() < due {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        let result = capture();
        if cancel.is_cancelled() {
            break;
        }
        let (message, delay) = match result {
            Ok(status) if status.is_valid() => {
                send(LoginUpdate::Saved(status));
                return Ok(true);
            }
            Ok(status) => {
                failures = 0;
                let delay = match status.state {
                    // No account yet: the capture reads only the local session.
                    HealthState::AuxiliaryOnly | HealthState::Missing => {
                        checked_account = false;
                        Duration::from_millis(650)
                    }
                    HealthState::Invalid | HealthState::Unknown if !checked_account => {
                        checked_account = true;
                        Duration::from_secs(2)
                    }
                    _ => Duration::from_secs(8),
                };
                (
                    format!("{}。登录验证并保存成功后会自动关闭窗口。", status.reason),
                    delay,
                )
            }
            Err(e) if e.is::<login::browser::LoginWindowClosed>() => return Ok(false),
            Err(e) => {
                failures = failures.saturating_add(1);
                let delay = if failures <= 3 {
                    Duration::from_secs(1)
                } else {
                    Duration::from_secs(8)
                };
                (format!("{e}。程序会自动重试。"), delay)
            }
        };
        if previous != message {
            previous.clone_from(&message);
            send(LoginUpdate::Progress(message));
        }
        due = Instant::now() + delay;
    }
    Ok(false)
}

impl Launcher {
    pub(super) fn manual_check_delay(&self, platform: Platform, now: u64) -> u64 {
        login::check_delay(
            self.health_attempts.get(&platform).copied(),
            now,
            login::MANUAL_CHECK_MIN_SECS,
        )
    }

    pub(super) fn request_all_login_checks(&mut self, now: u64) {
        let earliest = Platform::ALL
            .into_iter()
            .filter(|p| {
                self.snapshot.credentials.imported_for(*p) && !self.account_exit_pending.contains(p)
            })
            .map(|platform| self.manual_check_delay(platform, now))
            .min();
        self.health_all_requested = earliest == Some(0);
        self.login_message = match earliest {
            None => "暂无可检测的已保存登录，请先登录一个平台。".into(),
            Some(0) => "已请求逐个检测已保存的登录，最近检查过的平台会跳过。".into(),
            Some(delay) => format!("已保存的平台刚刚检查过，请 {delay} 秒后再试。"),
        };
    }

    pub(super) fn start_login(
        &mut self,
        context: &egui::Context,
        platform: Platform,
        action: LoginAction,
    ) {
        if self.login_busy {
            return;
        }
        if self.account_exit_pending.contains(&platform) {
            self.login_message = "该平台正在退出，请完成后重新登录。".into();
            return;
        }
        let delay = self.manual_check_delay(platform, health_now());
        if action == LoginAction::Check && delay > 0 {
            self.login_message = format!(
                "{} 刚刚检查过，请 {delay} 秒后再试，避免连续请求同一平台。",
                platform.label()
            );
            return;
        }
        // A user-started login supersedes any automatic check: its result could
        // describe the credential being replaced right now.
        self.health_generation = self.health_generation.wrapping_add(1);
        if let Some(cancel) = self.health_cancel.take() {
            cancel.cancel();
        }
        self.health_busy = false;
        if action == LoginAction::Check {
            // The user just asked for this platform's check; do not repeat the same
            // request automatically the moment the login flow finishes.
            self.health_attempts.insert(platform, health_now());
        }
        self.verification_return = None;
        self.login_generation = self.login_generation.wrapping_add(1);
        let id = self.login_generation;
        let search_id = self.search_generation;
        let search_text = self.search_input.trim().to_owned();
        let cancel = login::Cancellation::new();
        self.login_cancel = Some(cancel.clone());
        let capture = Arc::new(AtomicBool::new(false));
        self.login_capture = capture.clone();
        self.login_busy = true;
        self.login_active = Some((platform, action));
        self.web_assist_pending = action == LoginAction::WebAssist;
        self.login_qr = None;
        self.login_image = None;
        self.login_message = match action {
            LoginAction::Check => format!("正在检测{}登录状态…", platform.label()),
            LoginAction::WebAssist => "正在准备抖音网页搜索…".into(),
            _ => "正在准备登录流程…".into(),
        };
        let root = self.snapshot.root.clone();
        let browser = PathBuf::from(self.browser_path.trim());
        let sender = self.event_sender.clone();
        let context = context.clone();
        thread::spawn(move || {
            let send = |update| {
                let _ = sender.send(Event::Login {
                    id,
                    platform,
                    update,
                });
                context.request_repaint();
            };
            let result = (|| -> Result<String> {
                let vault = CookieVault::open(root.join("credentials"))?;
                let vault = if action == LoginAction::Check {
                    vault
                } else {
                    vault.for_login(platform)?
                };
                if action == LoginAction::DouyinLogin {
                    ensure!(platform == Platform::Douyin, "抖音网页验证入口仅支持抖音");
                    // The explicit window and the silent refresh share the same
                    // dedicated profile; reserve the one in-flight slot so two
                    // browsers never open it at the same time.
                    let Some(permit) = crate::douyin_guard::try_begin_user_verification(
                        crate::douyin_guard::now_ms(),
                    ) else {
                        return Err(anyhow!("抖音自动验证正在进行，请稍候再试。"));
                    };
                    let profile = crate::douyin_guard::verification_profile(&vault)?;
                    let mut window = crate::douyin_guard::DouyinBrowser::new(
                        browser.clone(),
                        profile,
                        true,
                        &vault,
                    );
                    let cancel_check = || cancel.is_cancelled();
                    let mut saved = false;
                    let outcome = (|| -> Result<String> {
                        window.open_root_page(&cancel_check)?;
                        send(LoginUpdate::Progress(
                            "请在抖音专属窗口完成登录。验证并加密保存成功后，窗口会自动关闭。"
                                .into(),
                        ));
                        saved = await_browser_login(&cancel, &capture, &send, || {
                            window.capture_login(&vault, &cancel)
                        })?;
                        if saved {
                            send(LoginUpdate::DouyinSavedStamp(
                                vault.credential_stamp(Platform::Douyin).ok().flatten(),
                            ));
                            Ok("抖音登录已验证并保存，可直接播放。".into())
                        } else {
                            Err(login::browser::LoginWindowClosed.into())
                        }
                    })();
                    window.close_now();
                    permit.finish(saved, crate::douyin_guard::now_ms());
                    return outcome;
                }
                if action == LoginAction::Check {
                    let stamp = vault.credential_stamp(platform)?;
                    let status = login::check_health(platform, &vault, &cancel)?;
                    let message = format!("{}：{}", platform.label(), status.label());
                    send(LoginUpdate::Health {
                        health: status,
                        stamp,
                    });
                    return Ok(message);
                }
                if action == LoginAction::BiliQr {
                    ensure!(
                        platform == Platform::Bili,
                        "此二维码入口仅支持B站，其他平台请使用网页登录"
                    );
                    let mut session = login::BiliQrLogin::start(&cancel)?;
                    send(LoginUpdate::Qr(session.challenge().url));
                    while !cancel.is_cancelled() {
                        match session.poll(&vault, &cancel)? {
                            login::QrStatus::WaitingScan => send(LoginUpdate::Progress(
                                "请用哔哩哔哩手机应用扫描二维码。".into(),
                            )),
                            login::QrStatus::WaitingConfirm => {
                                send(LoginUpdate::Progress("已扫描，请在手机上确认登录。".into()))
                            }
                            login::QrStatus::VerificationPending(status) => {
                                send(LoginUpdate::Progress(status.reason))
                            }
                            login::QrStatus::LoggedIn(status) => {
                                send(LoginUpdate::Saved(status));
                                return Ok("B站登录成功，凭据已加密保存。".into());
                            }
                            login::QrStatus::Expired => {
                                send(LoginUpdate::Progress("二维码已到期，正在刷新…".into()));
                                session = login::BiliQrLogin::start(&cancel)?;
                                send(LoginUpdate::Qr(session.challenge().url));
                            }
                            login::QrStatus::Cancelled => return Ok("已取消登录。".into()),
                        }
                        for _ in 0..10 {
                            if cancel.is_cancelled() {
                                break;
                            }
                            thread::sleep(Duration::from_millis(200));
                        }
                    }
                    return Ok("已取消登录。".into());
                }
                let mut session = login::browser::BrowserLogin::start(
                    platform,
                    &browser,
                    &root.join("browser-login"),
                    &cancel,
                )?;
                if action == LoginAction::WebAssist {
                    send(LoginUpdate::Progress(
                        "正在抖音专属窗口搜索，网页如有提示，请完成验证或登录。".into(),
                    ));
                    let keyword = match crate::search::classify_lookup_input(
                        &search_text,
                        Platform::Douyin,
                        false,
                    ) {
                        Ok(Some(crate::search::LookupInput::DouyinHandle(handle))) => handle,
                        _ => search_text.clone(),
                    };
                    let rows = session.search_douyin(&keyword, &cancel)?;
                    ensure!(!cancel.is_cancelled(), "抖音网页查询已取消");
                    let count = rows.len();
                    send(LoginUpdate::BrowserRows {
                        search_id,
                        search_text,
                        rows,
                    });
                    if count > 0
                        && let Ok(status) = session.capture_and_verify(&vault, &cancel)
                        && status.is_valid()
                    {
                        send(LoginUpdate::Saved(status));
                    }
                    return Ok(format!("抖音网页搜索返回 {count} 个账号候选。"));
                }
                send(LoginUpdate::Progress(
                    "请在独立窗口完成登录。验证并加密保存成功后，窗口会自动关闭。".into(),
                ));
                let result = await_browser_login(&cancel, &capture, &send, || {
                    session.capture_and_verify(&vault, &cancel)
                });
                let _ = session.close();
                if result? {
                    Ok("网页登录已验证并保存。".into())
                } else {
                    Ok("已关闭网页登录，原凭据保持不变。".into())
                }
            })();
            match result {
                Ok(message) => send(LoginUpdate::Done {
                    message,
                    error: false,
                }),
                Err(error) => send(LoginUpdate::Done {
                    message: if cancel.is_cancelled() {
                        "登录操作已取消。".into()
                    } else {
                        match action {
                            LoginAction::Check => format!("检测未完成：{error}"),
                            LoginAction::WebAssist => format!("网页查询未完成：{error}"),
                            _ => format!("登录未完成：{error}"),
                        }
                    },
                    error: !cancel.is_cancelled(),
                }),
            }
        });
    }

    /// Cancels the current login/web-assist flow without saving anything. The
    /// owned browser window is closed by the worker when it observes the token.
    pub(super) fn cancel_login(&mut self) {
        if let Some(cancel) = &self.login_cancel {
            cancel.cancel();
        }
        self.verification_return = None;
        self.login_generation = self.login_generation.wrapping_add(1);
        self.login_busy = false;
        let action = self.login_active.take().map(|(_, action)| action);
        self.web_assist_pending = false;
        self.login_qr = None;
        self.login_image = None;
        self.login_message = match action {
            Some(LoginAction::Check) => "已取消检测。",
            Some(LoginAction::WebAssist) => "已取消网页查询。",
            _ => "已请求取消登录。",
        }
        .into();
    }

    /// Starts the Douyin page assist from the search page: a dedicated browser
    /// profile opens the official Douyin page, the user completes login/verification,
    /// then existing CDP capture + DPAPI save is reused. Only Douyin is accepted.
    pub(super) fn start_douyin_web_assist(&mut self, context: &egui::Context) {
        if self.account_exit_pending.contains(&Platform::Douyin) {
            self.set_status("抖音正在退出，请稍后再使用网页辅助。", true);
            return;
        }
        if self.login_busy {
            self.login_message = "已有登录或网页辅助窗口进行中，请先完成或取消。".into();
            return;
        }
        if self.search_input.trim().is_empty()
            || self.search_input.trim().chars().count() > 200
            || (!self.search_all && self.platform != Platform::Douyin)
        {
            self.set_status("请在全部平台或抖音输入 1–200 字搜索词。", true);
            return;
        }
        self.cancel_search();
        let query = crate::search::SearchQuery::new(
            &self.search_input,
            &self.search_game,
            &self.search_identity,
            &self.search_alias,
        );
        if self
            .search_page_query
            .as_ref()
            .is_none_or(|(previous, all, scope)| {
                previous != &query || *all != self.search_all || (!all && *scope != self.platform)
            })
        {
            self.search_results.clear();
            self.search_outcomes.clear();
            self.search_next_pages.clear();
            self.search_has_more = false;
        }
        self.search_caption = "正在等待抖音网页搜索结果；可在专属窗口完成平台提示的操作。".into();
        self.start_login(context, Platform::Douyin, LoginAction::WebAssist);
    }

    /// Confirms saved logins with the platform's own endpoint, one platform at a
    /// time. It only runs while the accounts page is open, and only when the
    /// previous attempt for that platform is old enough. Network work stays on a
    /// worker thread; a stale result cannot overwrite a newer login flow.
    pub(super) fn maybe_start_health_checks(&mut self, context: &egui::Context) {
        // A pending logout still has the old credential snapshot. Wait for the
        // store's updated snapshot before scheduling another automatic request.
        if self.health_busy || self.login_busy || !self.account_exit_pending.is_empty() {
            return;
        }
        let now = health_now();
        if self.health_all_requested {
            self.health_all_requested = false;
            // Remove attempt timestamps that are already past the manual floor so the
            // automatic loop may visit them now; recent attempts keep the 10 s limit.
            clear_due_health_attempts(&mut self.health_attempts, &self.snapshot.credentials, now);
        }
        let Some(platform) = next_health_check(
            &self.snapshot.credentials,
            &self.health_attempts,
            now,
            AUTO_HEALTH_INTERVAL_SECS,
        ) else {
            return;
        };
        // Record the attempt before the network call so a failure cannot retry
        // on every frame; the server-backed result may take several seconds.
        self.health_attempts.insert(platform, now);
        self.health_busy = true;
        let cancel = login::Cancellation::new();
        self.health_cancel = Some(cancel.clone());
        let generation = self.health_generation;
        let root = self.snapshot.root.clone();
        let stamp = credential_stamp(&root, platform);
        let sender = self.event_sender.clone();
        let context = context.clone();
        thread::spawn(move || {
            let result = (|| -> Result<login::LoginHealth> {
                let vault = CookieVault::open(root.join("credentials"))?;
                login::check_health(platform, &vault, &cancel)
            })()
            .map_err(|error| format!("{error:#}"));
            let _ = sender.send(Event::Health {
                generation,
                platform,
                stamp,
                result,
            });
            context.request_repaint();
        });
    }

    pub(super) fn accounts_page(&mut self, ui: &mut egui::Ui, context: &egui::Context) {
        if let Some(image) = self.login_image.take() {
            self.login_qr = Some(context.load_texture(
                "bilibili-login-qr",
                image,
                egui::TextureOptions::NEAREST,
            ));
        }
        self.platform_picker(ui);
        ui.add_space(14.0);
        card(ui, self.dark, |ui| {
            ui.label(RichText::new("登录与会话健康").size(20.0).strong());
            ui.label("扫码或在本程序独立浏览器中完成正常登录；完成后由平台接口核验。原版账号与浏览器资料不读取，网页登录不会同步你的 Microsoft/Google 账号。");
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !self.login_busy && self.platform == Platform::Bili,
                        primary_button("B站扫码登录"),
                    )
                    .clicked()
                {
                    self.start_login(context, Platform::Bili, LoginAction::BiliQr);
                }
                if ui
                    .add_enabled(!self.login_busy, egui::Button::new("打开网页登录"))
                    .clicked()
                {
                    self.start_login(context, self.platform, LoginAction::Browser);
                }
                let manual_allowed = login::check_allowed(
                    self.health_attempts.get(&self.platform).copied(),
                    health_now(),
                    login::MANUAL_CHECK_MIN_SECS,
                );
                if ui
                    .add_enabled(
                        !self.login_busy && manual_allowed,
                        egui::Button::new("检查此平台登录"),
                    )
                    .on_disabled_hover_text(format!(
                        "同一平台 {} 秒内只检查一次，避免连续请求",
                        login::MANUAL_CHECK_MIN_SECS
                    ))
                    .clicked()
                {
                    self.start_login(context, self.platform, LoginAction::Check);
                }
                if ui
                    .add_enabled(
                        !self.login_busy && !self.health_busy,
                        egui::Button::new("检测全部已保存平台"),
                    )
                    .clicked()
                {
                    self.request_all_login_checks(health_now());
                }
            });
            if !login::check_allowed(
                self.health_attempts.get(&self.platform).copied(),
                health_now(),
                login::MANUAL_CHECK_MIN_SECS,
            ) {
                let last = self
                    .health_attempts
                    .get(&self.platform)
                    .copied()
                    .unwrap_or(0);
                ui.label(
                    RichText::new(format!(
                        "{} 刚检查过（{}）；请稍候再手动重试。",
                        self.platform.label(),
                        login::time_text(last)
                    ))
                    .small()
                    .weak(),
                );
            }
            if self.login_busy {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    let action = self.login_active.map(|(_, action)| action);
                    if action.is_some_and(LoginAction::allows_capture)
                        && ui.button("立即重新检测").clicked()
                    {
                        self.login_capture.store(true, Ordering::Release);
                    }
                    if ui
                        .button(action.map_or("取消", LoginAction::cancel_label))
                        .clicked()
                    {
                        self.cancel_login();
                    }
                });
            }
            ui.label(&self.login_message);
            if let Some(texture) = &self.login_qr {
                ui.add(egui::Image::new(texture).fit_to_exact_size(egui::vec2(280.0, 280.0)));
            }
            ui.add_space(10.0);
            ui.label(
                RichText::new(
                    "已保存凭据的平台会自动检查登录状态，每 10 分钟最多一次；有效结果超过 10 分钟显示为“上次有效，待复查”。",
                )
                .size(12.0)
                .weak(),
            );
            if self.health_busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("正在自动检查已保存账号的登录状态…");
                });
            }
            let now = health_now();
            for platform in Platform::ALL {
                ui.add_space(4.0);
                if let Some(status) = self.login_health.get(&platform) {
                    ui.label(
                        RichText::new(format!(
                            "{} · {} · {}",
                            platform.label(),
                            status.current_label(now),
                            status.current_reason(now)
                        ))
                        .strong(),
                    );
                    ui.label(
                        RichText::new(format!(
                            "最近检测：{}{} · {}",
                            login::time_text(status.checked_at),
                            if status.verified_at > 0 {
                                format!("；上次明确有效：{}", login::time_text(status.verified_at))
                            } else {
                                String::new()
                            },
                            health_age_text(status.checked_at, now)
                        ))
                        .small()
                        .weak(),
                    );
                } else {
                    ui.label(format!(
                        "{} · {}",
                        platform.label(),
                        if self.snapshot.credentials.imported_for(platform) {
                            "凭据已保存，尚未向平台确认"
                        } else {
                            "尚未登录"
                        }
                    ));
                }
                ui.label(
                    RichText::new(self.observations.detail_text(platform, now))
                        .small()
                        .weak(),
                );
            }
            ui.collapsing("浏览器路径与凭据导入",|ui|{
                path_field(ui,"Edge / Chrome 可执行文件",&mut self.browser_path,"选择已安装的浏览器程序");
                ui.label("网页登录使用 Edge 隐私模式（无 Edge 时用 Chrome 独立临时资料），不会打开或扫描日常浏览器资料，也不会登录或同步你的 Microsoft/Google 账号。也可在设置页显式导入凭据文本。");
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_health_feedback_uses_the_first_eligible_saved_platform() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        app.request_all_login_checks(1_000);
        assert!(!app.health_all_requested && app.login_message.contains("请先登录"));
        for (platform, time) in [(Platform::Huya, 991), (Platform::Bili, 999)] {
            app.snapshot.credentials.imported.insert(platform, true);
            app.health_attempts.insert(platform, time);
        }
        app.request_all_login_checks(1_000);
        assert!(!app.health_all_requested && app.login_message.contains("1 秒后"));
        app.account_exit_pending.insert(Platform::Huya);
        app.request_all_login_checks(1_001);
        assert!(!app.health_all_requested && app.login_message.contains("8 秒后"));
        app.account_exit_pending.clear();
        app.request_all_login_checks(1_001);
        assert!(app.health_all_requested);
    }

    #[test]
    fn automatic_login_detects_change_and_returns_without_any_click() {
        use login::HealthState;
        use std::cell::Cell;
        let cancel = login::Cancellation::new();
        let retry = AtomicBool::new(false);
        let saved = Cell::new(0);
        let progress = Cell::new(0);
        let mut rounds = 0;
        let sent = |event| match event {
            LoginUpdate::Saved(_) => saved.set(saved.get() + 1),
            LoginUpdate::Progress(_) => progress.set(progress.get() + 1),
            _ => panic!("unexpected update"),
        };
        let done = await_browser_login(&cancel, &retry, &sent, || {
            rounds += 1;
            assert!(rounds <= 3);
            Ok(login::LoginHealth {
                platform: Platform::Douyin,
                state: if rounds == 3 {
                    HealthState::Valid
                } else {
                    HealthState::AuxiliaryOnly
                },
                reason: "fixture".into(),
                checked_at: 1,
                verified_at: 1,
            })
        })
        .unwrap();
        assert!(done);
        assert_eq!((rounds, saved.get(), progress.get()), (3, 1, 1));
        assert!(!retry.load(Ordering::Acquire));
    }

    #[test]
    fn closed_login_and_late_cancel_never_report_success() {
        let cancel = login::Cancellation::new();
        let retry = AtomicBool::new(true);
        let sent = |_| panic!("no completion expected");
        assert!(
            !await_browser_login(&cancel, &retry, &sent, || {
                Err(login::browser::LoginWindowClosed.into())
            })
            .unwrap()
        );
        retry.store(true, Ordering::Release);
        assert!(
            !await_browser_login(&cancel, &retry, &sent, || {
                cancel.cancel();
                Ok(login::LoginHealth {
                    platform: Platform::Huya,
                    state: login::HealthState::Valid,
                    reason: "fixture".into(),
                    checked_at: 1,
                    verified_at: 1,
                })
            })
            .unwrap()
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "explicit opt-in: starts the dedicated login window and contacts Douyin"]
    fn dedicated_window_closes_after_verified_login() {
        let Some(path) = std::env::var_os("LIVE_HUB_ACCEPT_LOGIN_FIXTURE") else {
            return;
        };
        // Only opt into an isolated fixture, never the normal application directory.
        let root = PathBuf::from(path).canonicalize().unwrap();
        assert!(root.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        assert!(root.ends_with("login-fixture"));
        assert!(!root.join("credentials").exists() && !root.join("state.json").exists());
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(root.clone()).unwrap());
        app.show_page(Page::Accounts);
        app.platform = Platform::Douyin;
        app.start_login(&ctx, Platform::Douyin, LoginAction::DouyinLogin);
        assert!(app.login_busy);
        let deadline = Instant::now() + Duration::from_secs(180);
        let mut previous = "";
        while app.login_busy && Instant::now() < deadline {
            app.poll_events();
            // Keep diagnostics free from URLs, browser data and account identifiers.
            let message = &app.login_message;
            let phase = if message.contains("辅助 Cookie") {
                "waiting-for-account"
            } else if message.contains("窗口完成登录") {
                "opened"
            } else if message.contains("端口") || message.contains("端点") {
                "connecting"
            } else if message.contains("网络") || message.contains("超时") {
                "network"
            } else if message.contains("发生变化") || message.contains("已变更") {
                "changed"
            } else if message.contains("拒绝") || message.contains("限制") {
                "restricted"
            } else if message.contains("已验证") {
                "valid"
            } else if message.contains("未登录") || message.contains("尚未取得") {
                "missing"
            } else {
                "pending"
            };
            if phase != previous {
                previous = phase;
                let _ = std::fs::write(root.join("login-phase.txt"), phase);
            }
            thread::sleep(Duration::from_millis(100));
        }
        if app.login_busy {
            app.cancel_login();
            panic!("the dedicated login window did not complete automatically");
        }
        assert!(
            app.login_health
                .get(&Platform::Douyin)
                .is_some_and(login::LoginHealth::is_valid)
        );
        assert!(!app.login_capture.load(Ordering::Acquire));
        let saved = CookieVault::open(root.join("credentials")).unwrap();
        assert!(matches!(
            saved.local_login_state(Platform::Douyin),
            Ok(crate::auth::LocalLoginState::Ready)
        ));
    }

    #[test]
    fn qr_has_quiet_border_and_bounded_size() {
        let image = qr_image("https://passport.example.test/synthetic").unwrap();
        assert!(image.size[0] >= 100 && image.size[0] < 1000);
        assert!(
            image
                .pixels
                .iter()
                .take(image.size[0] * 16)
                .all(|c| *c == Color32::WHITE)
        );
        assert!(image.pixels.contains(&Color32::BLACK));
        assert!(qr_image(&"x".repeat(5000)).is_err());
    }
}
