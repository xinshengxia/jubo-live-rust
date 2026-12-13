use super::*;
use egui::{Id, Modal};
use regex::Regex;
use std::sync::LazyLock;
use url::Url;

fn share_room(url: &Url) -> Option<Target> {
    static NUMERIC_ROOM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/(?:h5/|blanc/)?[0-9]{1,24}/?$").unwrap());
    static ROOM_PATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/[A-Za-z0-9_-]{1,64}/?$").unwrap());
    let path = url.path();
    let host = url.host_str()?;
    let valid = match host {
        "live.bilibili.com" => NUMERIC_ROOM.is_match(path),
        "live.douyin.com" => ROOM_PATH.is_match(path),
        "douyu.com" | "www.douyu.com" | "m.douyu.com" | "huya.com" | "www.huya.com" => {
            ROOM_PATH.is_match(path)
                && !matches!(
                    path.trim_matches('/').to_ascii_lowercase().as_str(),
                    "search"
                        | "video"
                        | "g"
                        | "l"
                        | "u"
                        | "about"
                        | "download"
                        | "index"
                        | "activity"
                        | "user"
                        | "login"
                        | "register"
                )
        }
        _ => false,
    };
    valid.then(|| Target::parse(url.as_str()).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_room_links_and_known_short_links_are_distinguished_from_plain_rooms() {
        assert!(favorite_share_link("https://live.bilibili.com/7777").is_none());
        assert!(favorite_share_link("https://example.invalid/b23.tv/Example").is_none());
        assert!(favorite_share_link("https://b23.tv:8888/Example").is_none());
        assert_eq!(
            favorite_share_link("点击打开 v.douyin.com/Example/，来看直播")
                .unwrap()
                .as_str(),
            "https://v.douyin.com/Example/"
        );
        let url =
            favorite_share_link("https://live.bilibili.com/h5/7777?source=share\n请打开客户端")
                .unwrap();
        assert_eq!(share_room(&url).unwrap().room, "7777");
    }

    #[test]
    fn bili_short_redirect_reaches_live_rooms_and_stops_before_other_hosts() {
        let url = Url::parse("https://b23.tv/Example").unwrap();
        let room = follow_bili_share(url.clone(), |_| {
            Ok(Some(
                "https://live.bilibili.com/h5/7777?source=share".into(),
            ))
        })
        .unwrap();
        assert_eq!(room.room, "7777");
        let mut requests = 0;
        assert!(
            follow_bili_share(url, |_| {
                requests += 1;
                Ok(Some("https://example.invalid/7777".into()))
            })
            .is_err()
        );
        assert_eq!(requests, 1);
    }

    #[test]
    fn leaving_the_page_discards_late_share_and_player_results() {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut app =
            Launcher::from_context(&context, Store::open(dir.path().join("data")).unwrap());
        let cancel = login::Cancellation::default();
        let target = Target::new(Platform::Bili, "7777").unwrap();
        app.favorite_share = Some(FavoriteShare {
            id: 99,
            cancel: cancel.clone(),
            result: None,
        });
        app.offer_player_setup(
            target.clone(),
            SessionLaunch {
                player: Player::Mpv,
                settings: app.snapshot.settings.clone(),
            },
            "合成缺失的播放器".into(),
        );
        let id = app.player_setup_for_room.as_ref().unwrap().id;
        app.resume_room_after_save(id, &Err("合成写入失败".into()));
        assert_eq!(app.player_setup_for_room.as_ref().unwrap().target, target);
        let download = app.player_setup_for_room.as_ref().unwrap().cancel.clone();
        app.show_page(Page::Recent);
        assert!(download.load(Ordering::Acquire));
        app.receive_favorite_share(
            99,
            Ok(Favorite {
                name: "合成".into(),
                target,
            }),
        );
        app.resume_room_after_save(id, &Ok("合成写入成功".into()));
        assert!(cancel.is_cancelled());
        assert!(app.favorite_share.is_none() && app.player_setup_for_room.is_none());
        assert!(app.sessions.snapshots().is_empty());
    }

    #[test]
    fn refreshing_favorites_keeps_the_selected_room_after_another_room_disappears() {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut app =
            Launcher::from_context(&context, Store::open(dir.path().join("data")).unwrap());
        app.snapshot.favorites = ["7777", "8888", "9999"]
            .into_iter()
            .map(|room| Favorite {
                name: room.to_owned(),
                target: Target::new(Platform::Bili, room).unwrap(),
            })
            .collect();
        app.favorite_selected = Some(1);
        let mut snapshot = app.snapshot.clone();
        snapshot.favorites.remove(0);
        app.event_sender
            .send(Event::Storage {
                snapshot,
                message: Ok(String::new()),
                quiet: true,
                resume_room: None,
            })
            .unwrap();
        app.poll_events();
        assert_eq!(app.favorite_selected, Some(0));
        assert_eq!(app.snapshot.favorites[0].target.room, "8888");
    }
}

fn short_host(url: &Url) -> bool {
    static SHORT_PATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^/[A-Za-z0-9_-]{1,128}/?$").unwrap());
    matches!(
        url.host_str(),
        Some("b23.tv" | "v.douyin.com" | "v.iesdouyin.com")
    ) && SHORT_PATH.is_match(url.path())
}

fn favorite_share_link(text: &str) -> Option<Url> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:https?://|(?:b23\.tv|v\.(?:douyin|iesdouyin)\.com)/)[^\s，。；、！？：）】）》“”‘’<>"'()\[\]{}]+"#).unwrap()
    });
    if text.len() > 4096 {
        return None;
    }
    for hit in LINK.find_iter(text) {
        if text[..hit.start()].chars().next_back().is_some_and(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '.' | '/' | '_' | '@' | '-')
        }) {
            continue;
        }
        let link = hit.as_str().trim_end_matches([',', ';', '.', '!', '?']);
        let parsed = if link.contains("://") {
            Url::parse(link)
        } else {
            Url::parse(&format!("https://{link}"))
        };
        if let Ok(mut url) = parsed
            && public_web_link(&url)
            && (short_host(&url) || (text.trim() != link && share_room(&url).is_some()))
        {
            let _ = url.set_scheme("https");
            url.set_fragment(None);
            return Some(url);
        }
    }
    None
}

fn public_web_link(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

fn follow_bili_share(
    mut url: Url,
    mut redirect: impl FnMut(&Url) -> Result<Option<String>>,
) -> Result<Target> {
    for hop in 0..=4 {
        if !public_web_link(&url) || url.scheme() != "https" {
            break;
        }
        match url.host_str() {
            Some("live.bilibili.com") => {
                if let Some(target) = share_room(&url) {
                    return Ok(target);
                }
                break;
            }
            Some("b23.tv") if hop < 4 => {
                let Some(next) = redirect(&url)? else {
                    break;
                };
                url = url.join(&next).context("B 站短链跳转地址无效")?;
            }
            _ => break,
        }
    }
    anyhow::bail!("这条 B 站短链未指向直播间，请复制直播间的完整链接。")
}

fn resolve_share(url: Url, root: &Path, cancel: &login::Cancellation) -> Result<Favorite> {
    let target = if let Some(target) = share_room(&url) {
        target
    } else if url.host_str() == Some("b23.tv") {
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .user_agent("Mozilla/5.0")
            .build()?;
        follow_bili_share(url, |url| {
            ensure!(!cancel.is_cancelled(), "已取消分享解析");
            let time_left = deadline.saturating_duration_since(std::time::Instant::now());
            ensure!(!time_left.is_zero(), "分享解析超时，请重试");
            let response = client
                .get(url.clone())
                .timeout(time_left)
                .send()
                .map_err(|_| anyhow!("B 站短链暂时无法访问，请检查网络或粘贴完整直播间链接。"))?;
            Ok(response
                .status()
                .is_redirection()
                .then(|| response.headers().get(reqwest::header::LOCATION))
                .flatten()
                .and_then(|header| header.to_str().ok())
                .map(str::to_owned))
        })?
    } else {
        let candidate = crate::search::resolve_douyin_share(url.as_str())?;
        ensure!(!cancel.is_cancelled(), "已取消分享解析");
        if !candidate.room.is_empty() {
            // A redirect to a public live-room URL already identifies the room.
            // Profile or reflow links need the existing account verifier.
            let target = Target::new(Platform::Douyin, candidate.room)?;
            return Ok(Favorite {
                name: target.room.clone(),
                target,
            });
        }
        let vault = CookieVault::open(root.join("credentials"))?;
        let verified = platforms::verify_authenticated(&candidate, &vault)?;
        ensure!(verified.verified_at != 0, "未取得可播放的抖音网页房间");
        let target = Target::new(Platform::Douyin, verified.room)?;
        return Ok(Favorite {
            name: verified.name,
            target,
        });
    };
    Ok(Favorite {
        name: target.room.clone(),
        target,
    })
}

pub(super) struct FavoriteShare {
    id: u64,
    cancel: login::Cancellation,
    result: Option<Favorite>,
}

pub(super) struct PlayerSetupForRoom {
    pub(super) cancel: Arc<AtomicBool>,
    progress: Arc<std::sync::atomic::AtomicU64>,
    id: u64,
    target: Target,
    launch: SessionLaunch,
    busy: bool,
    message: String,
}

impl Launcher {
    pub(super) fn is_favorite_share(&self) -> bool {
        favorite_share_link(&self.room_input).is_some()
    }

    pub(super) fn start_favorite_share(&mut self, context: &egui::Context) -> bool {
        if self.favorite_share.is_some() {
            return true;
        }
        if self.page != Page::Favorites {
            return false;
        }
        let Some(url) = favorite_share_link(&self.room_input) else {
            return false;
        };
        self.room_action_id = self.room_action_id.wrapping_add(1);
        let id = self.room_action_id;
        let cancel = login::Cancellation::default();
        self.favorite_share = Some(FavoriteShare {
            id,
            cancel: cancel.clone(),
            result: None,
        });
        let context = context.clone();
        let root = self.snapshot.root.clone();
        let sender = self.event_sender.clone();
        if !self.search_workers.submit(move || {
            if cancel.is_cancelled() {
                return;
            }
            let result = resolve_share(url, &root, &cancel).map_err(|error| format!("{error:#}"));
            if !cancel.is_cancelled() {
                let _ = sender.send(Event::FavoriteShare { id, result });
                context.request_repaint();
            }
        }) {
            self.cancel_favorite_share();
            self.set_status("查询队列繁忙，请稍后重新解析分享。", true);
        }
        true
    }

    pub(super) fn cancel_favorite_share(&mut self) {
        if let Some(share) = self.favorite_share.take() {
            share.cancel.cancel();
        }
    }

    pub(super) fn receive_favorite_share(&mut self, id: u64, result: Result<Favorite, String>) {
        if let Some(share) = self.favorite_share.as_mut()
            && share.id == id
        {
            match result {
                Ok(favorite) => share.result = Some(favorite),
                Err(error) => {
                    self.cancel_favorite_share();
                    self.set_status(format!("分享解析失败：{error}"), true);
                }
            }
        }
    }

    pub(super) fn favorite_share_dialog(&mut self, context: &egui::Context) {
        let Some(share) = &self.favorite_share else {
            return;
        };
        let modal = Modal::new(Id::new("favorite-share")).show(context, |ui| {
            ui.heading("解析直播分享");
            if let Some(room) = &share.result {
                ui.label(format!(
                    "{} · 房间 {}",
                    room.target.platform.label(),
                    room.target.room
                ));
                if room.name != room.target.room {
                    ui.label(&room.name);
                }
                ui.horizontal(|ui| {
                    if ui.button("用 mpv 播放").clicked() {
                        return Some(Some(Player::Mpv));
                    }
                    if ui.button("用 PotPlayer 播放").clicked() {
                        return Some(Some(Player::PotPlayer));
                    }
                    if ui.button("加入收藏").clicked() {
                        return Some(None);
                    }
                    if ui.button("取消").clicked() {
                        ui.close();
                    }
                    None
                })
                .inner
            } else {
                ui.label("正在解析分享链接…");
                if ui.button("取消").clicked() {
                    ui.close();
                }
                None
            }
        });
        if let Some(action) = modal.inner
            && let Some(mut room) = self.favorite_share.take().and_then(|share| share.result)
        {
            self.platform = room.target.platform;
            self.room_input = room.target.room.clone();
            self.favorite_selected = None;
            room.target.quality = self.quality;
            if let Some(player) = action {
                self.start_playback_with(room.target, player, self.launch_settings(), context);
            } else {
                self.favorite_editor = Some(room);
                context.request_repaint();
            }
        } else if modal.should_close() {
            self.cancel_favorite_share();
        }
    }

    pub(super) fn offer_player_setup(
        &mut self,
        target: Target,
        launch: SessionLaunch,
        message: String,
    ) {
        self.room_action_id = self.room_action_id.wrapping_add(1);
        self.player_setup_for_room = Some(PlayerSetupForRoom {
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            id: self.room_action_id,
            target,
            launch,
            busy: false,
            message,
        });
    }

    pub(super) fn player_setup_dialog(&mut self, context: &egui::Context) {
        let Some(pending) = &self.player_setup_for_room else {
            return;
        };
        let tool = match pending.launch.player {
            Player::Mpv => file_dialog::ToolKind::Mpv,
            Player::PotPlayer => file_dialog::ToolKind::PotPlayer,
        };
        let modal = Modal::new(Id::new("player-setup-for-room")).show(context, |ui| {
            ui.heading(format!("配置 {}", tool.label()));
            ui.label(format!(
                "选好后继续播放 {} 房间 {}",
                pending.target.platform.label(),
                pending.target.room
            ));
            ui.label(&pending.message);
            if pending.busy {
                let bytes = pending.progress.load(Ordering::Acquire);
                if bytes > 0 {
                    ui.add(
                        egui::ProgressBar::new(bytes as f32 / tool_setup::MPV_PROGRESS as f32)
                            .show_percentage(),
                    );
                }
                context.request_repaint_after(Duration::from_millis(200));
            }
            let download = tool == file_dialog::ToolKind::Mpv
                && ui
                    .add_enabled(
                        !pending.busy && !self.tool_setup_busy,
                        egui::Button::new("下载并校验 mpv（约 35 MB）后继续"),
                    )
                    .clicked();
            ui.horizontal(|ui| {
                let pick = ui
                    .add_enabled(
                        !pending.busy && !self.tool_setup_busy,
                        egui::Button::new("选择播放器并继续"),
                    )
                    .clicked();
                if ui.button("取消").clicked() {
                    ui.close();
                }
                (pick, download)
            })
            .inner
        });
        if modal.should_close() {
            pending.cancel.store(true, Ordering::Release);
            self.player_setup_for_room = None;
        } else if (modal.inner.0 || modal.inner.1)
            && let Some(pending) = self.player_setup_for_room.as_mut()
        {
            let current = match pending.launch.player {
                Player::Mpv => &self.mpv_path,
                Player::PotPlayer => &self.potplayer_path,
            };
            let selected = if modal.inner.1 {
                None
            } else {
                file_dialog::pick_executable(tool, current)
            };
            if modal.inner.1 || selected.is_some() {
                pending.busy = true;
                pending.progress.store(0, Ordering::Release);
                let cancel = pending.cancel.clone();
                let progress = pending.progress.clone();
                pending.message = if modal.inner.1 {
                    "正在下载并校验，点取消可停止下载。"
                } else {
                    "正在检查播放器版本和能力…"
                }
                .into();
                let id = pending.id;
                let sender = self.event_sender.clone();
                let context = context.clone();
                thread::spawn(move || {
                    let result = selected
                        .map(Ok)
                        .unwrap_or_else(|| tool_setup::install_mpv(&cancel, &progress))
                        .and_then(|path| {
                            file_dialog::validate_tool_path(tool, &path.to_string_lossy())
                        })
                        .and_then(|path| path.context("未找到有效播放器"))
                        .and_then(|path| tool_setup::probe(tool, &path).map(|_| path))
                        .map_err(|error| format!("{error:#}"));
                    let _ = sender.send(Event::RoomPlayerChecked { id, tool, result });
                    context.request_repaint();
                });
            }
        }
    }

    pub(super) fn receive_room_player(
        &mut self,
        id: u64,
        tool: file_dialog::ToolKind,
        result: Result<PathBuf, String>,
    ) {
        let Some(pending) = self
            .player_setup_for_room
            .as_mut()
            .filter(|row| row.id == id)
        else {
            return;
        };
        match result {
            Ok(path) => {
                pending.message = "正在保存播放器路径…".into();
                if !self.send_store(StoreAction::SavePlayerPath(tool, path, Some(id)))
                    && let Some(pending) = self.player_setup_for_room.as_mut()
                {
                    pending.busy = false;
                    pending.message = "播放器路径没能保存，请重试。".into();
                }
            }
            Err(error) => {
                pending.busy = false;
                pending.message = format!("播放器检查失败：{error}");
            }
        }
    }

    pub(super) fn resume_room_after_save(&mut self, id: u64, result: &Result<String, String>) {
        let Some(pending) = self
            .player_setup_for_room
            .as_mut()
            .filter(|row| row.id == id)
        else {
            return;
        };
        if let Err(error) = result {
            pending.busy = false;
            pending.message = error.clone();
            return;
        }
        let mut pending = self.player_setup_for_room.take().unwrap();
        match pending.launch.player {
            Player::Mpv => {
                pending.launch.settings.mpv = self.snapshot.settings.mpv.clone();
                if let Some(path) = &pending.launch.settings.mpv {
                    self.mpv_path = path.display().to_string();
                }
            }
            Player::PotPlayer => {
                pending.launch.settings.potplayer = self.snapshot.settings.potplayer.clone();
                if let Some(path) = &pending.launch.settings.potplayer {
                    self.potplayer_path = path.display().to_string();
                }
            }
        }
        self.start_ready_playback(pending.target, pending.launch);
    }
}
