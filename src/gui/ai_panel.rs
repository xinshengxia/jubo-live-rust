use super::*;
impl Launcher {
    fn clear_ai_key_field(&mut self) {
        self.ai_key_visible = false;
        std::mem::take(&mut self.ai_key_input).into_bytes().fill(0);
        // Reset undo history too. Clearing the bound String alone would still
        // allow the old input to be restored in a newly opened dialog.
        egui::TextEdit::store_state(
            &self.gui_context,
            egui::Id::new("lookup-ai-key-input"),
            Default::default(),
        );
    }

    pub(super) fn close_ai_settings(&mut self) {
        if self.ai_settings_open {
            self.clear_ai_key_field();
        }
        self.ai_settings_open = false;
        self.ai_action_pending = false;
        self.ai_dialog_message = None;
    }

    /// DeepSeek settings dialog, opened by the "DeepSeek 设置" action and by the
    /// "填写 API Key" hint in the AI research section.
    ///
    /// The form is a window instead of an inline block: the API Key input then
    /// stays visible no matter where the scrollable lookup page currently is,
    /// and it gets an explicit label instead of a bare hint-text line.
    pub(super) fn ai_settings_dialog(&mut self, context: &egui::Context) {
        if !self.ai_settings_open {
            return;
        }
        let mut close = false;
        let mut open = true;
        egui::Window::new("DeepSeek AI 设置")
            .id(egui::Id::new("lookup-ai-settings"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_width(600.0)
            .show(context, |ui| {
                ui.set_min_width(540.0);
                ui.label(RichText::new("AI 搜索（可选）").size(18.0).strong());
                ui.label("仅使用你在本程序配置的 DeepSeek API Key，Windows DPAPI 加密保存。不会读取原版、DSH 或浏览器中的密钥。");
                if let Some(error) = &self.snapshot.ai_error {
                    ui.colored_label(Color32::LIGHT_RED, error);
                }
                if let Some((message, error)) = &self.ai_dialog_message {
                    ui.colored_label(
                        if *error {
                            Color32::LIGHT_RED
                        } else {
                            Color32::from_rgb(0x7E, 0xC9, 0x91)
                        },
                        message,
                    );
                }
                ui.label(if self.snapshot.ai_config.is_some() {
                    "密钥已保存。只有主动点击 AI 搜索才会发送请求。"
                } else {
                    "尚未配置：在下方填入自己的 API Key；普通平台搜索不受影响。"
                });
                ui.add_space(4.0);
                path_field(ui, "模型", &mut self.ai_model, "deepseek-flash");
                ui.add(
                    egui::Slider::new(&mut self.ai_max_tokens, 512..=8192).text("输出上限（tokens）"),
                );
                ui.add_space(4.0);
                ui.label(RichText::new("DeepSeek API Key").strong());
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 64.0).max(200.0);
                    ui.add_sized(
                        [width, 36.0],
                        egui::TextEdit::singleline(&mut self.ai_key_input)
                            .id(egui::Id::new("lookup-ai-key-input"))
                            .password(!self.ai_key_visible)
                            .hint_text("在此粘贴 sk-… 密钥；留空表示保留已保存的密钥"),
                    );
                    let toggle = if self.ai_key_visible { "隐藏" } else { "显示" };
                    if ui
                        .add_sized([56.0, 36.0], egui::Button::new(toggle))
                        .clicked()
                    {
                        self.ai_key_visible = !self.ai_key_visible;
                    }
                });
                ui.label(
                    RichText::new(
                        "密钥只写入本程序数据目录；留空保存不会覆盖已保存的密钥。获取密钥：https://platform.deepseek.com/api_keys",
                    )
                    .small()
                    .weak(),
                );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            self.storage_pending == 0,
                            primary_button("加密保存 AI 设置"),
                        )
                        .clicked()
                    {
                        let config = crate::ai::AiConfig {
                            model: self.ai_model.trim().into(),
                            max_tokens: self.ai_max_tokens,
                        };
                        let key = std::mem::take(&mut self.ai_key_input);
                        self.clear_ai_key_field();
                        self.ai_dialog_message = None;
                        self.ai_action_pending = true;
                        if !self.send_store(StoreAction::SaveAi(config, key)) {
                            // The store worker is gone; surface that failure in
                            // the dialog as well as on the footer.
                            self.ai_action_pending = false;
                            self.ai_dialog_message = Some((self.status.clone(), true));
                        }
                    }
                    if ui
                        .add_enabled(
                            self.storage_pending == 0 && self.snapshot.ai_config.is_some(),
                            egui::Button::new("清除本程序 AI 密钥"),
                        )
                        .clicked()
                    {
                        self.ai_dialog_message = None;
                        self.ai_action_pending = true;
                        self.clear_ai_key_field();
                        if !self.send_store(StoreAction::ClearAi) {
                            self.ai_action_pending = false;
                            self.ai_dialog_message = Some((self.status.clone(), true));
                        }
                    }
                    if ui.button("打开 DeepSeek 开放平台").clicked() {
                        self.open_external_url("https://platform.deepseek.com/api_keys");
                    }
                    if ui.button("关闭").clicked() {
                        close = true;
                    }
                });
                if self.ai_action_pending {
                    ui.label(RichText::new("正在更新 AI 设置…").small().weak());
                }
                if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
            });
        if close || !open {
            self.close_ai_settings();
        }
    }
    pub(super) fn start_ai(&mut self, context: &egui::Context, optimize: bool) {
        if self.ai_busy {
            return;
        }
        if self.snapshot.ai_config.is_none() {
            // Opening the dialog is the useful next step; a footer-only error
            // left the user without a visible place to paste the key.
            self.ai_settings_open = true;
            self.set_status("请先在“DeepSeek AI 设置”里填写自己的 API Key。", true);
            return;
        }
        let query = crate::search::SearchQuery::new(
            &self.search_input,
            &self.search_game,
            &self.search_identity,
            &self.search_alias,
        )
        .text();
        if query.is_empty() {
            self.set_status("请输入研究的主播昵称。", true);
            return;
        }
        self.cancel_search();
        self.search_has_more = false;
        self.ai_busy = true;
        let cancel = login::Cancellation::new();
        self.ai_cancel = Some(cancel.clone());
        let id = self.search_generation;
        let existing = if optimize {
            self.search_results
                .iter()
                .filter(|row| row.provider != "local")
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let vault = crate::ai::AiVault::new(self.snapshot.root.join("ai"));
        let sender = self.event_sender.clone();
        let context = context.clone();
        self.set_status("正在请求 DeepSeek 原生联网研究，普通平台结果会保留…", false);
        thread::spawn(move || {
            let result = vault
                .research(&query, &existing, optimize, &cancel)
                .map_err(|e| e.to_string());
            let _ = sender.send(Event::Ai {
                id,
                optimize,
                result,
            });
            context.request_repaint();
        });
    }
    /// The production AI research section rendered by the "查找主播" page:
    /// research actions, the paid-request disclosure and the persistent result
    /// (summary, usage, cited sources and candidates with a select-and-verify
    /// action). External links never reach the OS shell directly; they go through
    /// the validated open_external_url path.
    pub(super) fn ai_controls(&mut self, ui: &mut egui::Ui, context: &egui::Context) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !self.ai_busy && !self.search_results.is_empty(),
                    egui::Button::new("AI 优化现有结果"),
                )
                .clicked()
            {
                self.start_ai(context, true);
            }
            if ui
                .add_enabled(!self.ai_busy, egui::Button::new("AI 重新搜索"))
                .clicked()
            {
                self.start_ai(context, false);
            }
            if self.ai_busy {
                ui.spinner();
                if ui.button("取消 AI 等待").clicked() {
                    // Releasing the busy flag immediately also invalidates the
                    // in-flight request (cancel_search bumps the generation), so
                    // a late paid response can never repopulate a stale query.
                    self.cancel_search();
                    self.set_status("已请求取消；已发出的服务请求可能仍会计费。", false);
                }
                // Spinner animation is the only reason this section repaints
                // while a request is outstanding.
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
            if self.snapshot.ai_config.is_none() {
                // Keep the hint on the action row so the section keeps its
                // fixed height instead of clipping the disclosure line below.
                ui.label(
                    RichText::new("未配置 API Key")
                        .small()
                        .color(Color32::from_rgb(0xF4, 0x89, 0x43)),
                );
                if ui.button("填写 API Key").clicked() {
                    self.ai_settings_open = true;
                }
            }
        });
        ui.label(RichText::new("点击 AI 会将查询及线索发送给 DeepSeek，优化时还会发送公开候选。按你的接口账户计费，不发送平台 Cookie，不自动收藏或播放。").small().weak());
        match self.ai_result.clone() {
            Some(result) => {
                ui.separator();
                ui.label(RichText::new(&result.summary).small());
                ui.label(
                    RichText::new(format!(
                        "用量：输入 {} / 输出 {} tokens · {} 条可追溯来源",
                        result.input_tokens,
                        result.output_tokens,
                        result.sources.len()
                    ))
                    .small()
                    .weak(),
                );
                if !result.sources.is_empty() {
                    ui.label(
                        RichText::new("可追溯来源（点击经系统浏览器打开）：")
                            .small()
                            .strong(),
                    );
                    for source in &result.sources {
                        if ui
                            .button(format!("打开来源 · {}", source.title))
                            .on_hover_text(&source.url)
                            .clicked()
                        {
                            self.open_external_url(&source.url);
                        }
                    }
                }
                if result.candidates.is_empty() {
                    ui.label(
                        RichText::new("本次没有返回可核验的新候选；原平台结果已保留。").small(),
                    );
                } else {
                    ui.label(
                        RichText::new(format!("研究候选（{}）：", result.candidates.len()))
                            .small()
                            .strong(),
                    );
                    for candidate in &result.candidates {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} · {} · {}",
                                    candidate.platform.label(),
                                    candidate.name,
                                    if candidate.room.is_empty() {
                                        "房间待解析".to_owned()
                                    } else {
                                        format!("房间 {}", candidate.room)
                                    }
                                ))
                                .small(),
                            );
                            if ui
                                .add_enabled(
                                    !self.verification_pending,
                                    egui::Button::new("选中并核验"),
                                )
                                .clicked()
                            {
                                self.select_and_verify_ai_candidate(candidate, context);
                            }
                        });
                    }
                }
                if !result.terms.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for term in &result.terms {
                            if ui.button(format!("用线索“{term}”查询")).clicked() {
                                self.lookup_input_changed();
                                self.search_input = term.clone();
                                self.start_search(context, false);
                            }
                        }
                    });
                }
            }
            None => {
                ui.label(
                    RichText::new(if self.ai_busy {
                        "正在研究；已有平台结果会保留。"
                    } else {
                        "尚无 AI 研究结果。普通平台查询不会调用 AI；点击上方按钮才会发送请求。"
                    })
                    .small()
                    .weak(),
                );
            }
        }
    }

    /// Select the matching visible row (AI re-search results become the visible
    /// list) and start the same platform verification a native search row uses,
    /// so the verified-at add gate is reached by exactly one path.
    fn select_and_verify_ai_candidate(
        &mut self,
        candidate: &platforms::LookupCandidate,
        context: &egui::Context,
    ) {
        let position = self.search_results.iter().position(|row| row == candidate);
        if let Some(index) = position {
            self.select_lookup_candidate(index);
            self.lookup_filter = None;
            self.start_verification(candidate.clone(), context);
        } else {
            self.set_status("候选已变化，请从当前结果中选择账号核验。", true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_ai_candidate_does_not_start_verification_or_change_the_launch_draft() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        app.room_input = "456".into();
        app.show_page(Page::Lookup);
        let candidate = platforms::LookupCandidate {
            name: "合成主播".into(),
            platform: Platform::Bili,
            room: "123".into(),
            account_id: Some("111".into()),
            ..Default::default()
        };
        app.search_results = vec![platforms::LookupCandidate {
            account_id: Some("222".into()),
            ..candidate.clone()
        }];
        app.select_and_verify_ai_candidate(&candidate, &ctx);
        assert!(!app.verification_pending && app.lookup_selected.is_none());
        assert!(app.status_error && app.status.contains("候选已变化"));
        app.show_page(Page::Favorites);
        assert_eq!(app.current_target().unwrap().room, "456");
    }
}
