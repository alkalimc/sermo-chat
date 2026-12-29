//! All persisted fields are closed enums or counters. Neither the writer nor
//! the report reader accepts a message, identity, URL, credential or error body.
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const LIMIT: u64 = 512 * 1024;
const FILE: &str = "events.jsonl";
const PREVIOUS: &str = "events.jsonl.1";
const FILES: &[&str] = &[
    FILE,
    PREVIOUS,
    "environment.json",
    "sermo.log",
    "sermo.log.1",
    "dramatis.log",
    "dramatis.log.1",
];

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    Direct,
    Group,
    Interject,
    Opening,
    Host,
    Wrapup,
    Storage,
    Settings,
    Endpoint,
    Corpus,
    Media,
    Client,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Completed,
    Slow,
    InvalidInput,
    Unavailable,
    Missing,
    Busy,
    Conflict,
    Locked,
    NeedsMigration,
    NewerSave,
    NoEndpoint,
    NotificationHidden,
    NotificationQueued,
    Refused,
    TimedOut,
    LeakCut,
    UnknownMember,
    MissingGroup,
    RestoreFailed,
    Failed,
    WrapupSkipped,
    WrapupMissingCall,
    WrapupEmpty,
    ContextExceeded,
    RateLimited,
    StartupFailed,
    ConnectFailed,
    HeadersFailed,
    StreamEnded,
    Cancelled,
    NotificationFailed,
    InvalidKey,
    Address,
    UnknownModel,
    UnsupportedImage,
    UnsupportedDocument,
    Keychain,
    Io,
    Endpoint,
    NotImplemented,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Startup,
    ModelRequest,
    HttpProbe,
    HttpGet,
    HttpPost,
    ScreenLock,
    Notification,
    DevicePreference,
    Channels,
    History,
    SharedItems,
    Search,
    ChatPreference,
    Portrait,
    Group,
    Roster,
    Memory,
    Quota,
    Presence,
    LogOut,
    TestEndpoint,
    FetchModels,
    Profile,
    Role,
    Key,
    Network,
    NewSave,
    CheckSave,
    SwitchSave,
    CopySave,
    ImportSave,
    ExportSave,
    DeleteSave,
    RenameSave,
    Unlock,
    Password,
    Storage,
    Corpus,
    Plugin,
    Settings,
    Send,
    Forward,
    Rewind,
    Regenerate,
    DeleteMessage,
    Update,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Json,
    Boilerplate,
    Canned,
    Empty,
    Other,
}

/// The selected policy, not a claim that a system proxy matched this host.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Loopback,
    Direct,
    System,
    Manual,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub at_ms: i64,
    pub area: Area,
    pub event: Event,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<Rule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<Operation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calls: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_text_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
    /// Process-local sequence number, unrelated to any save or participant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_event_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compacted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messages: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
}

impl Record {
    pub fn new(at_ms: i64, area: Area, event: Event) -> Self {
        Self {
            at_ms,
            area,
            event,
            operation: None,
            rule: None,
            elapsed_ms: None,
            calls: None,
            first_text_ms: None,
            input_tokens: None,
            cache_read_tokens: None,
            output_tokens: None,
            route: None,
            turn: None,
            http_status: None,
            first_event_ms: None,
            streaming: None,
            compacted: None,
            messages: None,
            tool_calls: None,
            cache_write_tokens: None,
        }
    }
}

pub fn enabled(dir: &Path) -> bool {
    let Some(root) = dir.parent() else {
        return false;
    };
    match config_file::get::<bool>(root, "diagnostics") {
        Ok(Some(on)) => on,
        Ok(None) => {
            matches!(root.join("diagnostics.off").symlink_metadata(), Err(e) if e.kind()==io::ErrorKind::NotFound)
        }
        Err(_) => false,
    }
}

fn regular(file: &Path) -> bool {
    file.symlink_metadata().is_ok_and(|m| m.is_file())
}

fn checked_open(path: &Path, append: bool) -> io::Result<File> {
    if path.symlink_metadata().is_ok() && !regular(path) {
        return Err(io::Error::other("not a diagnostics file"));
    }
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).append(append);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn lock(dir: &Path) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("invalid diagnostics directory"));
    }
    let file = checked_open(&dir.join("diagnostics.lock"), false)?;
    file.lock()?;
    Ok(file)
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn set_enabled(dir: &Path, on: bool) -> io::Result<()> {
    let _lock = lock(dir)?;
    config_file::set(
        dir.parent()
            .ok_or_else(|| io::Error::other("invalid logs path"))?,
        "diagnostics",
        &on,
    )
}

/// A failed log write must never turn a successful chat into an error.
pub fn record(dir: &Path, entry: Record) {
    if !enabled(dir) {
        return;
    }
    let _ = write(dir, entry);
}

fn write(dir: &Path, entry: Record) -> io::Result<()> {
    let _lock = lock(dir)?;
    if !enabled(dir) {
        return Ok(());
    }
    let mut line = serde_json::to_vec(&entry)?;
    line.push(b'\n');
    let path = dir.join(FILE);
    if path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() + line.len() as u64 > LIMIT)
    {
        remove(&dir.join(PREVIOUS))?;
        fs::rename(&path, dir.join(PREVIOUS))?;
    }
    checked_open(&path, true)?.write_all(&line)
}

/// Never include the old plaintext log, plugin output or unvalidated fields.
/// Re-serialize each record even if the log was edited outside the app.
pub fn recent(dir: &Path) -> Vec<Record> {
    if !enabled(dir) || !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return vec![];
    }
    let mut rows = Vec::new();
    for file in [FILE, PREVIOUS] {
        let path = dir.join(file);
        if !regular(&path) {
            continue;
        }
        let Ok(input) = File::open(path) else {
            continue;
        };
        let mut bytes = Vec::new();
        if input.take(LIMIT).read_to_end(&mut bytes).is_err() {
            continue;
        }
        for line in bytes.rsplit(|b| *b == b'\n') {
            if let Ok(row) = serde_json::from_slice::<Record>(line) {
                rows.push(row);
                if rows.len() == 20 {
                    return rows;
                }
            }
        }
    }
    rows
}

/// Write the latest separately curated environment snapshot. Never read a
/// snapshot back into a shareable report, even from an earlier installation.
pub fn write_environment(dir: &Path, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() as u64 > LIMIT || !enabled(dir) {
        return Ok(());
    }
    let _lock = lock(dir)?;
    if !enabled(dir) {
        return Ok(());
    }
    let mut file = checked_open(&dir.join("environment.json"), false)?;
    file.set_len(0)?;
    file.write_all(bytes)
}

// Older clients redirected plugin stderr to a log per plugin.
fn managed(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut logs = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue };
        let old_plugin = name
            .strip_prefix("plugin-")
            .and_then(|s| s.strip_suffix(".log"))
            .is_some_and(|s| {
                !s.is_empty()
                    && s.len() <= 32
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            });
        if (FILES.contains(&name) || old_plugin) && item.file_type()?.is_file() {
            logs.push(item.path());
        }
    }
    Ok(logs)
}

pub fn has_logs(dir: &Path) -> bool {
    dir.symlink_metadata().is_ok_and(|m| m.is_dir())
        && managed(dir).is_ok_and(|files| !files.is_empty())
}

pub fn clear(dir: &Path) -> io::Result<()> {
    let _lock = lock(dir)?;
    for path in managed(dir)? {
        remove(&path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn add(dir: &Path, n: i64) {
        record(dir, Record::new(n, Area::Direct, Event::Failed));
    }
    #[test]
    fn clear_also_finds_old_plugin_stderr() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("logs");
        set_enabled(&dir, false).unwrap();
        let path = dir.join("plugin-dice-1.log");
        fs::write(&path, "secret").unwrap();
        fs::write(dir.join("plugin-other.log.bak"), "keep").unwrap();
        assert!(has_logs(&dir));
        clear(&dir).unwrap();
        assert!(!path.exists() && !has_logs(&dir));
        assert!(dir.join("plugin-other.log.bak").exists());
    }

    #[test]
    fn disables_across_restarts_and_only_clears_known_files() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("logs");
        add(&dir, 1);
        assert!(has_logs(&dir));
        set_enabled(&dir, false).unwrap();
        add(&dir, 2);
        assert!(recent(&dir).is_empty());
        set_enabled(&dir, true).unwrap();
        assert_eq!(recent(&dir).len(), 1);
        fs::write(dir.join("sermo.log"), "legacy").unwrap();
        fs::write(dir.join("other"), "keep").unwrap();
        clear(&dir).unwrap();
        assert!(!has_logs(&dir));
        assert!(dir.join("other").exists());
    }
    #[test]
    fn reports_only_validated_records_even_after_rotation() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("logs");
        add(&dir, 1);
        File::options()
            .write(true)
            .open(dir.join(FILE))
            .unwrap()
            .set_len(LIMIT)
            .unwrap();
        add(&dir, 2);
        fs::write(dir.join("sermo.log"), "secret").unwrap();
        let mut file = checked_open(&dir.join(FILE), true).unwrap();
        writeln!(
            file,
            r#"{{"at_ms":0,"area":"direct","event":"failed","text":"secret"}}"#
        )
        .unwrap();
        writeln!(file, "secret").unwrap();
        assert_eq!(recent(&dir).len(), 2);
        assert!(
            !serde_json::to_string(&recent(&dir))
                .unwrap()
                .contains("secret")
        );
        for n in 3..30 {
            add(&dir, n);
        }
        assert_eq!(recent(&dir).len(), 20);
        assert_eq!(recent(&dir)[0].at_ms, 29);
    }
}
