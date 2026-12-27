//! Local watch combinations and bounded commands for running launcher-owned mpv sessions.
use crate::core::{Player, Quality, Target};
use crate::player_metrics::multi_generation as generation;
use crate::sessions::{SessionManager, SessionPhase, SessionSnapshot};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;
#[cfg(windows)]
mod windows;

const FILE: &str = "jubo-multiview.json";
const MAX_BYTES: u64 = 8192;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Room {
    pub room: String,
    pub player: Player,
    pub quality: Quality,
}

impl Room {
    pub fn target(&self) -> Result<Target> {
        let mut target = Target::parse(&self.room)?;
        ensure!(self.room == target.to_string(), "无效的多看房间");
        target.quality = self.quality;
        Ok(target)
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Group {
    version: u8,
    pub layout: u8,
    pub rooms: Vec<Room>,
}

impl Group {
    // Save logical targets only. The player path, credentials, temporary
    // stream URL and audio device remain outside this independent sidecar.
    pub fn capture(active: &[SessionSnapshot], layout: u8) -> Result<Self> {
        let mut seen = BTreeSet::new();
        let mut group = Self {
            version: 1,
            layout,
            rooms: active
                .iter()
                .filter(|s| {
                    s.phase == SessionPhase::Playing && s.player_pid.is_some_and(|pid| pid != 0)
                })
                .filter(|s| seen.insert((s.target.platform, &s.target.room)))
                .take(4)
                .map(|s| Room {
                    room: s.target.to_string(),
                    quality: s.target.quality,
                    player: s.player,
                })
                .collect(),
        };
        group.validate()?;
        if group
            .rooms
            .iter()
            .filter(|r| r.player == Player::Mpv)
            .count()
            < 2
        {
            group.layout = 0;
        }
        Ok(group)
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.version == 1 && matches!(self.layout, 0 | 2 | 4));
        ensure!(
            (2..=4).contains(&self.rooms.len()),
            "需要两个到四个不同房间"
        );
        let mut seen = BTreeSet::new();
        for room in &self.rooms {
            room.target()?;
            ensure!(seen.insert(&room.room), "多看组合中有重复房间");
        }
        Ok(())
    }

    pub fn load(root: &Path) -> Result<Option<Self>> {
        let path = root.join(FILE);
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        ensure!(meta.file_type().is_file() && meta.len() <= MAX_BYTES);
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= MAX_BYTES as usize);
        let group: Self = serde_json::from_slice(&bytes)?;
        group.validate()?;
        Ok(Some(group))
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        self.validate()?;
        Self::load(root)?; // Do not replace a damaged or unrecognized combination.
        crate::core::write_atomic_file(&root.join(FILE), &serde_json::to_vec(self)?)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Quiet,
    Economy,
    Normal,
    Pause,
    Resume,
    Close,
}
impl Command {
    fn wire(self) -> (u8, &'static str) {
        match self {
            Self::Quiet => (1, "quiet"),
            Self::Economy => (1, "economy"),
            Self::Normal => (1, "normal"),
            Self::Pause => (2, "pause"),
            Self::Resume => (2, "resume"),
            Self::Close => (3, "close"),
        }
    }
}

/// Require both a matching running manager entry and fresh player evidence.
/// The Lua receiver rechecks PID, generation, playlist ownership and expiry.
fn owned(session: &SessionManager, row: &SessionSnapshot) -> Option<(PathBuf, u32, u64)> {
    let pid = row.player_pid?;
    if pid == 0 || row.player != Player::Mpv || row.phase != SessionPhase::Playing {
        return None;
    }
    let now = session.snapshot(&row.id)?;
    if now.phase != SessionPhase::Playing || now.target != row.target {
        return None;
    }
    let path = session.overlay_state_path(&row.id, pid)?;
    let gen_id = generation(&path, pid)?;
    Some((path, pid, gen_id))
}

pub(crate) fn available(session: &SessionManager, row: &SessionSnapshot) -> bool {
    owned(session, row).is_some()
}

fn request(path: &Path, pid: u32, gen_id: u64, command: Command) -> Result<()> {
    let (channel, action) = command.wire();
    let mut path = path.as_os_str().to_os_string();
    path.push(format!(".multi{channel}"));
    let stamp = jiff::Timestamp::now().as_second();
    let nonce = uuid::Uuid::new_v4().simple();
    crate::core::write_atomic_file(
        Path::new(&path),
        format!("v1 {stamp} {pid} {gen_id} {action} {nonce}\n").as_bytes(),
    )
}

pub(crate) fn send(
    sessions: &SessionManager,
    rows: &[SessionSnapshot],
    command: Command,
    main: Option<&str>,
) -> usize {
    let mut sent = 0;
    let started = std::time::Instant::now();
    let issue = |row: &SessionSnapshot, command| {
        started.elapsed() < std::time::Duration::from_secs(3)
            && owned(sessions, row).is_some_and(|(path, pid, generation)| {
                request(&path, pid, generation, command).is_ok()
            })
    };
    if let Some(id) = main {
        if !rows
            .iter()
            .any(|row| row.id == id && issue(row, Command::Normal))
        {
            return 0;
        }
        sent += 1;
    }
    sent + rows
        .iter()
        .filter(|row| Some(row.id.as_str()) != main && issue(row, command))
        .count()
}

/// Work area in pixels, including negative virtual-desktop coordinates.
#[cfg(any(windows, test))]
fn cell(area: [i32; 4], layout: u8, index: usize) -> Option<[i32; 4]> {
    let [left, top, width, height] = area;
    if !matches!(layout, 2 | 4) || index >= usize::from(layout) {
        return None;
    }
    let columns = if layout == 2 && height > width { 1 } else { 2 };
    let rows = i32::from(layout) / columns;
    if width / columns < 240 || height / rows < 160 {
        return None;
    }
    let x = index as i32 % columns;
    let y = index as i32 / columns;
    let x0 = width * x / columns;
    let y0 = height * y / rows;
    Some([
        left + x0,
        top + y0,
        width * (x + 1) / columns - x0,
        height * (y + 1) / rows - y0,
    ])
}

#[cfg(windows)]
pub(crate) use windows::arrange;
#[cfg(not(windows))]
pub(crate) fn arrange(_: &SessionManager, _: &[SessionSnapshot], _: u8) -> usize {
    0
}
