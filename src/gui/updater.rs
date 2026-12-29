use eframe::egui;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Updater {
    pub(super) enabled: bool,
    available: Option<String>,
    confirming_sidebar_update: Option<String>,
    ticket: Option<String>,
    worker: Option<Child>,
    installing: bool,
    cancelling: bool,
    downloading_online: bool,
    download: Option<DownloadProgress>,
    automatic: Option<bool>,
    message: String,
    last_poll: Option<Instant>,
    next_check: Option<Instant>,
    closing: bool,
}

const DOWNLOAD_POLL: Duration = Duration::from_millis(250);

#[derive(serde::Deserialize)]
struct DownloadProgress {
    downloaded: u64,
    total: u64,
}

impl DownloadProgress {
    fn read(dir: &Path, status: Option<&str>, online: bool) -> Option<Self> {
        if !online || status != Some("正在下载更新包…") || dir.join("cancel").exists() {
            return None;
        }
        use std::io::Read;
        let mut bytes = Vec::new();
        fs::File::open(dir.join("download.json"))
            .ok()?
            .take(1025)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 1024 {
            return None;
        }
        let progress: Self = serde_json::from_slice(&bytes).ok()?;
        (progress.total > 0 && progress.downloaded <= progress.total).then_some(progress)
    }

    fn label(&self) -> String {
        let percent = u128::from(self.downloaded) * 100 / u128::from(self.total);
        format!(
            "{percent}%  ·  {} / {}",
            super::data_page::size_text(self.downloaded),
            super::data_page::size_text(self.total)
        )
    }
}

#[cfg(windows)]
pub(super) fn health_request() -> Option<(PathBuf, String)> {
    let ticket = std::env::var("JUBO_UPDATE_HEALTH_TICKET").ok()?;
    let path = std::env::var_os("JUBO_UPDATE_HEALTH_PATH").map(PathBuf::from)?;
    let requests = cache()?.join("requests");
    validated_health_request(&requests, path, ticket)
}

#[cfg(not(windows))]
pub(super) fn health_request() -> Option<(PathBuf, String)> {
    None
}

#[cfg(any(windows, test))]
fn validated_health_request(
    requests: &Path,
    path: PathBuf,
    ticket: String,
) -> Option<(PathBuf, String)> {
    if ticket.len() != 32
        || !ticket
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let dir = requests.join(&ticket);
    if !path.is_absolute() || path != dir.join("health.ok") || path.exists() {
        return None;
    }
    let acceptable_dir = |dir: &Path| {
        std::fs::symlink_metadata(dir).is_ok_and(|metadata| {
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return false;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if metadata.file_attributes() & 0x400 != 0 {
                    return false;
                }
            }
            true
        })
    };
    (acceptable_dir(requests) && acceptable_dir(&dir)).then_some((path, ticket))
}

pub(super) fn acknowledge_health(path: &Path, ticket: &str) -> anyhow::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing update ticket directory"))?;
    let mut marker = tempfile::NamedTempFile::new_in(parent)?;
    write!(marker, "{ticket}\n{}", env!("CARGO_PKG_VERSION"))?;
    marker.as_file().sync_all()?;
    marker.persist_noclobber(path)?;
    Ok(())
}

// Run the new package's cleanup even when the installer came from an older
// version. The worker mutex plus committed rollback marker fence this operation.
#[cfg(windows)]
pub(super) fn schedule_retention() {
    use std::os::windows::process::CommandExt;
    let Some(root) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned))
    else {
        return;
    };
    let Some(system) = std::env::var_os("SystemRoot") else {
        return;
    };
    let result =
        Command::new(PathBuf::from(system).join("System32/WindowsPowerShell/v1.0/powershell.exe"))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(root.join("assets/updater/Retain-Versions.ps1"))
            .args(["-Version", env!("CARGO_PKG_VERSION")])
            .creation_flags(0x08000000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    if !result.is_ok_and(|status| status.success()) {
        eprintln!("旧版清理已跳过，安装不受影响。");
    }
}

#[cfg(not(windows))]
pub(super) fn schedule_retention() {}

fn cache() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("JuboLive/Updates/rust"))
}

fn start(
    mode: &str,
    ticket: &str,
    data: &Path,
    package: Option<(&Path, &Path)>,
    expected: Option<&str>,
) -> Result<Child, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let root = exe.parent().ok_or("无法定位启动器")?;
    let shell = PathBuf::from(std::env::var_os("SystemRoot").ok_or("需要 Windows PowerShell")?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = Command::new(shell);
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(root.join("assets/updater/Start-Update.ps1"))
        .args(["-Product", "rust", "-Mode", mode])
        .env("JUBO_UPDATE_VERSION", env!("CARGO_PKG_VERSION"))
        .env("JUBO_UPDATE_EXE", "live-hub-rust.exe")
        .env("JUBO_UPDATE_EXPECTED_VERSION", expected.unwrap_or_default())
        .env("JUBO_UPDATE_OWNER", std::process::id().to_string())
        .env("JUBO_UPDATE_TICKET", ticket)
        .env(
            "JUBO_UPDATE_ARGS",
            serde_json::to_string(&[
                "--data-dir",
                data.to_str().ok_or("数据目录编码无效")?,
                "gui",
            ])
            .map_err(|e| e.to_string())?,
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .env_remove("JUBO_UPDATE_OWNER_START")
        .env_remove("JUBO_UPDATE_OFFLINE_ZIP")
        .env_remove("JUBO_UPDATE_OFFLINE_CATALOG");
    if let Some((zip, catalog)) = package {
        command
            .env("JUBO_UPDATE_OFFLINE_ZIP", zip)
            .env("JUBO_UPDATE_OFFLINE_CATALOG", catalog);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.spawn().map_err(|e| e.to_string())
}

#[cfg(windows)]
fn has_pending_recovery(root: &Path) -> bool {
    if root.join(".jubo-updates/pending.txt").is_file() {
        return true;
    }
    let Some(parent) = root.parent() else {
        return false;
    };
    if !parent
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("artifacts"))
        || !parent.join("update-managed.pending.json").is_file()
    {
        return false;
    }
    use std::os::windows::fs::MetadataExt;
    let junction = parent.join("current");
    fs::symlink_metadata(&junction).is_ok_and(|metadata| {
        // Windows symlink_metadata can classify directory junctions as
        // symlinks rather than directories. Their native attributes retain
        // both DIRECTORY and REPARSE_POINT.
        metadata.file_attributes() & 0x410 == 0x410
    }) && fs::canonicalize(junction)
        .ok()
        .zip(fs::canonicalize(root).ok())
        .is_some_and(|(target, launched)| target == launched)
}

#[cfg(windows)]
fn recovery_script(root: &Path) -> PathBuf {
    let backups = root.join(".jubo-updates");
    let pending = backups.join("pending.txt");
    if fs::metadata(&pending).is_ok_and(|metadata| metadata.len() <= 128)
        && let Ok(journal) = fs::read_to_string(pending)
    {
        let id = journal.trim();
        if id.len() == 32
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            let engine = backups.join(id).join("engine/Recover-Update.ps1");
            if engine.is_file()
                && fs::canonicalize(&engine)
                    .ok()
                    .zip(fs::canonicalize(&backups).ok())
                    .is_some_and(|(engine, backups)| engine.starts_with(backups))
            {
                return engine;
            }
        }
    }
    root.join("assets/updater/Recover-Update.ps1")
}

#[cfg(windows)]
pub(super) fn handoff_pending_recovery(data: &Path) -> anyhow::Result<bool> {
    use std::os::windows::process::CommandExt;

    let executable = std::env::current_exe()?;
    let Some(root) = executable.parent() else {
        return Ok(false);
    };
    if !has_pending_recovery(root) {
        return Ok(false);
    }
    // The updater itself starts the pending version to obtain a health ack.
    // It owns the transaction and records the exact candidate version in ready.
    let confirming = health_request().is_some_and(|(marker, _)| {
        marker.parent().is_some_and(|parent| {
            fs::read_to_string(parent.join("ready"))
                .is_ok_and(|version| version.trim() == env!("CARGO_PKG_VERSION"))
        })
    });
    if confirming {
        return Ok(false);
    }
    let shell = PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| anyhow::anyhow!("需要 Windows PowerShell"))?,
    )
    .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let recovery = recovery_script(root);
    anyhow::ensure!(recovery.is_file(), "找不到更新恢复程序");
    let arguments = serde_json::to_string(&[
        "--data-dir",
        data.to_str()
            .ok_or_else(|| anyhow::anyhow!("数据目录编码无效"))?,
        "gui",
    ])?;
    Command::new(shell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(recovery)
        .arg("-WaitForOwner")
        .arg(std::process::id().to_string())
        .arg("-Relaunch")
        .env("JUBO_UPDATE_ARGS", arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()?;
    Ok(true)
}

fn version(s: &str) -> Option<[u32; 3]> {
    let mut p = s.trim().split('.');
    let parts = [
        p.next()?.parse().ok()?,
        p.next()?.parse().ok()?,
        p.next()?.parse().ok()?,
    ];
    p.next().is_none().then_some(parts)
}

pub fn update_from_cli(data: &Path, install: bool) -> anyhow::Result<()> {
    #[cfg(windows)]
    if has_pending_recovery(
        std::env::current_exe()?
            .parent()
            .ok_or_else(|| anyhow::anyhow!("找不到程序目录"))?,
    ) {
        anyhow::bail!("更新尚未完成，请从正常入口打开程序以恢复");
    }
    let ticket = uuid::Uuid::new_v4().simple().to_string();
    let dir = cache()
        .ok_or_else(|| anyhow::anyhow!("找不到更新目录"))?
        .join("requests")
        .join(&ticket);
    let status = dir.join("status.txt");
    let message = || fs::read_to_string(&status).unwrap_or_else(|_| "更新任务已停止".into());
    let mut check = start("Check", &ticket, data, None, None).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(check.wait()?.success(), "{}", message());
    let latest = fs::read_to_string(dir.join("version.txt"))?;
    let target = version(&latest).ok_or_else(|| anyhow::anyhow!("通告版本无效"))?;
    println!(
        "current={} latest={}",
        env!("CARGO_PKG_VERSION"),
        latest.trim()
    );
    if !install || Some(target) <= version(env!("CARGO_PKG_VERSION")) {
        return Ok(());
    }
    let mut worker =
        start("Install", &ticket, data, None, Some(latest.trim())).map_err(anyhow::Error::msg)?;
    while worker.try_wait()?.is_none() {
        if dir.join("ready").is_file() {
            // The signed installer waits for this process to release its executable.
            fs::write(dir.join("idle-ok"), b"idle")?;
            println!("安装已交接，结果见 {}", status.display());
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    anyhow::bail!("{}", message())
}

impl Updater {
    pub(super) fn sidebar_label(&self) -> String {
        match &self.available {
            Some(version) => format!("更新到 {version}"),
            None => "检查更新".into(),
        }
    }

    pub(super) fn open_from_sidebar(&mut self, data: &Path) {
        if self.can_install_online() {
            self.confirming_sidebar_update.clone_from(&self.available);
        } else {
            self.check(data);
        }
    }

    fn can_install_online(&self) -> bool {
        self.enabled && self.available.is_some() && self.worker.is_none()
    }

    fn install_available_update(&mut self, data: &Path) {
        if self.can_install_online() {
            self.run(data, true, None);
        }
    }

    fn check(&mut self, data: &Path) {
        if self.enabled && self.worker.is_none() {
            self.run(data, false, None);
        }
    }

    fn run(&mut self, data: &Path, install: bool, package: Option<(&Path, &Path)>) {
        if self.installing || (self.worker.is_some() && package.is_none()) {
            return;
        }
        if let Some(mut previous) = self.worker.take() {
            std::thread::spawn(move || {
                let _ = previous.wait();
            });
        }
        self.download = None;
        self.downloading_online = install && package.is_none();
        self.last_poll = None;
        let ticket = uuid::Uuid::new_v4().simple().to_string();
        match start(
            if install { "Install" } else { "Check" },
            &ticket,
            data,
            package,
            if self.downloading_online {
                self.available.as_deref()
            } else {
                None
            },
        ) {
            Ok(child) => {
                self.worker = Some(child);
                self.ticket = Some(ticket);
                self.installing = install;
                self.message = if install {
                    "正在准备安装并校验签名…"
                } else {
                    "正在检查更新，直连失败会尝试备用线路…"
                }
                .into();
            }
            Err(err) => {
                self.downloading_online = false;
                self.message = format!("无法启动更新任务：{err}");
            }
        }
    }

    fn show_status(&mut self, dir: &Path, text: Option<&str>, running: bool) {
        if running && self.cancelling {
            self.download = None;
            self.message = "正在取消安装…".into();
            return;
        }
        self.download = DownloadProgress::read(dir, text, running && self.downloading_online);
        if let Some(s) = text {
            self.message = s.to_owned();
        }
    }

    fn progress(&mut self, dir: &Path) {
        let Some(child) = self.worker.as_mut() else {
            return;
        };
        let finished = child.try_wait();
        let text = fs::read_to_string(dir.join("status.txt")).ok();
        self.show_status(dir, text.as_deref(), matches!(finished, Ok(None)));
        match finished {
            Ok(None) => return,
            Ok(Some(exit)) => {
                if !self.installing
                    && exit.success()
                    && let Ok(text) = fs::read_to_string(dir.join("version.txt"))
                    && let Some(checked_version) = version(&text)
                {
                    self.available = (Some(checked_version) > version(env!("CARGO_PKG_VERSION")))
                        .then(|| text.trim().to_owned());
                }
                if text.is_none() {
                    self.message = "更新任务已停止。请重新检查。".into();
                }
            }
            Err(err) => self.message = format!("读取更新进度失败：{err}"),
        }
        self.worker = None;
        self.installing = false;
        self.cancelling = false;
        self.downloading_online = false;
        self.download = None;
    }

    pub(super) fn page(&mut self, ui: &mut egui::Ui, data: &Path, card: egui::Color32) {
        use super::file_dialog::{build_filter, open_file_name};
        egui::ScrollArea::vertical().show(ui, |ui| {
            egui::Frame::new()
                .fill(card)
                .corner_radius(8)
                .inner_margin(18)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.heading(format!(
                        "{}  ·  当前版本 {}", crate::brand::TITLE,
                        env!("CARGO_PKG_VERSION")
                    ));
                    ui.add_space(12.0);
                    ui.label(if self.message.is_empty() {
                        "准备检查正式版更新。"
                    } else {
                        &self.message
                    });
                    if self.downloading_online {
                        ui.ctx().request_repaint_after(DOWNLOAD_POLL);
                    }
                    if let Some(progress) = &self.download {
                        let fraction = (progress.downloaded as f64 / progress.total as f64) as f32;
                        ui.add_space(6.0);
                        super::widgets::progress(ui, fraction, ui.available_width());
                        ui.small(progress.label());
                    }
                    ui.add_space(16.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(self.worker.is_none(), egui::Button::new("重新检查"))
                            .clicked()
                        {
                            self.check(data);
                        }
                        if self.installing {
                            if ui.add_enabled(!self.cancelling, egui::Button::new("取消安装")).clicked()
                                && let Some(dir) = self.request_dir()
                            {
                                match fs::create_dir_all(&dir)
                                    .and_then(|_| fs::write(dir.join("cancel"), b"cancel"))
                                {
                                    Ok(()) => {
                                        self.download = None;
                                        self.cancelling = true;
                                        self.message = "正在取消安装…".into();
                                    }
                                    Err(err) => self.message = format!("无法取消：{err}"),
                                }
                            }
                        } else if ui
                            .add_enabled(self.can_install_online(), egui::Button::new("更新"))
                            .clicked()
                        {
                            self.install_available_update(data);
                        }
                    });
                    ui.add_space(16.0);
                    if let Some(dir) = cache() {
                        let marker = dir.join("auto-off");
                        let auto = self.automatic.get_or_insert_with(|| !marker.exists());
                        if ui.checkbox(auto, "自动检查正式版更新").changed() {
                            let saved = if *auto {
                                self.next_check = None;
                                fs::remove_file(&marker).or_else(|err| {
                                    if err.kind() == std::io::ErrorKind::NotFound {
                                        Ok(())
                                    } else {
                                        Err(err)
                                    }
                                })
                            } else {
                                fs::create_dir_all(dir).and_then(|_| fs::write(&marker, b"off"))
                            };
                            if let Err(err) = saved {
                                *auto = !marker.exists();
                                self.message = format!("无法保存设置：{err}");
                            }
                        }
                    }
                    ui.add_space(20.0);
                    ui.separator();
                    ui.add_space(8.0);
                    ui.strong("离线安装包");
                    ui.label("从 Rust 版同一次发布的附件下载两个文件，也可从另一台电脑拷来。");
                    ui.label("先选以 win-x64-lite.zip 结尾的安装包（无需解压），再选同次发布的签名清单。");
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!self.installing, egui::Button::new("从本地安装…"))
                            .clicked()
                            && let Some(zip) = open_file_name(
                                &build_filter(&[("正式版 ZIP", "*.zip")]),
                                "第 1 步，共 2 步 · 选择 Rust 正式版 ZIP 安装包",
                                None,
                            )
                            && let Some(catalog) = open_file_name(
                                &build_filter(&[("签名清单", "*.json")]),
                                "第 2 步，共 2 步 · 选择同一版本的签名清单",
                                zip.parent(),
                            )
                        {
                            self.run(data, true, Some((&zip, &catalog)));
                        }
                        ui.hyperlink_to("打开发布页", "https://github.com/xinshengxia/jubo-live-rust/releases/latest");
                    });
                });
        });
        if let Some(version) = &self.confirming_sidebar_update {
            let confirmation = egui::Modal::new(egui::Id::new("sidebar-update-confirmation")).show(
                ui.ctx(),
                |ui| {
                    ui.heading("确认更新");
                    ui.label(format!("已发现正式版 {version}。现在下载并安装更新？"));
                    ui.horizontal(|ui| {
                        if ui.button("取消").clicked() {
                            ui.close();
                        }
                        ui.button("下载并安装").clicked()
                    })
                    .inner
                },
            );
            if confirmation.inner {
                if self.available.as_ref() == Some(version) {
                    self.install_available_update(data);
                } else {
                    self.message = "可用版本已改变，请重新检查后再确认安装。".into();
                }
                self.confirming_sidebar_update = None;
            } else if confirmation.should_close() {
                self.confirming_sidebar_update = None;
            }
        }
    }

    fn request_dir(&self) -> Option<PathBuf> {
        Some(cache()?.join("requests").join(self.ticket.as_ref()?))
    }

    pub(super) fn poll(
        &mut self,
        data: &Path,
        idle: impl FnOnce() -> bool,
    ) -> (bool, Option<String>) {
        let interval = if self.downloading_online {
            DOWNLOAD_POLL
        } else {
            Duration::from_secs(2)
        };
        if !self.enabled || self.closing || self.last_poll.is_some_and(|t| t.elapsed() < interval) {
            return (false, None);
        }
        let now = Instant::now();
        self.last_poll = Some(now);
        let Some(cache) = cache() else {
            return (false, None);
        };
        if self.next_check.is_none_or(|t| now >= t) {
            self.next_check = Some(now + Duration::from_secs(12 * 3600));
            let recent = fs::metadata(cache.join("last-attempt"))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|d| d < Duration::from_secs(12 * 3600));
            if !recent && !cache.join("auto-off").exists() {
                // This short-lived worker checks freshness, writes the local cache and exits.
                if let Ok(mut child) = start(
                    "Auto",
                    &uuid::Uuid::new_v4().simple().to_string(),
                    data,
                    None,
                    None,
                ) {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
            }
        }
        let mut notice = None;
        let file = cache.join("latest.txt");
        if fs::metadata(&file).is_ok_and(|m| m.len() < 32)
            && let Ok(body) = fs::read_to_string(file)
        {
            let s = body.trim();
            if version(s).is_some_and(|v| Some(v) > version(env!("CARGO_PKG_VERSION")))
                && version(s) > self.available.as_deref().and_then(version)
            {
                self.available = Some(s.to_owned());
                notice = Some(format!("发现新版 {s}，可点主界面左下角的按钮更新。"));
            }
        }
        if let Some(dir) = self.request_dir() {
            self.progress(&dir);
            if self.installing
                && !self.cancelling
                && dir.join("ready").is_file()
                && !dir.join("cancel").exists()
                && idle()
                && fs::write(dir.join("idle-ok"), b"idle").is_ok()
            {
                self.closing = true;
            }
        }
        (self.closing, notice)
    }
}

#[cfg(test)]
mod download_tests {
    use super::*;

    #[test]
    fn cancelling_ignores_stale_progress_but_reports_the_final_outcome() {
        let temp = tempfile::tempdir().unwrap();
        let mut updater = Updater {
            cancelling: true,
            downloading_online: true,
            ..Default::default()
        };
        updater.show_status(temp.path(), Some("正在下载更新包…"), true);
        assert_eq!(updater.message, "正在取消安装…");
        updater.show_status(temp.path(), Some("已取消更新"), false);
        assert_eq!(updater.message, "已取消更新");
    }

    #[test]
    fn download_values_follow_only_the_active_online_download() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = dir.join("download.json");
        let status = Some("正在下载更新包…");
        assert!(DownloadProgress::read(dir, status, true).is_none());
        for invalid in [
            r#"{"downloaded":10,"total":0}"#,
            r#"{"downloaded":21,"total":20}"#,
            "{",
        ] {
            fs::write(&path, invalid).unwrap();
            assert!(DownloadProgress::read(dir, status, true).is_none());
        }
        let valid = r#"{"downloaded":256,"total":1024}"#;
        fs::write(&path, format!("{valid}{}", " ".repeat(1024))).unwrap();
        assert!(DownloadProgress::read(dir, status, true).is_none());
        fs::write(&path, valid).unwrap();
        let row = DownloadProgress::read(dir, status, true).unwrap();
        assert_eq!(row.label(), "25%  ·  256 B / 1.00 KiB");
        assert!(DownloadProgress::read(dir, status, false).is_none());
        assert!(DownloadProgress::read(dir, Some("正在校验安装包…"), true).is_none());
        fs::write(dir.join("cancel"), b"cancel").unwrap();
        assert!(DownloadProgress::read(dir, status, true).is_none());
    }
}

#[cfg(test)]
mod sidebar_hit_test {
    use super::super::*;

    fn render_frame(
        app: &mut Launcher,
        ctx: &egui::Context,
        tick: &mut u32,
        size: egui::Vec2,
        events: Vec<egui::Event>,
    ) {
        *tick += 1;
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                time: Some(f64::from(*tick) * 0.2),
                events,
                ..Default::default()
            },
            |ctx| app.render(ctx),
        );
    }

    fn click_sidebar(
        app: &mut Launcher,
        ctx: &egui::Context,
        tick: &mut u32,
        size: egui::Vec2,
        x: f32,
    ) {
        click_at(app, ctx, tick, size, egui::pos2(x, size.y - 30.));
    }

    #[test]
    fn mpv_action_cancels_only_its_worker_at_minimum_size() {
        let size = egui::vec2(760., 520.);
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        app.tool_setup_busy = true;
        app.tool_feedback_kind = Some(file_dialog::ToolKind::Mpv);
        let mut tick = 0;
        click_at(
            &mut app,
            &ctx,
            &mut tick,
            size,
            egui::pos2(82., size.y - 72.),
        );
        assert!(app.tool_cancel.load(Ordering::Acquire));
        assert!(app.updater.worker.is_none());
    }

    fn click_at(
        app: &mut Launcher,
        ctx: &egui::Context,
        tick: &mut u32,
        size: egui::Vec2,
        pos: egui::Pos2,
    ) {
        for phase in [0, 0, 1, 2] {
            let mut events = vec![egui::Event::PointerMoved(pos)];
            if phase != 0 {
                events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: phase == 1,
                    modifiers: Default::default(),
                });
            }
            render_frame(app, ctx, tick, size, events);
        }
    }

    #[test]
    fn icon_and_label_activate_from_each_page_at_both_sizes() {
        for (width, height) in [(1240., 720.), (760., 520.)] {
            let ctx = egui::Context::default();
            let dir = tempfile::tempdir().unwrap();
            let mut app =
                Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
            let mut tick = 0;
            for page in Page::ALL {
                for x in [28., 82.] {
                    app.page = page;
                    click_sidebar(&mut app, &ctx, &mut tick, egui::vec2(width, height), x);
                    assert_eq!(app.page, Page::Updates, "{} {} x {}", page.key(), width, x);
                    assert!(app.updater.confirming_sidebar_update.is_none());
                }
            }
        }
    }

    #[test]
    fn clicking_the_version_on_the_updates_page_opens_a_cancellable_confirmation() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut app = Launcher::from_context(&ctx, Store::open(dir.path().join("data")).unwrap());
        let mut tick = 0;
        let size = egui::vec2(760., 520.);
        app.page = Page::Updates;
        app.updater.enabled = true;
        app.updater.available = Some("99.1.2".into());
        assert_eq!(app.updater.sidebar_label(), "更新到 99.1.2");
        click_sidebar(&mut app, &ctx, &mut tick, size, 82.);
        assert_eq!(
            app.updater.confirming_sidebar_update.as_deref(),
            Some("99.1.2")
        );
        assert!(app.updater.worker.is_none());

        render_frame(&mut app, &ctx, &mut tick, size, Vec::new());
        render_frame(
            &mut app,
            &ctx,
            &mut tick,
            size,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(app.updater.confirming_sidebar_update.is_none());
        assert!(app.updater.worker.is_none());
        assert_eq!(app.updater.sidebar_label(), "更新到 99.1.2");
    }
}

#[cfg(test)]
mod health_tests {
    use super::*;

    #[test]
    fn health_confirmation_requires_the_right_ticket_and_preserves_an_existing_marker() {
        let root = tempfile::tempdir().unwrap();
        let ticket = "0123456789abcdef0123456789abcdef";
        let directory = root.path().join(ticket);
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("health.ok");
        assert!(
            validated_health_request(root.path(), root.path().join("health.ok"), ticket.into())
                .is_none()
        );
        assert!(validated_health_request(root.path(), path.clone(), "invalid".into()).is_none());
        assert!(validated_health_request(root.path(), path.clone(), ticket.into()).is_some());
        acknowledge_health(&path, ticket).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("{ticket}\n{}", env!("CARGO_PKG_VERSION")));
        assert!(validated_health_request(root.path(), path.clone(), ticket.into()).is_none());
        assert!(acknowledge_health(&path, "replacement").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }
}
