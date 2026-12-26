//! 账号与登录 page: the four platform cards in a 2x2 grid
//! (BuildAccounts in livehub-workbench-data.cs), each with the Cookie status tag,
//! the health summary, a reason line and four ghost actions.

use super::*;
use crate::login::{self, HealthState};

const CARD_H: f32 = 141.0;
const CARD_GAP: f32 = 12.0;
const TAG_W: f32 = 84.0;
const TAG_H: f32 = 24.0;

fn account_action_rects(card: Rect, pad: f32, label_width: f32) -> [Rect; 4] {
    let inner = card.width() - 2.0 * pad;
    let columns = if inner / 4.0 - 6.0 >= label_width + 1.0 {
        4
    } else {
        2
    };
    let step = inner / columns as f32;
    let (top, height) = if columns == 4 {
        (94.0, 24.0)
    } else {
        (90.0, 23.0)
    };
    std::array::from_fn(|i| {
        Rect::from_min_size(
            card.min
                + vec2(
                    pad + (i % columns) as f32 * step,
                    top + (i / columns) as f32 * 25.0,
                ),
            vec2(step - 6.0, height),
        )
    })
}

impl Launcher {
    pub(super) fn accounts_workbench_page(
        &mut self,
        ui: &mut Ui,
        host: Rect,
        context: &egui::Context,
    ) {
        let mut area = child(ui, host);
        scroll_area(&mut area, "accounts-page-scroll", |ui| {
            let origin = ui.cursor().min;
            let content =
                Rect::from_min_size(origin, vec2(ui.available_width().max(200.0), host.height()));
            self.accounts_workbench_body(ui, content, context);
        });
    }

    fn accounts_workbench_body(&mut self, ui: &mut Ui, host: Rect, context: &egui::Context) {
        let pal = self.palette();
        if let Some(image) = self.login_image.take() {
            self.login_qr = Some(context.load_texture(
                "bilibili-login-qr",
                image,
                egui::TextureOptions::NEAREST,
            ));
        }
        let width = host.width();
        // ---- toolbar -----------------------------------------------------
        text_in(
            ui.painter(),
            Rect::from_min_size(host.min, vec2(120.0, 32.0)),
            "四平台账号",
            bold(14.0),
            pal.text,
            Align2::LEFT_CENTER,
        );
        let check_all = Rect::from_min_size(host.min + vec2(128.0, 0.0), vec2(101.0, 32.0));
        if button(
            ui,
            check_all,
            "检测全部平台",
            Btn::Secondary,
            &pal,
            !self.health_busy && !self.login_busy,
        )
        .clicked()
        {
            self.request_all_login_checks(health_now());
        }
        // ---- 2x2 platform cards -----------------------------------------
        let grid_top = 43.0;
        let card_width = ((width - CARD_GAP) / 2.0).max(200.0);
        let now = health_now();
        let mut reveal_details = false;
        let mut reveal_logout = false;
        for (index, platform) in Platform::ALL.into_iter().enumerate() {
            let column = index % 2;
            let row = index / 2;
            let card = Rect::from_min_size(
                host.min
                    + vec2(
                        column as f32 * (card_width + CARD_GAP),
                        grid_top + row as f32 * (CARD_H + CARD_GAP),
                    ),
                vec2(card_width, CARD_H),
            );
            rounded(ui.painter(), card, 10.0, pal.card);
            rounded_stroke(ui.painter(), card, 10.0, Stroke::new(1.0_f32, pal.border));
            let pad = 14.0;
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    card.min + vec2(pad, 8.0),
                    vec2(card_width - pad * 2.0, 31.5),
                ),
                platform.label(),
                bold(15.0),
                pal.text,
                Align2::LEFT_CENTER,
            );
            let tag = Rect::from_min_size(
                pos2(card.right() - pad - TAG_W, card.top() + 10.5),
                vec2(TAG_W, TAG_H),
            );
            rounded(ui.painter(), tag, 6.0, Color32::TRANSPARENT);
            rounded_stroke(ui.painter(), tag, 6.0, Stroke::new(1.0_f32, pal.border));
            text_in(
                ui.painter(),
                tag,
                "Cookie 状态",
                font(11.0),
                pal.text_secondary,
                Align2::CENTER_CENTER,
            );
            let (summary, summary_color, reason) = self.account_summary(platform, now, &pal);
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    card.min + vec2(pad, 34.5),
                    vec2(card_width - pad * 2.0, 19.0),
                ),
                &summary,
                font(12.0),
                summary_color,
                Align2::LEFT_CENTER,
            );
            let check_line = format!(
                "最近检测：{}",
                self.login_health
                    .get(&platform)
                    .map(|health| login::time_text(health.checked_at))
                    .unwrap_or_else(|| "尚未在线验证".to_owned())
            );
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    card.min + vec2(pad, 53.5),
                    vec2(card_width - pad * 2.0, 17.0),
                ),
                &check_line,
                font(12.0),
                summary_color,
                Align2::LEFT_CENTER,
            );
            text_in(
                ui.painter(),
                Rect::from_min_size(
                    card.min + vec2(pad, 72.0),
                    vec2(card_width - pad * 2.0, 16.5),
                ),
                &reason,
                font(11.0),
                pal.text_secondary,
                Align2::LEFT_CENTER,
            );
            let delay = self.manual_check_delay(platform, now);
            let check_label = if delay == 0 {
                "检测登录".to_owned()
            } else {
                context.request_repaint_after(std::time::Duration::from_secs(1));
                format!("{delay}秒后")
            };
            let actions = [
                match platform {
                    Platform::Bili => "扫码登录",
                    Platform::Douyin => "网页验证",
                    Platform::Huya | Platform::Douyu => "网页登录",
                },
                check_label.as_str(),
                "状态详情",
                "退出登录",
            ];
            let action_font = font(12.0);
            let label_width = actions
                .iter()
                .map(|label| measure(ui.painter(), label, &action_font))
                .fold(0.0, f32::max);
            let slots = account_action_rects(card, pad, label_width);
            for (action_index, &label) in actions.iter().enumerate() {
                let rect = slots[action_index];
                let id = ui
                    .id()
                    .with(("account-action", platform.to_string(), action_index));
                let enabled = action_index == 2
                    || (!self.account_exit_pending.contains(&platform)
                        && (action_index == 3 || !self.login_busy));
                let sense = if enabled {
                    Sense::click()
                } else {
                    Sense::hover()
                };
                let response = ui.interact(rect, id, sense);
                response.widget_info(|| {
                    WidgetInfo::labeled(
                        WidgetType::Button,
                        enabled,
                        if action_index == 1 && delay > 0 {
                            format!("{} · {delay} 秒后可再次检测登录", platform.label())
                        } else {
                            format!("{} · {label}", platform.label())
                        },
                    )
                });
                if response.hovered() {
                    rounded(ui.painter(), rect, 6.0, pal.hover);
                }
                let color = if !enabled {
                    pal.text_disabled
                } else if action_index == 3 {
                    pal.danger
                } else {
                    pal.text
                };
                text_in(
                    ui.painter(),
                    rect,
                    label,
                    action_font.clone(),
                    color,
                    Align2::CENTER_CENTER,
                );
                focus_outline(ui, &response, 6.0, &pal);
                if action_index < 2 && self.login_busy {
                    response
                        .clone()
                        .on_hover_text("请先完成或取消当前登录操作。");
                } else if action_index == 1 && delay > 0 {
                    response
                        .clone()
                        .on_hover_text(format!("{delay} 秒后可再次检测登录。"));
                }
                if response.clicked() {
                    // Inspecting another platform or opening a confirmation is
                    // not a request to cancel an active login or change rooms.
                    self.logout_confirm = None;
                    match action_index {
                        0 | 1 => {
                            let action = match (action_index, platform) {
                                (1, _) => LoginAction::Check,
                                (_, Platform::Bili) => LoginAction::BiliQr,
                                (_, Platform::Douyin) => LoginAction::DouyinLogin,
                                (_, Platform::Huya | Platform::Douyu) => LoginAction::Browser,
                            };
                            self.start_login(context, platform, action);
                        }
                        2 => {
                            self.account_details = Some(platform);
                            reveal_details = true;
                            self.set_status(
                                format!("{} · 已显示状态详情（见卡片下方说明）", platform.label()),
                                false,
                            );
                        }
                        _ => {
                            self.logout_confirm = Some(platform);
                            reveal_logout = true;
                        }
                    }
                }
            }
        }
        // ---- bottom note --------------------------------------------------
        let note_top = grid_top + CARD_H * 2.0 + CARD_GAP + 12.0;
        let note = ui.painter().layout(
            "无需预先登录四平台。本地收藏、历史独立保存。网页完成后仍需应用核验并保存，登录不改变平台权限限制。".to_owned(),
            font(11.0), pal.text_secondary, width,
        );
        let mut y = note_top + note.size().y.max(19.0) + 7.0;
        ui.painter()
            .galley(host.min + vec2(0.0, note_top), note, pal.text_secondary);
        // ---- logout confirmation (when requested) -------------------------
        if let Some(platform) = self.logout_confirm {
            let warning = ui.painter().layout(
                format!(
                    "退出 {} 并清除该平台 Cookie 与独立登录资料？现有播放和弹幕会话需自行关闭。",
                    platform.label()
                ),
                font(12.0),
                pal.text,
                (width - 226.0).max(1.0),
            );
            let dialog = Rect::from_min_size(
                host.min + vec2(0.0, y),
                vec2(width, (warning.size().y + 16.0).max(48.0)),
            );
            if reveal_logout {
                ui.scroll_to_rect(dialog, None);
            }
            rounded(ui.painter(), dialog, 8.0, pal.card);
            rounded_stroke(ui.painter(), dialog, 8.0, Stroke::new(1.0_f32, pal.border));
            ui.painter().galley(
                pos2(
                    dialog.left() + 14.0,
                    dialog.center().y - warning.size().y * 0.5,
                ),
                warning,
                pal.text,
            );
            let cancel = Rect::from_min_size(
                pos2(dialog.right() - 14.0 - 88.0, dialog.center().y - 16.0),
                vec2(88.0, 32.0),
            );
            let confirm = Rect::from_min_size(
                pos2(cancel.left() - 8.0 - 88.0, cancel.top()),
                vec2(88.0, 32.0),
            );
            if button(ui, cancel, "取消", Btn::Secondary, &pal, true).clicked()
                || ui.input(|input| input.key_pressed(egui::Key::Escape))
            {
                self.logout_confirm = None;
            }
            if button(ui, confirm, "确认退出", Btn::Primary, &pal, true).clicked()
                && self.logout_confirm == Some(platform)
                && self.send_store(StoreAction::AccountLogout(platform))
            {
                self.logout_confirm = None;
                self.set_status(
                    format!("已请求清除 {} 的登录凭据与独立资料目录。", platform.label()),
                    false,
                );
            }
            y += dialog.height() + 8.0;
        }
        // ---- Rust extras: login activity, QR and status details -----------
        let show_activity =
            self.login_busy || self.login_qr.is_some() || !self.login_message.is_empty();
        if show_activity {
            let panel_height = if self.login_qr.is_some() {
                176.0
            } else if self.login_busy {
                108.0
            } else {
                88.0
            };
            let panel = Rect::from_min_size(host.min + vec2(0.0, y), vec2(width, panel_height));
            rounded(ui.painter(), panel, 10.0, pal.card);
            rounded_stroke(ui.painter(), panel, 10.0, Stroke::new(1.0_f32, pal.border));
            if let Some(texture) = &self.login_qr {
                let qr_rect = Rect::from_min_size(panel.min + vec2(16.0, 16.0), Vec2::splat(144.0));
                ui.painter().image(
                    texture.id(),
                    qr_rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            let text_left = if self.login_qr.is_some() { 176.0 } else { 16.0 };
            wrap_text(
                ui.painter(),
                Rect::from_min_size(
                    panel.min + vec2(text_left, 16.0),
                    vec2(
                        panel.width() - text_left - if self.login_busy { 244.0 } else { 16.0 },
                        panel_height - 28.0,
                    ),
                ),
                &self.login_message,
                font(12.0),
                pal.text_secondary,
            );
            if self.login_busy {
                let capture = Rect::from_min_size(
                    pos2(panel.right() - 16.0 - 220.0, panel.top() + 16.0),
                    vec2(220.0, 34.0),
                );
                let action = self.login_active.map(|(_, action)| action);
                if action.is_some_and(LoginAction::allows_capture)
                    && button(ui, capture, "立即重新检测", Btn::Secondary, &pal, true).clicked()
                {
                    self.login_capture.store(true, Ordering::Release);
                }
                let cancel = Rect::from_min_size(
                    pos2(panel.right() - 16.0 - 220.0, panel.top() + 58.0),
                    vec2(220.0, 34.0),
                );
                let cancel_label = action.map_or("取消", LoginAction::cancel_label);
                if button(ui, cancel, cancel_label, Btn::Secondary, &pal, true).clicked() {
                    self.cancel_login();
                }
            }
            y += panel_height + 10.0;
        }
        if let Some(platform) = self.account_details {
            let detail = match self.login_health.get(&platform) {
                Some(health) => health.detail_text(now),
                None => self.observations.detail_text(platform, now),
            };
            let galley = ui
                .painter()
                .layout(detail, font(11.0), pal.text_secondary, width);
            let rect = Rect::from_min_size(host.min + vec2(0.0, y), galley.size());
            ui.painter().galley(rect.min, galley, pal.text_secondary);
            if reveal_details {
                ui.scroll_to_rect(rect, None);
            }
            y += rect.height();
        }
        ui.allocate_space(vec2(width, y + 16.0));
    }

    /// Current Cookie verdict + reason for one platform card.
    fn account_summary(
        &self,
        platform: Platform,
        now: u64,
        pal: &Pal,
    ) -> (String, Color32, String) {
        if self.account_exit_pending.contains(&platform) {
            return (
                format!("{}：正在退出…", platform.label()),
                pal.text_secondary,
                "正在清理该平台的登录凭据与独立资料。".to_owned(),
            );
        }
        if self.snapshot.credentials.imported_for(platform)
            && let Some(health) = self.login_health.get(&platform)
        {
            let color = match health.state {
                HealthState::Valid => {
                    if health.is_stale(now) {
                        pal.warning
                    } else {
                        pal.success
                    }
                }
                HealthState::Invalid | HealthState::Expired => pal.danger,
                HealthState::VerificationRequired | HealthState::NetworkUnknown => pal.warning,
                _ => pal.text_secondary,
            };
            return (
                format!("{} Cookie：{}", platform.label(), health.current_label(now)),
                color,
                health.current_reason(now),
            );
        }
        if self.snapshot.credentials.imported_for(platform) {
            (
                format!("{} Cookie：凭据已保存，尚未向平台确认", platform.label()),
                pal.text_secondary,
                "点「检测登录」向平台确认当前登录状态。".to_owned(),
            )
        } else {
            (
                format!("{} Cookie：未保存登录凭据", platform.label()),
                pal.text_secondary,
                "未保存本程序可用的登录凭据。".to_owned(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_actions_fit_at_the_minimum_window_and_largest_font() {
        let ctx = egui::Context::default();
        theme::install_preview_fonts(&ctx);
        let _ = ctx.run_ui(Default::default(), |ui| {
            let width = (MIN_SIZE[0] - SIDEBAR_W - 2.0 * CONTENT_PAD - CARD_GAP) / 2.0;
            let card = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, CARD_H));
            for percent in theme::UI_FONT_PERCENT_STEPS {
                let font = FontId::proportional(theme::scale_font_size(12.0, percent as f32));
                let label = measure(ui.painter(), "退出登录", &font);
                let slots = account_action_rects(card, 14.0, label);
                for (i, slot) in slots.iter().enumerate() {
                    assert!(
                        card.contains_rect(*slot) && slot.width() >= label && slot.top() > 88.5
                    );
                    assert!(slots[..i].iter().all(|other| !slot.intersects(*other)));
                }
            }
        });
    }

    #[test]
    fn only_a_polling_login_offers_manual_capture() {
        assert!(LoginAction::Browser.allows_capture());
        assert!(LoginAction::DouyinLogin.allows_capture());
        for action in [
            LoginAction::BiliQr,
            LoginAction::Check,
            LoginAction::WebAssist,
        ] {
            assert!(!action.allows_capture());
        }
        assert_eq!(LoginAction::Check.cancel_label(), "取消检测");
        assert_eq!(LoginAction::WebAssist.cancel_label(), "取消网页查询");
    }

    #[test]
    fn inspecting_another_account_keeps_login_active_and_displays_the_full_detail() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        app.show_page(Page::Accounts);
        let cancel = login::Cancellation::new();
        app.login_busy = true;
        app.login_active = Some((Platform::Bili, LoginAction::BiliQr));
        app.login_cancel = Some(cancel.clone());
        app.login_message = "合成操作进行中".into();
        let card_width = (DESIGN_SIZE[0] - SIDEBAR_W - 2.0 * CONTENT_PAD - CARD_GAP) / 2.0;
        let action_width = (card_width - 28.0) / 4.0;
        let x = SIDEBAR_W + CONTENT_PAD + card_width + CARD_GAP + 14.0;
        let y = CHROME_H + 50.0 + 43.0 + 94.0 + 12.0;
        let mut frame = 0;
        let mut draw = |app: &mut Launcher, click: Option<(f32, bool)>| {
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, DESIGN_SIZE.into())),
                time: Some(frame as f64 * 0.1),
                ..Default::default()
            };
            frame += 1;
            if let Some((action, pressed)) = click {
                let pos = pos2(x + action_width * (action + 0.5), y);
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                });
            }
            ctx.run_ui(raw, |ui| app.render(ui.ctx()))
        };
        let _ = draw(&mut app, None);
        let _ = draw(&mut app, Some((2.0, true)));
        let output = draw(&mut app, Some((2.0, false)));
        assert!(app.login_busy && !cancel.is_cancelled());
        assert_eq!(app.platform, Platform::Bili);
        assert_eq!(app.account_details, Some(Platform::Huya));
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::epaint::Shape::Text(text)
                if text.galley.text().starts_with("虎牙\n") && text.galley.text().contains("弹幕连接"))
        }));
        let _ = draw(&mut app, Some((3.0, true)));
        let _ = draw(&mut app, Some((3.0, false)));
        assert_eq!(app.logout_confirm, Some(Platform::Huya));
        assert!(app.login_busy && !cancel.is_cancelled());
        app.show_page(Page::Favorites);
        assert!(app.logout_confirm.is_none() && app.account_details.is_none());
        assert_eq!(app.storage_pending, 0);

        // A recently checked account takes the cooldown path without any network
        // access. Checking it must keep the room entry on the user's platform.
        app.cancel_login();
        app.show_page(Page::Accounts);
        app.health_attempts.insert(Platform::Huya, health_now());
        let _ = draw(&mut app, None);
        let _ = draw(&mut app, Some((1.0, true)));
        let _ = draw(&mut app, Some((1.0, false)));
        assert!(app.login_message.contains("刚刚检查过"));
        assert!(!app.login_busy);
        assert_eq!(app.platform, Platform::Bili);
    }
}
