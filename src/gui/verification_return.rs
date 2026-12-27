//! Explicit, one-use return to a blocked playback. Never start a player
//! from a background credential refresh or from an unrelated account login.
use super::*;
use std::time::{Duration, Instant};

pub(super) struct RoomReturn {
    id: String,
    pub(super) generation: u64,
    pub(super) stamp: Option<String>,
    created: Instant,
    input: String,
    platform: Platform,
    pub(super) complete: bool,
}

impl RoomReturn {
    fn matches(&self, app: &Launcher, id: &str) -> bool {
        self.id == id
            && self.generation == app.login_generation
            && self.created.elapsed() < Duration::from_secs(600)
            && self.input == app.room_input
            && self.platform == app.platform
            && !app.account_exit_pending.contains(&Platform::Douyin)
            && app.session_selected.as_deref() == Some(id)
    }

    fn can_resume(&self, app: &Launcher, id: &str) -> bool {
        self.complete
            && self.matches(app, id)
            && !app.login_busy
            && self.stamp.is_some()
            && self.stamp == credential_stamp(&app.snapshot.root, Platform::Douyin)
            && app.sessions.douyin_verification_needed(id)
    }
}

impl Launcher {
    // A changed selection permanently disarms the one-shot action, even
    // when the viewer subsequently returns to the same room.
    pub(super) fn clear_stale_verification(&mut self) {
        if self.verification_return.as_ref().is_some_and(|p| {
            !p.matches(self, &p.id)
                || !matches!(self.page, Page::Accounts | Page::Sessions)
                || !self.sessions.douyin_verification_needed(&p.id)
        }) {
            self.verification_return = None;
        }
    }

    pub(super) fn douyin_footer_notice(&self) -> Option<(String, String)> {
        let id = self.verification_notice.as_ref()?;
        if self.playing
            || self.login_busy
            || !matches!(self.page, Page::Favorites | Page::Recent)
            || !self.sessions.douyin_verification_needed(id)
        {
            return None;
        }
        let row = self.sessions.snapshot(id)?;
        Some((
            id.clone(),
            format!("抖音 {} 需要验证 · 点击查看并继续", row.target.room),
        ))
    }

    pub(super) fn finish_verification_return(
        &mut self,
        generation: u64,
        platform: Platform,
        error: bool,
    ) {
        let Some(mut pending) = self.verification_return.take() else {
            return;
        };
        if error
            || platform != Platform::Douyin
            || pending.generation != generation
            || self.login_active != Some((Platform::Douyin, LoginAction::DouyinLogin))
            || self.page != Page::Accounts
            || !pending.matches(self, &pending.id)
            || !self.sessions.douyin_verification_needed(&pending.id)
        {
            return;
        }
        pending.complete = true;
        if pending.can_resume(self, &pending.id) {
            self.show_page(Page::Sessions);
            self.verification_return = Some(pending);
        }
    }

    pub(super) fn douyin_return_panel(
        &mut self,
        ui: &mut egui::Ui,
        context: &egui::Context,
        row: &crate::sessions::SessionSnapshot,
    ) {
        if row.target.platform != Platform::Douyin
            || !self.sessions.douyin_verification_needed(&row.id)
        {
            return;
        }
        let ready = self
            .verification_return
            .as_ref()
            .is_some_and(|p| p.complete && p.matches(self, &row.id));
        let text = if ready {
            format!(
                "验证已完成 · 抖音 {} · 原播放器 {}",
                row.target.room, row.player
            )
        } else if self.login_health.get(&Platform::Douyin).is_some_and(|h| {
            matches!(
                h.state,
                login::HealthState::Expired
                    | login::HealthState::Invalid
                    | login::HealthState::Unreadable
            )
        }) {
            "已保存的抖音登录不可用。请在专属窗口重新登录。".to_owned()
        } else {
            "抖音需要本人验证。验证成功后可按原选项继续，已自动恢复的直播不会重开。".to_owned()
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(text);
            let enabled =
                !self.login_busy && !self.account_exit_pending.contains(&Platform::Douyin);
            if ready {
                if ui
                    .add_enabled(enabled, egui::Button::new("继续原房间"))
                    .clicked()
                {
                    let current = self.verification_return.take();
                    if !current.is_some_and(|p| p.can_resume(self, &row.id)) {
                        self.set_status("账号或播放状态已变化，未重开原房间。", false);
                        return;
                    }
                    if row.phase == SessionPhase::WaitingVerification {
                        if let Err(e) = self.sessions.resync_after_verification(&row.id) {
                            self.set_status(e.to_string(), false);
                        }
                    } else if let Some(original) = self.session_launch.get(&row.id).cloned() {
                        self.start_playback_with(
                            row.target.clone(),
                            original.player,
                            original.settings,
                            context,
                        );
                    } else {
                        self.set_status("原播放选项已过期，请重新打开房间。", false);
                    }
                }
                if ui.button("不再继续").clicked() {
                    self.verification_return = None;
                }
            } else if ui
                .add_enabled(enabled, egui::Button::new("去验证抖音"))
                .clicked()
                && self.sessions.douyin_verification_needed(&row.id)
            {
                self.verification_notice = None;
                self.show_page(Page::Accounts);
                self.start_login(context, Platform::Douyin, LoginAction::DouyinLogin);
                if self.login_active == Some((Platform::Douyin, LoginAction::DouyinLogin)) {
                    self.verification_return = Some(RoomReturn {
                        id: row.id.clone(),
                        generation: self.login_generation,
                        stamp: None,
                        created: Instant::now(),
                        input: self.room_input.clone(),
                        platform: self.platform,
                        complete: false,
                    });
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platforms::AdapterError;
    use crate::playback::{LaunchOutcome, PlaybackControl, PlaybackObserver};
    use crate::sessions::{SessionLauncher, SessionManager};

    struct Blocked(AdapterError);
    impl SessionLauncher for Blocked {
        fn launch(
            &self,
            _: &Target,
            _: Player,
            _: &Settings,
            _: Option<&CookieVault>,
            _: &PlaybackControl,
            _: PlaybackObserver,
        ) -> Result<LaunchOutcome> {
            Err(self.0.clone().into())
        }
    }

    #[test]
    fn only_typed_verification_errors_on_douyin_offer_a_return() {
        for (target, error, expected) in [
            ("douyin:123", AdapterError::VerificationRequired, true),
            ("douyin:123", AdapterError::Transport, false),
            ("douyin:123", AdapterError::RateLimited, false),
            ("douyin:123", AdapterError::Offline, false),
            ("bili:123", AdapterError::VerificationRequired, false),
        ] {
            let sessions = SessionManager::with_launcher(Arc::new(Blocked(error)));
            let mut config = Settings::default();
            config.playback.monitor_room_state = false;
            let id = sessions
                .start(Target::parse(target).unwrap(), Player::Mpv, config, None)
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !sessions.snapshot(&id).unwrap().phase.is_terminal() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(sessions.douyin_verification_needed(&id), expected);
            assert!(sessions.resync_after_verification(&id).is_err());
            sessions.clear_finished();
            assert!(!sessions.douyin_verification_needed(&id));
        }
    }

    #[test]
    fn cancel_switch_and_credential_change_invalidate_a_return() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("demo")).unwrap();
        let mut app = Launcher::from_context(&egui::Context::default(), store);
        app.session_selected = Some("sample".into());
        let mut ticket = RoomReturn {
            id: "sample".into(),
            generation: app.login_generation,
            stamp: Some("old".into()),
            complete: true,
            created: Instant::now(),
            input: app.room_input.clone(),
            platform: app.platform,
        };
        assert!(ticket.matches(&app, "sample"));
        assert!(!ticket.can_resume(&app, "sample"));
        assert!(!ticket.matches(&app, "another"));
        app.room_input.push('9');
        assert!(!ticket.matches(&app, "sample"));
        app.room_input.pop();
        ticket.created -= Duration::from_secs(601);
        assert!(!ticket.matches(&app, "sample"));
        ticket.created = Instant::now();
        app.verification_return = Some(ticket);
        app.session_selected = Some("other".into());
        app.clear_stale_verification();
        app.session_selected = Some("sample".into());
        assert!(app.verification_return.is_none());
        app.cancel_login();
        assert!(app.verification_return.is_none());
    }
}
