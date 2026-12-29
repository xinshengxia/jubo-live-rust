//! 观看会话 page: header row, the reopen action, the column header strip and the
//! session list (LayoutWorkbenchSessions / ModernListView in the original).

use super::*;

// Only fixed labels and numbers. No free-form errors, IDs, URLs or titles.
fn safe_summary(row: &crate::sessions::SessionSnapshot) -> String {
    let seconds = row
        .ended_at
        .unwrap_or_else(jiff::Timestamp::now)
        .as_second()
        .saturating_sub(row.started_at.as_second())
        .max(0);
    let category = match row.phase {
        SessionPhase::WaitingVerification => "需要平台验证",
        SessionPhase::WaitingForLive | SessionPhase::WaitingBroadcast => "等待开播",
        SessionPhase::Interrupted => "播放中断",
        SessionPhase::AwaitingMedia => "等待媒体进度",
        SessionPhase::Failed => "起播失败",
        _ if row.error.is_some() => "会话异常",
        _ => "暂无已知错误",
    };
    format!(
        "{} {}\n平台 · {}\n播放器 · {}\n阶段 · {}\n会话经过 · {} 秒\n类型 · {}",
        crate::brand::TITLE,
        env!("CARGO_PKG_VERSION"),
        row.target.platform.label(),
        row.player,
        row.phase.label(),
        seconds,
        category
    )
}

const HEADER_H: f32 = 20.0;
const ROW_H: f32 = 40.0;

fn pending_media_hint(relay: Option<&crate::playback::RelayTelemetry>) -> &'static str {
    let Some(relay) = relay else {
        return "等待媒体进度。若已手动暂停，请先继续播放。长时间无画面可点「换个方式」。";
    };
    if relay.active_streams > 1 {
        return "已收到多个加载请求，等待播放器确认进度。";
    }
    match relay.state.as_str() {
        "retrying" => "上游线路正在重试，若持续无画面可选择「换个方式」。",
        "streaming"
            if relay.active_streams == 1 && relay.stream_progress.is_some_and(|p| p.tags > 0) =>
        {
            "中转已转发媒体，等待播放器进度。若已暂停，请先继续播放。"
        }
        "connecting" if relay.active_streams == 1 => "播放器已连接中转，正在等待上游媒体。",
        _ if relay.active_streams == 0 => {
            "中转已就绪，等待播放器连接。若持续无画面可选择「换个方式」。"
        }
        _ => "等待播放进度，长时间无画面可点「换个方式」。",
    }
}

fn alternative_launch(
    original: &SessionLaunch,
    platform: Platform,
    switch_route: bool,
) -> SessionLaunch {
    let mut next = original.clone();
    if switch_route {
        if platform == Platform::Bili {
            next.settings.playback.relay_bili = !next.settings.playback.relay_bili;
        }
    } else {
        next.player = match original.player {
            Player::Mpv => Player::PotPlayer,
            Player::PotPlayer => Player::Mpv,
        };
        // A manual fallback must not opt a different player into a temporary
        // unattended recovery mode or live-edge speed adjustment.
        next.settings.playback.pot_resume = false;
        if next.player == Player::PotPlayer {
            next.settings.playback.economical_render = false;
            if next.settings.playback.buffer_mode == BufferMode::FollowLive {
                next.settings.playback.buffer_mode = BufferMode::LowLatency;
            }
        }
    }
    next
}

/// Snapshots are newest first. A failed retry or a player that switched media
/// must not hide another window that is still playing the same room.
pub(super) fn home_sessions(mut sessions: Vec<SessionSnapshot>) -> Vec<SessionSnapshot> {
    sessions.sort_by_key(|row| (row.phase.is_terminal(), row.phase != SessionPhase::Playing));
    let mut seen = BTreeSet::new();
    sessions.retain(|row| seen.insert((row.target.platform, row.target.room.clone())));
    sessions
}

impl Launcher {
    fn alternative_menu(
        &mut self,
        ui: &mut Ui,
        context: &egui::Context,
        selected: Option<&SessionSnapshot>,
    ) {
        let Some(session) = selected else {
            ui.add_enabled(false, egui::Button::new("换个方式"));
            return;
        };
        let launch = self
            .session_launch
            .get(&session.id)
            .cloned()
            .unwrap_or_else(|| SessionLaunch {
                player: session.player,
                settings: self.snapshot.settings.clone(),
            });
        let mut retry = None;
        ui.push_id(("alternate", &session.id), |ui| {
            ui.menu_button("换个方式", |ui| {
                ui.small("另开窗口，保留原会话");
                let other = if session.player == Player::Mpv {
                    "另开 PotPlayer"
                } else {
                    "另开 mpv"
                };
                if ui.button(other).clicked() {
                    retry = Some(false);
                    ui.close();
                }
                if session.target.platform == Platform::Bili {
                    let route = if launch.settings.playback.relay_bili {
                        "另开 B 站直连"
                    } else {
                        "另开 B 站，优先中转 FLV"
                    };
                    if ui.button(route).clicked() {
                        retry = Some(true);
                        ui.close();
                    }
                }
            });
        });
        if let Some(route) = retry
            && self.session_selected.as_ref() == Some(&session.id)
            && self.sessions.snapshot(&session.id).is_some()
        {
            let next = alternative_launch(&launch, session.target.platform, route);
            self.start_playback_with(session.target.clone(), next.player, next.settings, context);
        }
    }

    pub(super) fn session_labels(&self, session: &SessionSnapshot) -> (Player, &'static str) {
        let launch = self.session_launch.get(&session.id);
        let player = launch.map(|entry| entry.player).unwrap_or(session.player);
        let buffer = match (player, launch) {
            (Player::Mpv, Some(launch)) => launch.settings.playback.buffer_mode.label(),
            (Player::Mpv, None) => "缓冲待确认",
            (Player::PotPlayer, _) => "播放器默认",
        };
        (player, buffer)
    }

    pub(super) fn sessions_workbench_page(
        &mut self,
        ui: &mut Ui,
        host: Rect,
        context: &egui::Context,
        pal: &Pal,
    ) {
        if let Some(text) = &self.feedback_summary {
            let mut close = false;
            let popup = egui::Modal::new(egui::Id::new("session-feedback")).show(context, |ui| {
                ui.heading("反馈摘要");
                ui.label("仅在本机预览。可选择下方文字，不会自动上传。");
                ui.separator();
                ui.add(egui::Label::new(text).selectable(true));
                ui.separator();
                close = ui.button("关闭").clicked();
            });
            if close || popup.should_close() {
                self.feedback_summary = None;
            }
        }
        let mut area = child(ui, host);
        egui::ScrollArea::vertical().id_salt("sessions-workbench-all").show(&mut area, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading("正在观看 / 最近打开");
                self.multi_menu(ui);
                ui.checkbox(&mut self.health_prompts, "播放异常提示").on_hover_text("仅控制本次运行的提醒。PotPlayer 无人值守恢复需在播放与恢复设置中单独开启。");
            });
            let mut snapshots = self.sessions.snapshots();
            if snapshots.iter().any(|s| s.phase == SessionPhase::Playing) {
                context.request_repaint_after(std::time::Duration::from_secs(1));
            }
            if self.health_prompts {
                for row in &snapshots {
                    if row.phase == SessionPhase::Playing
                        && let Some(alert) = self.sessions.health(&row.id).and_then(|h| h.alert) {
                        ui.push_id((&row.id,alert.serial), |ui| ui.group(|ui| {
                            ui.colored_label(pal.danger, format!("{} · {} · {}", row.title, row.player, alert.issue.label()));
                            ui.small("若主动暂停或正在回看，请保持现状。可先在原播放器窗口按 Ctrl+R 刷新，观察约 10 秒。仍未恢复时可重开，仅停止本场并保留原选项。");
                            ui.horizontal_wrapped(|ui| {
                                if ui.button("查看此场").clicked() { self.session_selected = Some(row.id.clone()); }
                                if ui.button("重新打开本场").clicked() {
                                    match self.sessions.recover(&row.id, alert) {
                                        Ok(()) => self.set_status("正在重新打开此场，等待原播放器退出。",false),
                                        Err(e) => self.set_status(e.to_string(),true),
                                    }
                                }
                                let dismiss = if alert.issue == crate::playback_health::Issue::PausedAfterGap { "保持暂停" } else { "忽略本次" };
                                if ui.button(dismiss).clicked() { self.sessions.dismiss_health(&row.id,alert); }
                            });
                        }));
                    }
                }
            }
            let selected = self.session_selected.as_ref().and_then(|id| snapshots.iter().find(|row| &row.id == id)).cloned();
            if let Some(row) = selected.as_ref() {
                self.douyin_return_panel(ui, context, row);
            }
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(selected.is_some(), egui::Button::new("重新打开选中房间")).clicked()
                    && let Some(session) = &selected { self.reopen_session(&session.id, context); }
                if ui.add_enabled(selected.as_ref().is_some_and(|s| s.phase.can_cancel()), egui::Button::new("取消启动")).clicked()
                    && let Some(session) = &selected {
                    match self.sessions.cancel_start(&session.id) { Ok(()) => self.set_status("已请求取消所选启动。", false), Err(e) => self.set_status(e.to_string(), true) }
                }
                if ui.add_enabled(selected.as_ref().is_some_and(|s| s.phase.can_stop()), egui::Button::new("停止此会话")).clicked()
                    && let Some(session) = &selected {
                    match self.sessions.stop(&session.id) { Ok(()) => self.set_status("正在停止所选会话。", false), Err(e) => self.set_status(e.to_string(), true) }
                }
                if let Some(session) = &selected
                    && session.player == Player::Mpv && session.phase == SessionPhase::Playing
                    && session.relay.as_ref().is_some_and(|s| s.state == "streaming" && s.active_streams == 1)
                    && ui.button("追到直播").on_hover_text("Ctrl+L · 只在当前缓存内快进，保留约 1 秒余量，不重开播放器。").clicked() {
                    if let Err(e) = self.sessions.jump_live(&session.id) { self.set_status(e.to_string(), true); }
                }
                if ui.add_enabled(selected.as_ref().is_some_and(|s| s.phase.can_stop()), egui::Button::new("一次重新同步")).on_hover_text("仅重置所选会话，可能短暂停顿或跳过内容；不是永久防复发保证。").clicked()
                    && let Some(session) = &selected {
                    match self.sessions.resync(&session.id) { Ok(()) => self.set_status("已请求所选会话重新同步，可能短暂停顿。", false), Err(e) => self.set_status(e.to_string(), true) }
                }
                if ui.add_enabled(selected.is_some(), egui::Button::new("标记音画异常")).clicked()
                    && let Some(session) = &selected {
                    let counters = session.relay.as_ref().map(sync_diagnostics)
                        .unwrap_or_else(|| "尚无中继遥测".into());
                    let metrics = self.sessions.player_metrics(&session.id, true);
                    let message = format!("player={} phase={} 播放器采样={} {}",
                        session.player, session.phase.label(), metrics, counters);
                    let message = if let Some(health) = self.sessions.health(&session.id) {
                        format!("{message} {} {:?}", health.status, health.flow)
                    } else { message };
                    let trail = self.sessions.incident_control(&session.id);
                    let dir = self.snapshot.root.join("logs");
                    let saved = match &trail {
                        Some(control) => control.record_incident(&dir, &message),
                        None => crate::diag::append(&dir, "avsync", crate::diag::Level::Info, &message),
                    };
                    self.set_status(if saved && trail.is_some() { "已标记音画异常。保留前 30 秒可用采样，并在本场继续播放时追加 15 秒。" }
                        else if saved { "已记录当前会话状态，可在诊断日志查看。" }
                        else { "异常标记未保存，请检查日志目录写入权限。" }, !saved);
                }
                if ui.button("查看诊断日志").clicked() {
                    self.open_log_details();
                }
                if ui.add_enabled(selected.is_some(),egui::Button::new("反馈摘要")).clicked()
                    && let Some(row)=&selected {
                    self.feedback_summary=Some(safe_summary(row));
                }
                self.alternative_menu(ui, context, selected.as_ref());
                if ui.button("清除已结束记录").clicked() {
                    let removed = self.sessions.clear_finished();
                    snapshots = self.sessions.snapshots();
                    self.set_status(format!("已清除 {removed} 条已结束会话。"), false);
                }
            });
            ui.small("重开保留原播放器、画质、缓冲和弹幕选项；停止与重新同步仅影响所选本程序会话。");
            ui.add_space(8.0);
            let height = (host.height() * 0.55).clamp(180.0, 360.0);
            let table = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), height));
            self.session_table(ui, table, context, pal, &snapshots, self.session_selected.clone().as_deref());
            ui.allocate_space(vec2(table.width(), height + 8.0));
            let selected = self.session_selected.as_ref()
                .and_then(|id| snapshots.iter().find(|row| &row.id == id));
            if selected.is_none() { self.session_selected = None; }
            if let Some(session) = selected {
                ui.strong(format!("{} · {}", session.room_state.label(), session.phase.label()));
                if session.phase == SessionPhase::AwaitingMedia {
                    ui.small(pending_media_hint(session.relay.as_ref()));
                }
                ui.label(self.sessions.player_metrics(&session.id, false));
                if session.relay.is_some() && let Some(view) = self.sessions.health(&session.id) {
                    ui.label(format!("播放检测 · {}", view.status));
                    if let Some(r) = view.flow {
                        let ms = |v:Option<u64>| v.map(|t| format!("{t} ms")).unwrap_or_else(|| "—".into());
                        ui.small(format!("连接 #{} · 采样时距上个视频包 {} · 距上次成功写入 {} · 正在写入 {} · 最长写入 {} ms · 写超时 {} 次",
                            r.connection, ms(r.video_age_ms), ms(r.write_age_ms), ms(r.writing_ms), r.max_write_ms, r.timeouts));
                        if let Some(reason) = r.reason {
                            ui.small(format!("最近连接事件 · {}",reason.label()));
                        }
                        if let Some(tail) = view.rolling_tail_ms {
                            ui.small(format!("滚动时移 · 距可寻址窗口尾部 {:.1} 秒（不代表直播延迟）",tail as f64/1000.0));
                        }
                        if let Some(window) = r.player.window {
                            ui.small(format!("时移总长 {:.1} 秒 · 位置 {}（时移总长不代表前向缓存）",window as f64/1000.0,ms(r.player.position)));
                        }
                    }
                    if let Some(ms) = view.recovery_ms {
                        ui.small(format!("最近一次恢复至连续两次进度确认用时 {:.1} 秒",ms as f64/1000.0));
                    }
                }
                if !session.phase.is_terminal() {
                    context.request_repaint_after(std::time::Duration::from_secs(1));
                }
                // The backend already reports an explicit resync through
                // room_note ("正在停止本会话…/已重新打开为新的观看会话（第N次）"),
                // so the page only has to render that note and the relay counters.
                if !session.room_note.is_empty() { ui.label(&session.room_note); }
                if session.potplayer_style_fell_back { ui.label("Fluent Glass 准备失败，本次沿用播放器外观。"); }
                if let Some(error) = &session.error { ui.colored_label(pal.danger, session_error_text(session.target.platform, error)); }
                if let Some(relay) = &session.relay {
                    // Public-safe counters only: no loopback URL, token or upstream
                    // media address is ever carried by RelayTelemetry.
                    ui.label(format!("中继：{} · 活跃{} · 累计{} · 重连{} · 失败{}（连续{}） · 稳定片段{} · 转发{} tags / {} bytes · 预算耗尽{}",
                        relay.state, relay.active_streams, relay.total_streams, relay.reconnects, relay.failures, relay.consecutive_failures,
                        relay.stable_segments, relay.forwarded_tags, relay.forwarded_bytes, relay.budget_exhaustions));
                    ui.label(sync_diagnostics(relay));
                    if let Some(description) = &relay.stream_description {
                        ui.label(format!("流信息：{description}"));
                    }
                    if session.player == crate::core::Player::PotPlayer {
                        ui.small("若画面持续定格，可选中此房间并点“一次重新同步”。");
                    }
                    ui.small("时钟差来自中继最新音视频包的时间戳，不是实际扬声器与屏幕的同步测量。标记异常后再重新同步，可保留故障当时的计数。");
                    if let Some(waiting) = &relay.waiting_state {
                        let label = match waiting.as_str() {
                            "offline" if relay.state == "ended" => "已确认下播",
                            "offline" => "等待主播重新开播",
                            "replay_unavailable" => "重播暂不可取流",
                            "verification" => "请到账号页完成抖音网页验证",
                            other => other,
                        };
                        ui.label(format!("中继等待：{label}"));
                    }
                } else {
                    ui.small("该会话尚未回报中继遥测（未启用中转或会话已结束）。");
                }
            }
        });
    }

    fn session_table(
        &mut self,
        ui: &mut Ui,
        table: Rect,
        context: &egui::Context,
        pal: &Pal,
        snapshots: &[crate::sessions::SessionSnapshot],
        selected_id: Option<&str>,
    ) {
        // The original list is a rounded card: header strip, rows, and an empty
        // state drawn on top of the list when no session exists.
        rounded(ui.painter(), table, 10.0, pal.card);
        rounded_stroke(ui.painter(), table, 10.0, Stroke::new(1.0_f32, pal.border));
        let headers = ["房间", "播放器", "直播状态", "画质", "缓冲"];
        let inner_width = table.width() - 2.0;
        // Fixed percentages clipped the phase and buffer even at 100% on a
        // 760px window. Reserve enough space for the labels at the active font.
        let body_font = font(11.0);
        let width = |value: &str, share: f32| {
            (measure(ui.painter(), value, &body_font).ceil() + 22.0).max(inner_width * share)
        };
        let player = width("potplayer", 0.15);
        let status = width("绑定播放进程", 0.16);
        let quality = width(quality_label(Quality::Best), 0.12);
        let buffer = width("播放器默认", 0.12) + 8.0;
        let room = inner_width - player - status - quality - buffer;
        let mut columns = [Rect::NOTHING; 5];
        let mut x = table.left() + 1.0;
        for (index, column_width) in [room, player, status, quality, buffer]
            .into_iter()
            .enumerate()
        {
            columns[index] =
                Rect::from_min_size(pos2(x, table.top()), vec2(column_width, HEADER_H));
            x += column_width;
        }
        for (index, header) in headers.into_iter().enumerate() {
            if index > 0 {
                ui.painter().vline(
                    columns[index].left(),
                    (table.top() + 4.0)..=(table.bottom() - 4.0),
                    Stroke::new(1.0_f32, with_alpha(pal.border, 0.7)),
                );
            }
            text_in(
                ui.painter(),
                columns[index].shrink2(vec2(12.0, 0.0)),
                header,
                font(11.0),
                pal.text_secondary,
                Align2::LEFT_CENTER,
            );
        }
        hint(
            ui,
            Rect::from_min_size(table.min, vec2(table.width(), HEADER_H)),
            "",
            pal,
        );
        let list = Rect::from_min_max(
            pos2(table.left() + 1.0, table.top() + HEADER_H),
            pos2(table.right() - 1.0, table.bottom() - 1.0),
        );
        ui.painter().rect_filled(list, 8.0, pal.card);
        let mut row_area = child(ui, list);
        let mut reopen: Option<String> = None;
        let mut select: Option<String> = None;
        let has_rows = !snapshots.is_empty();
        scroll_area(&mut row_area, "sessions-list", |ui| {
            let origin = ui.cursor().min;
            for (index, session) in snapshots.iter().enumerate() {
                let row = Rect::from_min_size(
                    origin + vec2(0.0, index as f32 * ROW_H),
                    vec2(list.width(), ROW_H),
                );
                let id = ui.id().with(("session-row", &session.id));
                let response = ui.interact(row, id, Sense::click());
                let is_selected = selected_id == Some(session.id.as_str());
                if is_selected {
                    rounded(ui.painter(), row, 6.0, pal.selection_soft);
                } else if response.hovered() {
                    rounded(ui.painter(), row, 6.0, pal.hover);
                }
                if clicked_in_place(&response) {
                    select = Some(session.id.clone());
                    if response.double_clicked() {
                        reopen = Some(session.id.clone());
                    }
                }
                let (player, buffer) = self.session_labels(session);
                let cell = |i: usize| {
                    Rect::from_min_size(
                        pos2(columns[i].left() + 12.0, row.top()),
                        vec2(columns[i].width() - 20.0, ROW_H),
                    )
                };
                let top = |i| Rect::from_min_max(cell(i).min, cell(i).right_center());
                let bottom = |i| Rect::from_min_max(cell(i).left_center(), cell(i).max);
                let room = format!(
                    "{} · {}",
                    session.target.platform.label(),
                    session.target.room
                );
                response.on_hover_text(format!("{}\n{room}", session.title));
                text_in(
                    ui.painter(),
                    top(0),
                    &session.title,
                    bold(12.0),
                    pal.text,
                    Align2::LEFT_BOTTOM,
                );
                text_in(
                    ui.painter(),
                    bottom(0),
                    room,
                    font(10.5),
                    pal.text_secondary,
                    Align2::LEFT_TOP,
                );
                let state_color = match session.phase {
                    SessionPhase::Playing => pal.success,
                    SessionPhase::Failed | SessionPhase::Interrupted => pal.danger,
                    _ => pal.text_secondary,
                };
                text_in(
                    ui.painter(),
                    top(2),
                    session.phase.label(),
                    body_font.clone(),
                    state_color,
                    Align2::LEFT_BOTTOM,
                );
                text_in(
                    ui.painter(),
                    bottom(2),
                    session.room_state.label(),
                    font(10.5),
                    pal.text_secondary,
                    Align2::LEFT_TOP,
                );
                for (i, label) in [
                    (1, player.to_string()),
                    (3, quality_label(session.target.quality).to_owned()),
                    (4, buffer.to_owned()),
                ] {
                    text_in(
                        ui.painter(),
                        cell(i),
                        label,
                        body_font.clone(),
                        pal.text_secondary,
                        Align2::LEFT_CENTER,
                    );
                }
            }
            if !has_rows {
                let empty = Rect::from_min_size(
                    origin + vec2(8.0, 60.0),
                    vec2((list.width() - 16.0).max(80.0), 96.0),
                );
                rounded(ui.painter(), empty, 6.0, pal.surface);
                text_in(
                    ui.painter(),
                    Rect::from_min_size(empty.min + vec2(0.0, 26.0), vec2(empty.width(), 22.0)),
                    "暂无观看会话",
                    font(13.0),
                    pal.text_secondary,
                    Align2::CENTER_CENTER,
                );
                text_in(
                    ui.painter(),
                    Rect::from_min_size(empty.min + vec2(0.0, 50.0), vec2(empty.width(), 22.0)),
                    "打开一个房间后，这里会显示会话记录。",
                    font(13.0),
                    pal.text_secondary,
                    Align2::CENTER_CENTER,
                );
            }
            let content = (snapshots.len() as f32 * ROW_H).max(1.0);
            ui.allocate_space(vec2(list.width(), content));
        });
        if let Some(id) = select {
            self.session_selected = Some(id);
        }
        if let Some(id) = reopen {
            self.reopen_session(&id, context);
        }
    }
}

/// Only typed counters reach the page/log, never media addresses or player arguments.
fn sync_diagnostics(relay: &crate::playback::RelayTelemetry) -> String {
    let delta = |value: Option<i64>| {
        value
            .map(|v| format!("{v}ms"))
            .unwrap_or_else(|| "未知".into())
    };
    format!(
        "时钟：跳变{} · 代际{} · 丢弃旧包{} · 修正{}ms · 视频减音频（输入{} / 输出{}） · 时钟用尽{} · 线路拒绝{}",
        relay.timeline_jumps,
        relay.timeline_epochs,
        relay.timeline_discarded_tags,
        relay.clock_shift_ms,
        delta(relay.av_delta_in_ms),
        delta(relay.av_delta_out_ms),
        relay.timeline_exhausted,
        relay.policy_rejections
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternative_is_local_to_the_original_room_and_does_not_overwrite_preferences() {
        let mut launch = SessionLaunch {
            player: Player::Mpv,
            settings: Settings::default(),
        };
        launch.settings.playback.relay_bili = true;
        launch.settings.playback.buffer_mode = BufferMode::FollowLive;
        launch.settings.playback.economical_render = true;
        let direct = alternative_launch(&launch, Platform::Bili, true);
        assert_eq!(direct.player, Player::Mpv);
        assert!(!direct.settings.playback.relay_bili);
        assert!(launch.settings.playback.relay_bili);
        assert_eq!(
            alternative_launch(&launch, Platform::Huya, true).settings,
            launch.settings
        );
        let pot = alternative_launch(&launch, Platform::Bili, false);
        assert_eq!(pot.player, Player::PotPlayer);
        assert_eq!(pot.settings.playback.buffer_mode, BufferMode::LowLatency);
        assert!(!pot.settings.playback.economical_render);
        assert_eq!(launch.settings.playback.buffer_mode, BufferMode::FollowLive);
        assert!(launch.settings.playback.economical_render);
    }

    fn synthetic_session(id: &str) -> SessionSnapshot {
        let now = Timestamp::now();
        SessionSnapshot {
            id: id.into(),
            target: Target::new(Platform::Bili, id).unwrap(),
            player: Player::Mpv,
            title: format!("合成会话 {id}"),
            player_pid: None,
            phase: SessionPhase::Playing,
            error: None,
            potplayer_style_fell_back: false,
            started_at: now,
            updated_at: now,
            ended_at: None,
            room_state: crate::sessions::SessionRoomState::Live,
            room_note: String::new(),
            room_observed_at: Some(now),
            relay: None,
        }
    }

    #[test]
    fn session_feedback_allows_only_typed_labels_and_counters() {
        let mut row = synthetic_session("987654321");
        row.title = "Private title".into();
        row.room_note = "private-room-note".into();
        row.error = Some("https://example.invalid/private-error".into());
        let text = safe_summary(&row);
        assert!(text.contains(env!("CARGO_PKG_VERSION")) && text.contains("会话异常"));
        for secret in [
            "987654321",
            "Private title",
            "private-room-note",
            "https",
            "private-error",
        ] {
            assert!(!text.contains(secret));
        }
    }

    #[test]
    fn duplicate_room_retries_and_detached_players_do_not_hide_active_streams() {
        let active = synthetic_session("111");
        let mut failed = active.clone();
        failed.id = "failed".into();
        failed.phase = SessionPhase::Failed;
        let mut detached = active.clone();
        detached.id = "detached".into();
        detached.phase = SessionPhase::Detached;
        let mut queued = synthetic_session("222");
        queued.phase = SessionPhase::Queued;
        let mut stopped = synthetic_session("333");
        stopped.phase = SessionPhase::Stopped;
        let rows = home_sessions(vec![failed, stopped, queued, detached, active]);
        assert_eq!(
            rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            ["111", "222", "333"]
        );
    }

    #[test]
    fn narrow_session_table_shows_full_phase_buffer_and_quality_at_multiple_dpis() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        let mut rows = [synthetic_session("111"), synthetic_session("222")];
        rows[0].phase = SessionPhase::Detached;
        rows[0].target.quality = Quality::Best;
        rows[1].phase = SessionPhase::WaitingVerification;
        rows[1].player = Player::PotPlayer;
        let table = Rect::from_min_size(pos2(10.0, 10.0), vec2(530.0, 180.0));
        for pixels_per_point in [1.0, 1.5, 2.0] {
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, MIN_SIZE.into())),
                ..Default::default()
            };
            raw.viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(pixels_per_point);
            let output = ctx.run_ui(raw, |ui| {
                app.session_table(ui, table, &ctx, &app.palette(), &rows, None)
            });
            for expected in [
                "已切换媒体",
                "等待网页验证",
                "potplayer",
                "播放器默认",
                "缓冲待确认",
                quality_label(Quality::Best),
            ] {
                assert!(
                    output.shapes.iter().any(|shape| {
                        matches!(&shape.shape, egui::epaint::Shape::Text(text)
                        if text.galley.text() == expected
                            && text.galley.size().x <= shape.clip_rect.width() + 0.5
                            && shape.clip_rect.height() > 0.0)
                    }),
                    "clipped {expected} at {pixels_per_point}×"
                );
            }
        }
    }

    #[test]
    fn session_selection_ignores_moved_rows_until_a_new_press() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        let mut rows = [synthetic_session("111"), synthetic_session("222")];
        let table = Rect::from_min_size(pos2(10.0, 10.0), vec2(840.0, 240.0));
        let pos = table.min + vec2(40.0, HEADER_H + ROW_H * 0.5);
        for (step, pressed) in [None, Some(true), Some(false), Some(true), Some(false)]
            .into_iter()
            .enumerate()
        {
            if step == 2 {
                rows.swap(0, 1);
            }
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, DESIGN_SIZE.into())),
                time: Some(step as f64 * 0.3),
                ..Default::default()
            };
            if let Some(pressed) = pressed {
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: Default::default(),
                });
            }
            let _ = ctx.run_ui(raw, |ui| {
                app.session_table(ui, table, &ctx, &app.palette(), &rows, None)
            });
            if step == 2 {
                assert!(
                    app.session_selected.is_none(),
                    "release over another session must be ignored"
                );
            }
        }
        assert_eq!(app.session_selected.as_deref(), Some("222"));
    }
}
