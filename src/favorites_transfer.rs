//! Explicit favourites export for the workbench (R2).
//!
//! The exported document is a **plain JSON array** of `Favorite` entries. It is
//! deliberately not wrapped in an object: `Store::import_json` already accepts
//! this exact shape (the legacy-array branch detects entries with a `target`
//! field and parses them as domain favourites), and `ImportData` denies unknown
//! top-level keys, so adding a `schema`/version key here would make the file
//! unreadable. Any human-readable provenance must live in a separate sidecar
//! file (for example `<export>.license.txt`), never inside this JSON.
//!
//! The UI selects the output path. The writer protects the active store.

use crate::core::Favorite;
use anyhow::{Context, Result, ensure};
use jiff::ZonedDateTime;
#[cfg(feature = "gui")]
use std::path::Path;

/// Mirrors the importer's bound (`core::FAVORITES_LIMIT`). Keeping the export
/// bounded means a corrupted state cannot produce a document that the importer
/// would have to reject after the user picked a save location.
pub const MAX_EXPORT_FAVORITES: usize = 10_000;

/// Serialize favourites as the importer-compatible plain array.
///
/// The output is pretty-printed with a trailing newline so manual inspection is
/// pleasant; the importer ignores whitespace. Names and rooms are escaped by
/// serde_json, so quotes and backslashes round-trip unchanged.
pub fn export_favorites_json(favorites: &[Favorite]) -> Result<String> {
    ensure!(
        favorites.len() <= MAX_EXPORT_FAVORITES,
        "收藏数量超过导出上限（{} 条，最多 {} 条）",
        favorites.len(),
        MAX_EXPORT_FAVORITES
    );
    for favorite in favorites {
        favorite
            .target
            .validate()
            .with_context(|| format!("收藏「{}」的房间无效，无法导出", favorite.name))?;
        let name = favorite.name.trim();
        ensure!(!name.is_empty(), "存在没有名称的收藏，无法导出");
        ensure!(
            name.chars().count() <= 256,
            "收藏「{}」的名称过长，无法导出",
            name
        );
        // Mirrors the importer's name rule so an exported file is always
        // readable again: control characters (newline/tab/NUL) are rejected.
        ensure!(
            !name.chars().any(char::is_control),
            "收藏「{}」的名称包含控制字符，无法导出",
            name
        );
    }
    let mut text = serde_json::to_string_pretty(favorites).context("无法序列化收藏")?;
    text.push('\n');
    ensure!(
        text.len() as u64 <= crate::core::MAX_IMPORT_BYTES,
        "收藏导出超过 16 MiB"
    );
    Ok(text)
}

/// A plain favourites array is not a valid state file. Resolve the selected
/// parent directory too, since the shell can navigate through junctions.
#[cfg(feature = "gui")]
pub(crate) fn write_favorites_export(root: &Path, path: &Path, entries: &[Favorite]) -> Result<()> {
    write_checked_export(root, path, &export_favorites_json(entries)?)
}

#[cfg(feature = "gui")]
pub(crate) fn write_checked_export(root: &Path, path: &Path, text: &str) -> Result<()> {
    let root = root.canonicalize().context("无法确认当前数据目录")?;
    let destination = if path.try_exists()? {
        path.canonicalize()?
    } else {
        let parent = path.parent().context("请选择有效的导出目录")?;
        parent
            .canonicalize()?
            .join(path.file_name().context("请输入文件名")?)
    };
    if let Ok(relative) = destination.strip_prefix(&root)
        && let Some(first) = relative.iter().next()
    {
        let name = first.to_string_lossy().to_ascii_lowercase();
        // A browser profile can disappear on logout. A backup must not be
        // saved inside a managed profile, cache, log or tool directory.
        let managed = matches!(
            name.as_str(),
            "state.json"
                | ".store.lock"
                | "jubo-multiview.json"
                | ".douyin-verify.lock"
                | ".douyin-verify-last"
                | "room-preferences.json"
                | "ai"
                | "credentials"
                | "browser-login"
                | "douyin-verify-profile"
                | "avatars"
                | "logs"
                | "runtime"
                | "tools"
        ) || name.starts_with("douyin-verify-profile-")
            || name.starts_with("douyin-verify-retired-");
        ensure!(
            !managed,
            "请选择独立的收藏备份文件，避开登录资料、运行缓存与应用数据。"
        );
    }
    crate::core::write_atomic_file(path, text.as_bytes())
        .context("未替换原文件，请检查目标是否被占用或改选可写目录")
}

/// Stable, filesystem-safe default file name for the native save dialog.
///
/// `jubo-live-favorites-YYYYMMDD-HHMM.json` contains only ASCII letters, digits,
/// '-' and '.', so it is usable on every supported Windows path without
/// depending on the system locale.
pub fn export_file_name(now: ZonedDateTime) -> String {
    format!(
        "{}{}.json",
        crate::brand::FAVORITES_PREFIX,
        now.strftime("%Y%m%d-%H%M")
    )
}

#[cfg(all(test, feature = "gui"))]
#[test]
fn exporting_cannot_replace_the_active_state_or_managed_data() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let nested = root.join("credentials");
    std::fs::create_dir(&nested).unwrap();
    let state = root.join("state.json");
    std::fs::write(&state, b"keep").unwrap();
    let cooldown = root.join(".douyin-verify-last");
    std::fs::write(&cooldown, b"123 2").unwrap();
    for path in [
        state.clone(),
        nested.join("../state.json"),
        root.join("STATE.JSON"),
        nested.join("test.json"),
        root.join(".store.lock"),
        root.join("JUBO-MULTIVIEW.JSON"),
        root.join(".douyin-verify.lock"),
        cooldown.clone(),
        root.join(".DOUYIN-VERIFY-LAST"),
        root.join("ROOM-PREFERENCES.JSON"),
    ] {
        assert!(write_favorites_export(root, &path, &[]).is_err());
    }
    assert_eq!(std::fs::read(state).unwrap(), b"keep");
    assert_eq!(std::fs::read(cooldown).unwrap(), b"123 2");
    for folder in [
        "browser-login/douyin-0123456789abcdef0123456789abcdef",
        "douyin-verify-profile",
        "douyin-verify-profile-0123456789abcdef0123456789abcdef",
        "douyin-verify-retired-1234",
        "AVATARS",
        "logs",
    ] {
        let managed = root.join(folder);
        std::fs::create_dir_all(&managed).unwrap();
        let backup = managed.join("favorites.json");
        assert!(write_favorites_export(root, &backup, &[]).is_err());
        assert!(!backup.exists());
    }
    let backup = root.join("favorites.json");
    write_favorites_export(root, &backup, &[]).unwrap();
    assert_eq!(std::fs::read_to_string(backup).unwrap(), "[]\n");
}
