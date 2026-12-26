//! Bounded, redacted diagnostic logs (one file per component).
//!
//! Design goals, mirroring the legacy bounded logger but tightened for the
//! native process:
//! * one append-only file per component (<log_dir>/<component>.log);
//! * hard 64 KiB per-file cap: when an append would exceed it, the oldest
//!   whole lines are dropped first so the newest evidence survives;
//! * silent failure (IO errors never propagate, no panic);
//! * UTC timestamps with millisecond precision;
//! * best-effort redaction for credentials, cookies, bearer tokens and URL
//!   query strings (see redact()).
//!
//! init() wires the global directory once; log() is a no-op until then so the
//! library stays side-effect free in tests and non-GUI binaries.

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Maximum size of one component log file.
pub const MAX_FILE_BYTES: u64 = 64 * 1024;
/// Maximum characters kept from one message (before the newline is appended).
pub const MAX_MESSAGE_CHARS: usize = 4096;
/// Maximum component name length (after sanitising).
pub const MAX_COMPONENT_CHARS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Sets the global diagnostic directory once. Later calls are ignored.
pub fn init(log_dir: impl Into<PathBuf>) {
    let _ = LOG_DIR.set(log_dir.into());
}

pub fn is_initialized() -> bool {
    LOG_DIR.get().is_some()
}

pub(crate) fn directory() -> Option<&'static Path> {
    LOG_DIR.get().map(PathBuf::as_path)
}

/// Appends one line to the configured directory. No-op before init().
pub fn log(component: &str, level: Level, message: &str) {
    if let Some(dir) = LOG_DIR.get() {
        let _ = append(dir, component, level, message);
    }
}

/// Path of one component log file (component is sanitised).
pub fn log_path(log_dir: &Path, component: &str) -> PathBuf {
    log_dir.join(format!("{}.log", sanitize_component(component)))
}

/// Appends one line without relying on the global init. Returns false when the
/// write failed (missing permissions, path is a file, ...). Never panics.
pub fn append(log_dir: &Path, component: &str, level: Level, message: &str) -> bool {
    let path = log_path(log_dir, component);
    let message = truncate_chars(&redact(message), MAX_MESSAGE_CHARS).replace(['\r', '\n'], " ");
    let line = format!("{} [{}] {}\n", utc_timestamp(), level.label(), message);
    append_line(log_dir, &path, line.as_bytes()).is_ok()
}

fn require_plain_log_path(path: &Path, directory: bool) -> io::Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn append_line(log_dir: &Path, path: &Path, line: &[u8]) -> io::Result<()> {
    require_plain_log_path(log_dir, true)?;
    std::fs::create_dir_all(log_dir)?;
    require_plain_log_path(path, false)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    // The launcher and player processes can share this file. Diagnostics must
    // never stall playback waiting for another writer to finish rotation.
    fs2::FileExt::try_lock_exclusive(&file)?;
    let existing = file.seek(SeekFrom::End(0))?;
    if existing.saturating_add(line.len() as u64) <= MAX_FILE_BYTES {
        return file.write_all(line);
    }
    // Leave headroom for future appends instead of rewriting the whole file
    // for every new entry. Even a pre-existing oversized log only costs one
    // bounded tail read. Drop the first (possibly partial) line.
    let keep = (MAX_FILE_BYTES / 2).min(MAX_FILE_BYTES.saturating_sub(line.len() as u64));
    file.seek(SeekFrom::Start(existing.saturating_sub(keep)))?;
    let mut slice = Vec::with_capacity(keep as usize);
    (&mut file).take(keep).read_to_end(&mut slice)?;
    let cut = slice
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|offset| offset + 1)
        .unwrap_or(slice.len());
    file.rewind()?;
    file.write_all(&slice[cut..])?;
    file.write_all(line)?;
    file.set_len((slice.len() - cut + line.len()) as u64)
}

/// UTC timestamp with millisecond precision, e.g. 2026-10-31T12:00:00.123Z.
pub fn utc_timestamp() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn sanitize_component(component: &str) -> String {
    let mut name = String::with_capacity(component.len().min(MAX_COMPONENT_CHARS));
    for ch in component.chars() {
        if name.len() >= MAX_COMPONENT_CHARS {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            name.push(ch.to_ascii_lowercase());
        } else {
            name.push('_');
        }
    }
    if name.is_empty() {
        "app".to_owned()
    } else {
        name
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push_str("...");
    out
}

const SENSITIVE_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "api_key",
    "api-key",
    "apikey",
    "secret",
    "password",
    "passwd",
    "cookie",
    "authorization",
    "auth",
    "session",
    "sessionid",
    "sessionid_ss",
    "sid_tt",
    "sid_guard",
    "dy_auth",
    "acf_auth",
    "acf_stk",
    "ltp0",
    "udb_biztoken",
    "udb_l",
    "udb_uid",
    "sessdata",
    "bili_jct",
    "csrf",
    "csrf_token",
    "jwt",
    "sig",
    "sign",
    "player_token",
    "playertoken",
    "access_key",
];

/// Best-effort credential/URL redaction for diagnostic lines.
///
/// * http(s)/ws(s) URLs keep scheme + host + path but lose userinfo, query and fragment;
/// * key=value / key: value pairs for sensitive keys get value = ***;
/// * Bearer tokens and Cookie header values become ***.
///
/// Room ids, user names and 32-hex session ids are deliberately preserved so
/// operators can correlate events.
pub fn redact(text: &str) -> String {
    static BEARER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)bearer[ \t]+["']?[^\s,"'<>]+"#).expect("diagnostic bearer pattern")
    });
    static URL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(?:https?|wss?)://[^\s"<>]*"#).expect("diagnostic URL pattern")
    });
    // A URL may contain an apostrophe. It can also absorb the word "Bearer"
    // in an adjacent quoted list item, so protect the value before URLs.
    let text = BEARER.replace_all(text, "Bearer ***");
    let mut out = String::with_capacity(text.len());
    let mut offset = 0;
    for found in URL.find_iter(&text) {
        out.push_str(&text[offset..found.start()]);
        out.push_str(&redact_url(found.as_str()));
        offset = found.end();
    }
    out.push_str(&text[offset..]);
    redact_key_values(&out)
}

fn redact_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_owned();
    };
    let scheme = &url[..scheme_end + 3];
    let rest = &url[scheme_end + 3..];
    // Adjacent URLs without whitespace can put the second address's userinfo
    // in what looks like the first address's path. Omit ambiguous groups.
    if rest
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .contains("://")
    {
        return "[URL]".to_owned();
    }
    let authority_end = rest
        .find(|ch: char| matches!(ch, '/' | '?' | '#'))
        .unwrap_or(rest.len());
    let mut authority = &rest[..authority_end];
    if let Some(at) = authority.rfind('@') {
        authority = &authority[at + 1..];
    }
    let path_and_query = &rest[authority_end..];
    let path_end = path_and_query
        .find(['?', '#'])
        .unwrap_or(path_and_query.len());
    let mut out = String::with_capacity(url.len());
    out.push_str(scheme);
    out.push_str(authority);
    out.push_str(&path_and_query[..path_end]);
    if path_and_query.len() > path_end {
        out.push_str(&path_and_query[path_end..path_end + 1]);
        out.push_str("<redacted>");
    }
    out
}

fn is_key_delimiter(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | '\n'
            | '\r'
            | '&'
            | ';'
            | ','
            | '"'
            | '\''
            | '('
            | ')'
            | '{'
            | '}'
            | '['
            | ']'
            | '<'
            | '>'
            | '/'
            | '?'
            | '#'
            | '|'
    )
}

fn is_value_delimiter(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t' | '\n' | '\r' | '&' | ';' | ',' | ')' | '"' | '\'' | '}'
    )
}

fn redact_key_values(text: &str) -> String {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let (start_byte, current) = chars[index];
        let previous_is_delimiter = index == 0 || is_key_delimiter(chars[index - 1].1);
        if current.is_ascii_alphanumeric() && previous_is_delimiter {
            let mut key_end = index;
            while key_end < chars.len()
                && (chars[key_end].1.is_ascii_alphanumeric()
                    || matches!(chars[key_end].1, '_' | '-'))
            {
                key_end += 1;
            }
            let key_end_byte = chars
                .get(key_end)
                .map(|(offset, _)| *offset)
                .unwrap_or(text.len());
            let key = text[start_byte..key_end_byte].to_ascii_lowercase();
            let mut separator = key_end;
            // Structured errors can quote both the field name and the value.
            if index > 0
                && matches!(chars[index - 1].1, '"' | '\'')
                && chars.get(separator).map(|pair| pair.1) == Some(chars[index - 1].1)
            {
                separator += 1;
            }
            let field_end = chars
                .get(separator)
                .map(|pair| pair.0)
                .unwrap_or(text.len());
            while separator < chars.len() && chars[separator].1.is_whitespace() {
                separator += 1;
            }
            if separator < chars.len() && matches!(chars[separator].1, '=' | ':') {
                let is_header = matches!(
                    key.as_str(),
                    "cookie" | "set-cookie" | "authorization" | "proxy-authorization"
                );
                if SENSITIVE_KEYS.contains(&key.as_str()) || is_header {
                    out.push_str(&text[start_byte..field_end]);
                    out.push(chars[separator].1);
                    out.push_str(if chars[separator].1 == '=' {
                        "***"
                    } else {
                        " ***"
                    });
                    let mut value = separator + 1;
                    while value < chars.len() && chars[value].1.is_whitespace() {
                        value += 1;
                    }
                    if is_header {
                        while value < chars.len() && chars[value].1 != '\n' {
                            value += 1;
                        }
                    } else if value < chars.len() && matches!(chars[value].1, '"' | '\'') {
                        let quote = chars[value].1;
                        value += 1;
                        while value < chars.len() && chars[value].1 != quote {
                            if chars[value].1 == '\\' && value + 1 < chars.len() {
                                value += 1;
                            }
                            value += 1;
                        }
                        if value < chars.len() {
                            value += 1;
                        }
                    } else {
                        while value < chars.len() && !is_value_delimiter(chars[value].1) {
                            value += 1;
                        }
                    }
                    index = value;
                    continue;
                }
            }
        }
        out.push(current);
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bearer_cookie_and_sensitive_pairs() {
        assert_eq!(redact("Cookie: SESSDATA=abc; bili_jct=def"), "Cookie: ***");
        assert_eq!(
            redact("Authorization: Bearer abc.def"),
            "Authorization: ***"
        );
        assert_eq!(redact("token=abc123&room=7777"), "token=***&room=7777");
        assert_eq!(redact("password: \"hunter2\""), "password: ***");
        assert_eq!(redact("令牌Bearer   synthetic"), "令牌Bearer ***");
        assert_eq!(redact("普通消息 room=7777"), "普通消息 room=7777");
    }

    #[test]
    fn redacts_url_query_but_keeps_host_and_path() {
        assert_eq!(
            redact("open https://api.example.com/live?token=secret&room=1 now"),
            "open https://api.example.com/live?<redacted> now"
        );
        assert_eq!(
            redact("ws://user:pw@127.0.0.1:7777/ws?key=1"),
            "ws://127.0.0.1:7777/ws?<redacted>"
        );
    }

    #[test]
    fn quoted_diagnostics_keep_adjacent_credentials_out_of_url_paths() {
        for sample in [
            "['https://example.invalid/one','https://SYNTH_USER@example.invalid/two']",
            "['https://example.invalid/one','Bearer SYNTH_VALUE']",
            "https://example.invalid/o'ne?trace=SYNTH_QUERY",
            "https://example.invalid/one?trace=a'SYNTH_QUERY",
        ] {
            let output = redact(&format!("input={sample} room=123"));
            assert!(!output.contains("SYNTH_"));
            assert!(output.ends_with(" room=123"));
        }
    }

    #[test]
    fn persisted_diagnostics_hide_mixed_schemes_and_structured_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let sample = concat!(
            "连接 WSS://SYNTH_USER@example.invalid/房间#SYNTH_FRAGMENT ",
            "HTTPS://example.invalid/play?trace=SYNTH_QUERY bEaReR\t  SYNTH_TOKEN ",
            r#"{"sessionid_ss":"SYNTH_A\"SYNTH_B","acf_stk":"SYNTH_C"}"#,
            " udb_biztoken=\tSYNTH_HUYA bili_jct=SYNTH_BILI room=123"
        );
        assert!(append(dir.path(), "login", Level::Warn, sample));
        let text = std::fs::read_to_string(log_path(dir.path(), "login")).unwrap();
        assert!(!text.contains("SYNTH_"));
        assert!(text.contains("WSS://example.invalid/房间#<redacted>"));
        assert!(text.contains("HTTPS://example.invalid/play?<redacted>"));
        assert!(text.contains("room=123"));
    }

    #[test]
    fn component_names_are_sanitised() {
        assert_eq!(sanitize_component("relay"), "relay");
        assert_eq!(sanitize_component("Overlay/../x"), "overlay____x");
        assert_eq!(sanitize_component(""), "app");
        assert!(sanitize_component(&"a".repeat(80)).len() <= MAX_COMPONENT_CHARS);
    }

    #[test]
    fn bounded_append_keeps_newest_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = log_path(dir.path(), "relay");
        for index in 0..4000 {
            assert!(append(
                dir.path(),
                "relay",
                Level::Info,
                &format!("line-{index}-{}", "x".repeat(40))
            ));
        }
        let metadata = std::fs::metadata(&path).unwrap();
        assert!(metadata.len() <= MAX_FILE_BYTES, "size {}", metadata.len());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("line-3999-"), "newest line must survive");
        assert!(!text.contains("line-0-"), "oldest line must be dropped");
    }

    #[test]
    fn oversized_log_rotates_from_tail_and_skips_locked_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = log_path(dir.path(), "login");
        let mut file = std::fs::File::create(&path).unwrap();
        file.seek(SeekFrom::Start(MAX_FILE_BYTES * 16)).unwrap();
        file.write_all(b"partial\nlast complete\n").unwrap();
        fs2::FileExt::try_lock_exclusive(&file).unwrap();
        assert!(!append(dir.path(), "login", Level::Info, "busy"));
        drop(file);
        assert!(append(dir.path(), "login", Level::Info, "new\r\nline"));
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.starts_with("last complete\n"));
        assert!(text.ends_with("new  line\n"));
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn failed_writes_are_silent_and_return_false() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("blocked");
        std::fs::write(&file, b"x").unwrap();
        assert!(!append(&file, "relay", Level::Info, "hello"));
    }

    #[test]
    fn timestamps_are_utc_iso8601() {
        let timestamp = utc_timestamp();
        assert!(timestamp.ends_with('Z'));
        assert_eq!(timestamp.len(), 24, "{timestamp}");
        assert!(timestamp.contains('T'));
    }
}
