//! Manual file handoff between editions. Parsing and storage run on the store
//! worker; the modal only holds the reviewed plan and user-selected scope.
use super::*;
use crate::core::transfer::{Options, Preview};

pub(super) enum Dialog {
    Export(Options),
    Import(Box<Preview>, Options),
}

fn options(ui: &mut egui::Ui, scope: &mut Options) {
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut scope.groups, "分组与特别关注");
        ui.checkbox(&mut scope.reminders, "开播提醒");
        ui.checkbox(&mut scope.playback, "播放偏好");
    });
}

impl Launcher {
    pub(super) fn transfer_dialog(&mut self, context: &egui::Context) {
        let Some(mut dialog) = self.transfer.take() else {
            return;
        };
        let mut cancel = false;
        let mut basic = false;
        let mut proceed = false;
        let modal=egui::Modal::new(egui::Id::new("jubo-transfer")).show(context,|ui|{
            ui.set_width((context.content_rect().width()-56.0).clamp(235.0,455.0));
            let mut enabled=self.storage_pending==0;
            match &mut dialog {
                Dialog::Export(scope)=>{
                    ui.heading("导出收藏");
                    ui.label("原地更新无需迁移。普通收藏主要保存名称、平台和房号。");
                    if ui.add_enabled(enabled,egui::Button::new("导出普通收藏")).clicked(){basic=true;}
                    ui.separator();
                    ui.strong("迁移收藏与偏好");
                    options(ui,scope);
                    ui.label("换电脑或切换到 C# 版时使用（两版均需 2.1 或更高）。不含历史、凭据、设备标识和路径。");
                    ui.small("文件包含收藏名称和房间号，请妥善保管。");
                    enabled &= scope.groups || scope.reminders || scope.playback;
                }
                Dialog::Import(plan,scope)=>{
                    ui.heading("确认导入");
                    ui.label(plan.summary());
                    if !plan.changes.is_empty() {
                        ui.small("同一平台、同一房间的名称或画质会更新。重复项使用文件中最后一条。");
                        egui::ScrollArea::vertical().max_height(90.0).show_rows(ui, ui.text_style_height(&egui::TextStyle::Body)+4.0, plan.changes.len(),|ui,range|{
                            for i in range {
                                let (key,old,new)=&plan.changes[i];
                                let text=format!("{key} · {old} → {new}");
                                ui.add(egui::Label::new(&text).truncate()).on_hover_text(text);
                            }
                        });
                    }
                    if plan.profiles>0 {
                        ui.separator();
                        ui.label(format!("{} 个房间有可迁移设置。仅覆盖勾选且文件中明确给出的项目。",plan.profiles));
                        options(ui,scope);
                    }
                    if plan.histories>0 {
                        ui.checkbox(&mut scope.history,format!("另行导入播放历史（{} 条，默认关闭）",plan.histories));
                        if plan.favorite_count()==0 {ui.label("该文件仅含历史。需要导入时请先勾选上方选项。");}
                    }
                    enabled &= plan.favorite_count()>0 || scope.history;
                    ui.small("保留本地未列出的房间和音频设备设置。取消不会写入文件。");
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui|{
                cancel=ui.button("取消").clicked();
                let caption=match &dialog { Dialog::Import(..)=>"确认导入", Dialog::Export(_)=>"保存迁移文件" };
                proceed=ui.add_enabled(enabled,egui::Button::new(caption)).clicked();
            });
        });
        if cancel || modal.should_close() {
            return;
        }
        if basic {
            self.export_favorites_dialog();
            return;
        }
        if !proceed {
            self.transfer = Some(dialog);
            return;
        }
        match dialog {
            Dialog::Import(plan, scope) => {
                if self.send_store(StoreAction::CommitTransfer(plan, scope)) {
                    self.set_status("正在合并已确认的项目…", false);
                }
            }
            Dialog::Export(scope) => {
                let file = format!(
                    "{}{}.json",
                    crate::brand::TRANSFER_PREFIX,
                    jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M")
                );
                let filter = file_dialog::build_filter(&[("聚播迁移文件 (*.json)", "*.json")]);
                if let Some(path) =
                    file_dialog::save_file_name(&filter, "迁移收藏与偏好", &file, None)
                {
                    self.send_store(StoreAction::ExportTransfer(path, scope));
                }
            }
        }
    }
}
