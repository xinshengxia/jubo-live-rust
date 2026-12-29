//! Serial storage commands and their UI acknowledgements.
use super::*;

pub(super) fn spawn_store_worker(
    mut store: Store,
    receiver: Receiver<StoreAction>,
    sender: Sender<Event>,
    context: egui::Context,
) {
    thread::spawn(move || {
        while let Ok(action) = receiver.recv() {
            let ai_settings = matches!(&action, StoreAction::SaveAi(_, _) | StoreAction::ClearAi);
            let quiet = matches!(
                &action,
                StoreAction::RecordPlay(_, _)
                    | StoreAction::SaveDarkMode(_)
                    | StoreAction::PrepareFavoritesExport(_)
            );
            let resume_room = match &action {
                StoreAction::SavePlayerPath(_, _, id) => *id,
                _ => None,
            };
            let exiting = match &action {
                StoreAction::AccountLogout(platform) => Some(*platform),
                _ => None,
            };
            let mut removed = None;
            let mut export = None;
            let result: std::result::Result<String, String> = match action {
                StoreAction::PrepareFavoritesExport(path) => {
                    // Queue the read behind pending edits. The ordered snapshot
                    // below reaches the UI before the export callback, so no
                    // stale copy is taken while the save dialog is open.
                    export = Some(match store.reload() {
                        Ok(()) if !store.favorites().is_empty() => Event::FavoritesExportReady(path),
                        Ok(()) => Event::FavoritesExport(Err("当前收藏为空，未覆盖目标文件。".into())),
                        Err(error) => Event::FavoritesExport(Err(format!("读取最新收藏失败：{error:#}"))),
                    });
                    Ok(String::new())
                }
                StoreAction::AddFavorite(name, target) => store
                    .add_favorite(name, target)
                    .map(|_| "收藏已保存。".to_owned())
                    .map_err(|error| format!("保存收藏失败：{error:#}")),
                StoreAction::SaveRoom(edit) => {
                    let saved = store.save_room_profile(*edit)
                        .map_err(|error| format!("房间设置保存失败：{error:#}"));
                    let _ = sender.send(Event::RoomProfileSaved(saved.clone()));
                    saved.map(|_| "房间设置已保存，下次打开该房间时生效。".to_owned())
                }
                StoreAction::RemoveFavorite(entry) => match store.remove_favorite_if_unchanged(&entry) {
                    Ok(true) => {
                        removed = Some(entry);
                        Ok("已移除收藏。".into())
                    }
                    Ok(false) => Err("该收藏已变更或移除，已刷新列表，请核对后重试。".into()),
                    Err(error) => Err(format!("移除收藏失败：{error:#}")),
                },
                StoreAction::RestoreFavorite(entry) => match store.restore_favorite_if_absent(entry) {
                    Ok(true) => Ok("已撤销删除并恢复收藏。".into()),
                    Ok(false) => Ok("该房间已有收藏，已保留现有名称和画质。".into()),
                    Err(error) => Err(format!("恢复收藏失败：{error:#}")),
                },
                StoreAction::SaveMulti(group) => group.save(store.root())
                    .map(|()| format!("已保存 {} 场直播。下次在多看管理中打开。", group.rooms.len()))
                    .map_err(|_| "无法保存组合，原文件已保留。请检查数据目录或已有组合。".to_owned()),
                StoreAction::RecordPlay(name, target) => store
                    .record_play(name, target)
                    .map(|_| "播放历史已更新。".to_owned())
                    .map_err(|error| format!("更新播放历史失败：{error:#}")),
                StoreAction::SavePlayerPath(tool, path, _) => store
                    .save_tool_paths([(tool, path)])
                    .map(|_| "播放器路径已保存。下次播放使用新设置。".to_owned())
                    .map_err(|error| format!("保存设置失败：{error:#}")),
                StoreAction::SaveFont(key, percent) => store.save_launcher_font(key, percent)
                    .map(|_| "界面字体设置已保存，重启启动器后生效。".to_owned())
                    .map_err(|error| format!("保存字体失败：{error:#}")),
                StoreAction::SaveAutoStart(enabled) => store.save_auto_start(enabled)
                    .map(|_| "自动带起弹幕设置已保存。".to_owned())
                    .map_err(|error| format!("保存自动弹幕设置失败：{error:#}")),
                StoreAction::SaveDarkMode(dark) => store.save_dark_mode(dark)
                    .map(|_| "界面主题已保存。".to_owned())
                    .map_err(|error| format!("保存界面主题失败：{error:#}")),
                StoreAction::SaveScMode(mode) => store.save_sc_mode(mode)
                    .map(|_| "SC 显示模式已保存。".to_owned())
                    .map_err(|error| format!("保存 SC 显示模式失败：{error:#}")),
                StoreAction::SaveEnhancement(value) => store.save_enhancement(value)
                    .map(|_| "mpv 画质增强已保存。".to_owned())
                    .map_err(|error| format!("保存画质增强失败：{error:#}")),
                StoreAction::SavePlayback(change) => store
                    .save_playback_change(change)
                    .map(|()| "播放设置已保存，将用于新会话。".to_owned())
                    .map_err(|error| format!("播放设置保存失败：{error:#}")),
                StoreAction::SaveOverlay(settings) => store
                    .save_overlay_draft(settings)
                    .map(|_| "弹幕设置已保存。".to_owned())
                    .map_err(|error| format!("弹幕设置保存失败；仍使用已保存配置：{error:#}")),
                StoreAction::ReloadOverlay => store
                    .reload()
                    .map(|_| "已重新读取弹幕与 SC 设置。".to_owned())
                    .map_err(|error| format!("弹幕设置读取失败，已保留当前编辑。{error:#}")),
                StoreAction::Import(path, ImportKind::FavoritesOrExport) => read_import(&path)
                    .and_then(|json| store.preview_favorites(&json))
                    .map(|plan| {
                        export=Some(Event::ImportPreview(Box::new(plan)));
                        "请核对导入预览。".to_owned()
                    }).map_err(|error| format!("无法预览收藏：{error:#}")),
                StoreAction::Import(path, ImportKind::LegacyHistory) => read_import(&path)
                    .and_then(|json| store.import_legacy_history_json(&json))
                    .map(|summary| format!("新增历史 {}，跳过 {}。", summary.history_added, summary.history_skipped))
                    .map_err(|error| format!("历史导入失败：{error:#}")),
                StoreAction::CommitTransfer(plan, scope) => store.apply_favorites(*plan,scope)
                    .map(|s| format!("已导入。新增 {}，更新 {}，未改动或跳过 {}，新增历史 {}。",s.favorites_added,s.favorites_updated,s.favorites_skipped,s.history_added))
                    .map_err(|error|format!("导入失败：{error:#}")),
                StoreAction::ExportTransfer(path,scope) => store.export_transfer(scope)
                    .and_then(|text|crate::favorites_transfer::write_checked_export(store.root(), &path, &text))
                    .map(|_|"迁移文件已保存。请勿将收藏资料上传到公开位置。".to_owned())
                    .map_err(|error|format!("无法保存迁移文件：{error:#}")),
                StoreAction::CredentialImport(platform, path) => read_credential_text(&path)
                    .and_then(|text| {
                        let vault = CookieVault::open(store.root().join("credentials"))?;
                        vault.import(platform, &text)
                    })
                    .map(|()| {
                        format!(
                            "已导入 {} 凭据（Windows DPAPI 加密保存）。",
                            platform.label()
                        )
                    })
                    .map_err(|error| format!("导入凭据失败：{error:#}")),
                StoreAction::AccountLogout(platform) => (|| -> Result<String> {
                    let vault = CookieVault::open(store.root().join("credentials"))?;
                    vault.remove(platform)?;
                    let verification_retired = if platform == Platform::Douyin {
                        crate::douyin_guard::retire_logged_out_profile(&vault)?
                    } else {
                        true
                    };
                    let removed = crate::login::browser::remove_platform_profiles(
                        &store.root().join("browser-login"),
                        platform,
                    )?;
                    let name = platform.label();
                    if verification_retired {
                        Ok(format!("已退出 {name}，清理独立浏览器辅助资料目录 {removed} 个。"))
                    } else {
                        Ok(format!("已退出 {name}。验证资料正在使用，自动恢复旧登录已停用。稍后可重新退出以完成资料隔离。"))
                    }
                })().map_err(|error| format!("退出流程未全部完成：{error:#}")),
                StoreAction::SaveAi(config, mut key) => {
                    let result = crate::ai::AiVault::new(store.root().join("ai"))
                        .save(config, &key)
                        .map(|()| "AI设置已加密保存；尚未发送付费请求。".into())
                        .map_err(|e| e.to_string());
                    unsafe { key.as_bytes_mut().fill(0) };
                    result
                }
                StoreAction::ClearAi => crate::ai::AiVault::new(store.root().join("ai"))
                    .clear()
                    .map(|()| "本程序AI密钥已清除。".into())
                    .map_err(|e| e.to_string()),
                StoreAction::Refresh => store
                    .reload()
                    .map(|()| "已刷新数据与凭据状态。".to_owned())
                    .map_err(|e| format!("数据刷新失败：{e}")),
            };
            // Deliver form-specific feedback before the storage acknowledgement
            // unlocks the next save. Other actions can only update the footer.
            if ai_settings {
                let _ = sender.send(Event::AiSettingsFeedback(result.clone()));
            }
            if sender
                .send(Event::Storage {
                    snapshot: Snapshot::from_store(&store),
                    message: result,
                    quiet,
                    resume_room,
                })
                .is_err()
            {
                break;
            }
            if let Some(platform) = exiting {
                let _ = sender.send(Event::AccountLogoutFinished(platform));
            }
            if let Some(entry) = removed {
                let _ = sender.send(Event::FavoriteRemoved(entry));
            }
            if let Some(event) = export {
                let _ = sender.send(event);
            }
            context.request_repaint();
        }
    });
}
