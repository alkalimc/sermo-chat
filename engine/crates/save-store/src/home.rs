//! The home directory (default `~/.sermo`): everything the app keeps on this machine.
//!
//! Where it is, in order: `$SERMO_HOME`; else the folder the user chose in the app,
//! written as a one-line pointer file `home` in the platform's per-user config folder
//! ([`config_dir`]: `~/Library/Application Support/sermo` on macOS, `%APPDATA%\sermo`
//! on Windows, `$XDG_CONFIG_HOME/sermo` or `~/.config/sermo` elsewhere); else
//! `~/.sermo`. The pointer cannot live in the home, which is what it locates.
//!
//! ```text
//! settings.toml    device preferences, network, profiles, roles and optional calibration overrides
//! saves/<name>.sqlite  one world per save: everything that changes with play
//! current_save     the name of the save a process opens when it starts (empty: none)
//! update_cache.json  the last successful update check: time, version, release page
//! corpus_path      optional: the full path of the corpus the user chose in the app
//! uploads/         pictures the user chose (theirs, a group's), named by content hash
//! media/           avatars and media previews: a bounded cache, never archived
//! plugins/         optional: one folder per plugin (`plugin.toml`), grants are in settings.toml
//! prompts/         optional local overrides, `<subject>.yaml` = { slot: body }
//! <pack>.folio     the corpus, unless `SERMO_FOLIO` points elsewhere
//! ```

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::update::Checked;
use api::views::{InterfaceLanguage, NetworkSetting};

mod notifications;

fn configured(key: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(key).filter(|v| !v.is_empty())
}

/// Read once per notification for every platform. Unreadable settings
/// keep message content private and the process running.
pub struct Desktop {
    pub notifications: bool,
    pub preview: bool,
    pub badge: bool,
    pub background: bool,
    pub show_tray: bool,
    pub warn_quit: bool,
}
impl Home {
    pub fn desktop(&self) -> Desktop {
        let file = config_file::read(self.root()).ok();
        let enabled = |k: &str| {
            file.as_ref()
                .is_some_and(|doc| doc.get(k).is_none_or(|v| v.as_bool() == Some(true)))
        };
        Desktop {
            notifications: enabled("notifications"),
            preview: enabled("notification_preview"),
            badge: enabled("unread_badge"),
            show_tray: enabled("show_tray"),
            warn_quit: file
                .as_ref()
                .and_then(|d| d.get("warn_quit"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            background: file
                .as_ref()
                .and_then(|doc| doc.get("run_in_background"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
        }
    }
}

/// Overrides the home directory.
pub const HOME_ENV: &str = "SERMO_HOME";
/// The save a fresh home starts with.
pub const DEFAULT_SAVE: &str = "default";
/// Overrides which corpus is opened.
pub const FOLIO_ENV: &str = "SERMO_FOLIO";
/// Overrides the folder that holds the pointer to a chosen home (portable setups, tests).
pub const CONFIG_ENV: &str = "SERMO_CONFIG";
/// The pointer file in [`config_dir`].
const POINTER: &str = "home";

/// Which save a process starts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    Open(String),
    /// Ask the user. `missing` is the recorded save that no longer exists, to say so.
    Pick {
        missing: Option<String>,
    },
}

/// The user's home directory: `%USERPROFILE%` on Windows, `$HOME` elsewhere.
pub fn user_home() -> Option<PathBuf> {
    #[cfg(windows)]
    let var = "USERPROFILE";
    #[cfg(not(windows))]
    let var = "HOME";
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The platform's per-user config folder for this app, where the pointer to a chosen home
/// is kept. `$SERMO_CONFIG` replaces it.
pub fn config_dir() -> Option<PathBuf> {
    configured(CONFIG_ENV)
        .map(PathBuf::from)
        .or_else(platform_config_dir)
}

#[cfg(target_os = "macos")]
fn platform_config_dir() -> Option<PathBuf> {
    user_home().map(|h| h.join("Library").join("Application Support").join("sermo"))
}

#[cfg(windows)]
fn platform_config_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(|a| PathBuf::from(a).join("sermo"))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| user_home().map(|h| h.join(".config")))
        .map(|d| d.join("sermo"))
}

/// What follows a leading `~/` (also `~\` on Windows), if the path starts with one.
pub fn tilde_rest(path: &str) -> Option<&str> {
    #[cfg(windows)]
    if let Some(rest) = path.strip_prefix("~\\") {
        return Some(rest);
    }
    path.strip_prefix("~/")
}

/// A path as typed: a leading `~/` (also `~\` on Windows) is the user's home directory.
pub fn expand_tilde(path: &str) -> PathBuf {
    match (tilde_rest(path), user_home()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => path.into(),
    }
}

/// Where a home came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `~/.sermo`.
    Default,
    /// The folder the user chose in the app.
    Chosen,
    /// `$SERMO_HOME` or a path given on the command line: the app cannot move it.
    Override,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    root: PathBuf,
    source: Source,
    /// Where the pointer to a chosen home is kept; `None`: the home cannot be moved.
    config: Option<PathBuf>,
    /// The chosen folder that could not be used (gone, or on a drive that is not there);
    /// the default home is in use instead.
    unavailable: Option<PathBuf>,
    /// A temporary session borrows a credential namespace read-only. Its
    /// settings file, advisory lock and revision must remain inseparable.
    borrowed_endpoints: Option<PathBuf>,
}

/// Owns a fresh home until the session and all of its database handles are dropped.
pub struct TemporaryHome {
    _dir: tempfile::TempDir,
    home: Home,
}

impl TemporaryHome {
    /// Carry over connection settings and parameters only. Never reuse a save,
    /// a current-save pointer, or a previous process's temporary directory.
    pub fn new(source: &Home) -> io::Result<Self> {
        let dir = tempfile::Builder::new().prefix("sermo-fresh-").tempdir()?;
        let mut home = Home::new(dir.path());
        home.create()?;
        let endpoints = source.endpoints();
        // A fresh session can import old settings but must never write to its source.
        home.borrowed_endpoints = Some(if endpoints.try_exists()? {
            std::fs::copy(&endpoints, home.endpoints())?;
            endpoints
        } else {
            home.import_settings_from(source.root())?;
            home.endpoints()
        });
        crate::saves::create(&home, DEFAULT_SAVE).map_err(io::Error::other)?;
        Ok(Self { _dir: dir, home })
    }

    /// Keep this guard alive for as long as its home is in use.
    pub fn home(&self) -> Home {
        self.home.clone()
    }
}

/// Use owner-only permissions from the moment a private directory is created.
/// Do not change modes on pre-existing folders chosen by the user.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(path)
}

#[cfg(unix)]
fn restrict_default_root(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    // Only the built-in directory is ours. Never chmod a symlink target
    // or a different file swapped in between inspection and opening.
    let original = path.symlink_metadata()?;
    if !original.is_dir() || original.mode() & 0o077 == 0 {
        return Ok(());
    }
    let dir = std::fs::File::open(path)?;
    let opened = dir.metadata()?;
    if (original.dev(), original.ino()) != (opened.dev(), opened.ino()) {
        return Err(io::Error::other("application directory changed"));
    }
    dir.set_permissions(std::fs::Permissions::from_mode(opened.mode() & !0o077))
}

/// `~/.sermo`.
pub fn default_root() -> PathBuf {
    user_home().unwrap_or_else(|| ".".into()).join(".sermo")
}

impl Home {
    /// A home at exactly `root`, which the app does not move.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            source: Source::Override,
            config: None,
            unavailable: None,
            borrowed_endpoints: None,
        }
    }

    /// `$SERMO_HOME`, else the folder the user chose, else `~/.sermo`.
    pub fn from_env() -> Self {
        if let Some(dir) = configured(HOME_ENV) {
            return Self::new(dir);
        }
        Self::locate(config_dir())
    }

    /// The home the pointer in `config` names, else `~/.sermo`. A pointer to a folder
    /// that is not there leaves the default in use and is remembered in
    /// [`unavailable`](Self::unavailable): starting empty somewhere else without a word
    /// would look like lost data.
    pub fn locate(config: Option<PathBuf>) -> Self {
        let chosen = config
            .as_ref()
            .and_then(|dir| std::fs::read_to_string(dir.join(POINTER)).ok())
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .map(|text| expand_tilde(&text));
        let (root, source, unavailable) = match chosen {
            Some(path) if path.is_absolute() && path.is_dir() => (path, Source::Chosen, None),
            Some(path) => (default_root(), Source::Default, Some(path)),
            None => (default_root(), Source::Default, None),
        };
        Self {
            root,
            source,
            config,
            unavailable,
            borrowed_endpoints: None,
        }
    }

    pub fn source(&self) -> Source {
        self.source
    }

    pub fn unavailable(&self) -> Option<&Path> {
        self.unavailable.as_deref()
    }

    /// Whether the app may point the next start somewhere else.
    pub fn can_relocate(&self) -> bool {
        self.source != Source::Override && self.config.is_some()
    }

    /// Point the next start at `root`; `None` returns to `~/.sermo`. The pointer is
    /// written whole, then renamed in; it is the one file this removes, and only to
    /// return to the default.
    pub fn choose_root(&self, root: Option<&Path>) -> io::Result<()> {
        let config = self
            .config
            .as_ref()
            .filter(|_| self.source != Source::Override)
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "the home is fixed"))?;
        let file = config.join(POINTER);
        match root {
            Some(root) => {
                create_private_dir(config)?;
                let tmp = config.join(format!("{POINTER}.{}.tmp", std::process::id()));
                std::fs::write(&tmp, root.to_string_lossy().as_bytes())?;
                std::fs::rename(&tmp, file)
            }
            None => match std::fs::remove_file(file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        }
    }

    /// A home at `root` whose pointer lives in `config`; as `locate` would build it.
    pub fn with_pointer(root: impl Into<PathBuf>, config: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            source: Source::Default,
            config: Some(config.into()),
            unavailable: None,
            borrowed_endpoints: None,
        }
    }

    /// Shared by desktop, terminal and setup before the first write.
    pub fn prepare_root(&self) -> io::Result<()> {
        create_private_dir(self.root())?;
        #[cfg(unix)]
        if self.source == Source::Default && self.root == default_root() {
            restrict_default_root(self.root())?;
        }
        Ok(())
    }

    /// Create the directory layout (idempotent).
    pub fn create(&self) -> io::Result<()> {
        self.prepare_root()?;
        for dir in [
            self.logs(),
            self.avatars(),
            self.uploads(),
            self.tts(),
            self.prompts(),
            self.saves(),
        ] {
            create_private_dir(&dir)?;
        }
        self.import_settings_from(self.root())
    }

    /// Collect application preferences on the first launch after the layout
    /// change. The source documents remain untouched, and are never re-merged.
    pub fn import_settings(&self) -> io::Result<()> {
        self.prepare_root()?;
        self.import_settings_from(self.root())
    }

    fn import_settings_from(&self, source: &Path) -> io::Result<()> {
        let path = self.root.join(config_file::NAME);
        if path.try_exists()? {
            return Ok(());
        }
        let names = [
            "endpoints.toml",
            "params.toml",
            "network.toml",
            "interface_language",
            "update_check",
            "diagnostics.off",
            "plugins/enabled.toml",
        ];
        if !names.iter().any(|name| source.join(name).exists()) {
            return Ok(());
        }
        let mut file = config_file::Edit::open(&self.root)?;
        if file.original().is_some() {
            return Ok(());
        }
        for name in names {
            let path = source.join(name);
            if !path.try_exists()? {
                continue;
            }
            if name == "diagnostics.off" {
                file.put("diagnostics", &false)?;
                continue;
            }
            let raw = std::fs::read_to_string(path)?;
            match name {
                "endpoints.toml" => {
                    let mut doc: toml::Table = toml::from_str(&raw).map_err(io::Error::other)?;
                    // The retired read-aloud profile stays in the original file.
                    let raw = if doc
                        .get_mut("roles")
                        .and_then(toml::Value::as_table_mut)
                        .and_then(|roles| roles.remove("tts"))
                        .is_some()
                    {
                        toml::to_string(&doc).map_err(io::Error::other)?
                    } else {
                        raw
                    };
                    api::endpoints::Endpoints::from_toml(&raw).map_err(io::Error::other)?;
                    file.merge(&raw, &[])?;
                }
                "plugins/enabled.toml" => file.put(
                    "plugins",
                    &toml::from_str::<toml::Table>(&raw).map_err(io::Error::other)?,
                )?,
                "params.toml" => file.merge(&raw, &[])?,
                "network.toml" => file.put(
                    "network",
                    &toml::from_str::<NetworkSetting>(&raw).map_err(io::Error::other)?,
                )?,
                "interface_language" => file.put("language", raw.trim())?,
                "update_check" => file.put("update_check", &(raw.trim() == "on"))?,
                _ => unreachable!(),
            }
        }
        file.commit()
    }
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn endpoints(&self) -> PathBuf {
        self.borrowed_endpoints
            .clone()
            .unwrap_or_else(|| self.root.join(config_file::NAME))
    }

    /// Borrowed endpoint settings may only be edited in their original home.
    pub fn can_edit_endpoints(&self) -> bool {
        self.borrowed_endpoints.is_none()
    }

    pub fn params(&self) -> PathBuf {
        self.root.join(config_file::NAME)
    }

    /// The world database of the save to open at start, when there is one.
    pub fn world(&self) -> Option<PathBuf> {
        self.current_save().map(|name| self.save_path(&name))
    }

    pub fn saves(&self) -> PathBuf {
        self.root.join("saves")
    }

    pub fn save_path(&self, name: &str) -> PathBuf {
        self.saves().join(format!("{name}.sqlite"))
    }

    /// What a process does about saves at start. The app and the terminal both read this
    /// once and keep what they opened until restarted, so they agree on the last save
    /// without sharing a live one.
    ///
    /// The file `current_save` names the last save used. A home from before the file
    /// existed has none and opens the `default` save if there is one. A file that is
    /// empty (the user logged out) or that names a save which is gone (renamed or deleted
    /// elsewhere) leaves the choice to the user.
    pub fn start_save(&self) -> Start {
        let recorded = match std::fs::read_to_string(self.root.join("current_save")) {
            Ok(text) => Some(text.trim().to_owned()),
            Err(_) => None,
        };
        match recorded {
            None if self.save_path(DEFAULT_SAVE).is_file() => Start::Open(DEFAULT_SAVE.into()),
            None => Start::Pick { missing: None },
            Some(name) if name.is_empty() => Start::Pick { missing: None },
            Some(name) if self.save_path(&name).is_file() => Start::Open(name),
            Some(name) => Start::Pick {
                missing: Some(name),
            },
        }
    }

    /// The save a process opens at start, if there is one to open.
    pub fn current_save(&self) -> Option<String> {
        match self.start_save() {
            Start::Open(name) => Some(name),
            Start::Pick { .. } => None,
        }
    }

    /// Record the save the next process opens (written whole, then renamed in).
    pub fn set_current_save(&self, name: &str) -> io::Result<()> {
        let _lock = self.selection_lock()?;
        self.stage_selection(name.as_bytes())?
            .persist(self.root.join("current_save"))?;
        Ok(())
    }

    fn selection_lock(&self) -> io::Result<std::fs::File> {
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join("selection.lock"))?;
        file.try_lock()?;
        Ok(file)
    }

    fn stage_selection(&self, bytes: &[u8]) -> io::Result<tempfile::NamedTempFile> {
        let mut tmp = tempfile::Builder::new()
            .suffix(".tmp")
            .tempfile_in(&self.root)?;
        tmp.write_all(bytes)?;
        Ok(tmp)
    }

    /// Log out: the next process starts at the save picker.
    pub fn clear_current_save(&self) -> io::Result<()> {
        self.set_current_save("")
    }

    pub fn interface_language(&self) -> Option<InterfaceLanguage> {
        match config_file::get::<String>(&self.root, "language")
            .ok()??
            .as_str()
        {
            "corpus" => Some(InterfaceLanguage::Corpus),
            "en" => Some(InterfaceLanguage::English),
            "zh" => Some(InterfaceLanguage::Chinese),
            _ => None,
        }
    }
    pub fn set_interface_language(&self, language: InterfaceLanguage) -> io::Result<()> {
        config_file::set(
            &self.root,
            "language",
            match language {
                InterfaceLanguage::Corpus => "corpus",
                InterfaceLanguage::English => "en",
                InterfaceLanguage::Chinese => "zh",
            },
        )
    }
    pub fn auto_update_check(&self) -> bool {
        config_file::get::<bool>(&self.root, "update_check")
            .ok()
            .flatten()
            .unwrap_or(false)
    }
    pub fn update_check_asked(&self) -> bool {
        config_file::get::<bool>(&self.root, "update_check")
            .ok()
            .flatten()
            .is_some()
    }
    pub fn set_auto_update_check(&self, auto: bool) -> io::Result<()> {
        config_file::set(&self.root, "update_check", &auto)
    }

    pub fn network(&self) -> NetworkSetting {
        config_file::get(&self.root, "network")
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    pub fn set_network(&self, setting: &NetworkSetting) -> io::Result<()> {
        config_file::update_group(&self.root, "network", setting)
    }
    pub fn auto_lock_minutes(&self) -> Option<u32> {
        config_file::get(&self.root, "auto_lock_minutes")
            .ok()
            .flatten()
    }
    pub fn set_auto_lock_minutes(&self, minutes: u32) -> io::Result<()> {
        config_file::set(&self.root, "auto_lock_minutes", &minutes)
    }

    pub fn theme(&self) -> Option<String> {
        config_file::get(&self.root, "theme").ok().flatten()
    }
    pub fn set_theme(&self, theme: &str) -> io::Result<()> {
        config_file::set(&self.root, "theme", theme)
    }

    /// The last successful update check, if one was kept and is readable.
    pub fn update_cache(&self) -> Option<Checked> {
        serde_json::from_slice(&std::fs::read(self.root.join("update_cache.json")).ok()?).ok()
    }

    pub fn set_update_cache(&self, checked: &Checked) -> io::Result<()> {
        self.write_whole("update_cache.json", &serde_json::to_vec(checked)?)
    }

    /// Write a file whole, then rename it in.
    fn write_whole(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let tmp = self.root.join(format!("{name}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, self.root.join(name))
    }

    /// The corpus the user chose in the app, if the file is still there.
    pub fn chosen_corpus(&self) -> Option<PathBuf> {
        let text = std::fs::read_to_string(self.root.join("corpus_path")).ok()?;
        let path = PathBuf::from(text.trim());
        path.is_file().then_some(path)
    }

    /// Remember the corpus to open at the next start (written whole, then renamed in).
    pub fn set_chosen_corpus(&self, path: &Path) -> io::Result<()> {
        let _lock = self.selection_lock()?;
        self.stage_selection(path.to_string_lossy().as_bytes())?
            .persist(self.root.join("corpus_path"))?;
        Ok(())
    }

    /// Stage every write before logout. An interrupted switch can leave the
    /// old corpus at the picker, but never the new corpus with the old save.
    /// A failed second rename restores the exact previous marker, including
    /// its absence (legacy homes implicitly open the default save).
    pub fn switch_corpus(&self, path: &Path) -> io::Result<()> {
        let _lock = self.selection_lock()?;
        let current = self.root.join("current_save");
        let previous = match std::fs::read(&current) {
            Ok(bytes) => Some(self.stage_selection(&bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let corpus = self.stage_selection(path.to_string_lossy().as_bytes())?;
        self.stage_selection(b"")?.persist(&current)?;
        if let Err(e) = corpus.persist(self.root.join("corpus_path")) {
            if let Some(previous) = previous {
                previous.persist(current)?;
            } else {
                std::fs::remove_file(current)?;
            }
            return Err(e.into());
        }
        Ok(())
    }

    /// Diagnostics: what a turn that ended without a reply leaves behind.
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn media(&self) -> PathBuf {
        self.root.join("media")
    }

    /// Pictures the user chose (their own, a group's). Not under `media/`: that is a cache
    /// that evicts, and these cannot be fetched again.
    pub fn uploads(&self) -> PathBuf {
        self.root.join("uploads")
    }

    pub fn avatars(&self) -> PathBuf {
        self.media().join("avatar")
    }

    pub fn tts(&self) -> PathBuf {
        self.media().join("tts")
    }

    /// Plugins, one folder each, off until the user turns them on.
    pub fn plugins(&self) -> PathBuf {
        self.root.join("plugins")
    }

    pub fn prompts(&self) -> PathBuf {
        self.root.join("prompts")
    }

    /// The corpus to open at startup: `SERMO_FOLIO`, else the one the user chose, else
    /// the `.folio` in the home directory. `None` means the app must ask the user for a file.
    pub fn resolve_folio(&self) -> Option<PathBuf> {
        configured(FOLIO_ENV)
            .map(PathBuf::from)
            .or_else(|| self.chosen_corpus())
            .or_else(|| self.folio_in_home())
    }

    /// The `.folio` in the home directory; the newest when there are several.
    pub fn folio_in_home(&self) -> Option<PathBuf> {
        let entries = std::fs::read_dir(&self.root).ok()?;
        entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "folio") && p.is_file())
            .max_by_key(|p| {
                std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_homes_have_independent_saves_and_only_copy_settings() {
        let source_dir = tempfile::tempdir().unwrap();
        let source = Home::new(source_dir.path());
        source.create().unwrap();
        source.set_theme("dark").unwrap();
        source.set_auto_update_check(false).unwrap();
        std::fs::write(source.save_path("private"), "original").unwrap();
        source.set_current_save("private").unwrap();
        let a = TemporaryHome::new(&source).unwrap();
        let b = TemporaryHome::new(&source).unwrap();
        let home = a.home();
        assert_ne!(home.root(), b.home().root());
        assert_eq!(home.current_save().as_deref(), Some(DEFAULT_SAVE));
        world::World::open_existing(home.world().unwrap(), None).unwrap();
        assert!(!home.save_path("private").exists());
        assert!(!home.root().join("endpoints.toml").exists());
        assert_eq!(home.endpoints(), source.endpoints());
        assert!(!home.can_edit_endpoints());
        assert!(source.can_edit_endpoints());
        assert_eq!(
            std::fs::read(home.root().join(config_file::NAME)).unwrap(),
            std::fs::read(source.root().join(config_file::NAME)).unwrap()
        );
        drop(a);
        assert!(!home.root().exists());
        assert!(b.home().world().unwrap().is_file());
        assert_eq!(std::fs::read(source.world().unwrap()).unwrap(), b"original");
    }

    #[test]
    fn fresh_import_leaves_the_old_home_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("endpoints.toml");
        let raw = "profile = []\n";
        std::fs::write(&old, raw).unwrap();
        std::fs::write(dir.path().join("interface_language"), "en").unwrap();
        let src = Home::new(dir.path());
        let tmp = TemporaryHome::new(&src).unwrap();
        assert!(!src.endpoints().exists());
        assert_eq!(std::fs::read_to_string(old).unwrap(), raw);
        assert!(tmp.home().endpoints().exists());
        assert!(matches!(
            tmp.home().interface_language(),
            Some(InterfaceLanguage::English)
        ));
    }

    #[test]
    fn joins_old_preferences_once_and_preserves_credential_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("endpoints.toml"), "profile = []").unwrap();
        std::fs::write(root.join("interface_language"), "en").unwrap();
        std::fs::write(root.join("diagnostics.off"), "").unwrap();
        std::fs::write(root.join("params.toml"), "[media]\ncache_gb = 1").unwrap();
        let home = Home::new(root);
        home.create().unwrap();
        assert!(matches!(
            home.interface_language(),
            Some(InterfaceLanguage::English)
        ));
        assert_eq!(
            config_file::get::<bool>(root, "diagnostics").unwrap(),
            Some(false)
        );
        home.set_interface_language(InterfaceLanguage::Corpus)
            .unwrap();
        home.create().unwrap();
        assert!(matches!(
            home.interface_language(),
            Some(InterfaceLanguage::Corpus)
        ));
        let text = std::fs::read_to_string(home.endpoints()).unwrap();
        assert!(text.contains("profile") && text.contains("cache_gb"));
    }

    #[test]
    fn tilde_is_the_user_home() {
        assert_eq!(tilde_rest("~/x/y"), Some("x/y"));
        assert_eq!(tilde_rest("x/~/y"), None);
        assert_eq!(tilde_rest("~x"), None);
        #[cfg(windows)]
        assert_eq!(tilde_rest("~\\x"), Some("x"));
        #[cfg(not(windows))]
        assert_eq!(tilde_rest("~\\x"), None);
        if let Some(home) = user_home() {
            assert_eq!(expand_tilde("~/a"), home.join("a"));
        }
        assert_eq!(expand_tilde("/a/b"), PathBuf::from("/a/b"));
    }

    #[cfg(unix)]
    #[test]
    fn private_layout_respects_chosen_folders_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir().unwrap();
        let home = Home::new(tmp.path().join("data"));
        home.create().unwrap();
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        for dir in [
            home.root(),
            &home.saves(),
            &home.logs(),
            &home.uploads(),
            &home.media(),
        ] {
            assert_eq!(mode(dir), 0o700);
        }
        std::fs::set_permissions(home.root(), std::fs::Permissions::from_mode(0o750)).unwrap();
        home.create().unwrap();
        let link = tmp.path().join("link");
        symlink(home.root(), &link).unwrap();
        restrict_default_root(&link).unwrap();
        assert_eq!(mode(home.root()), 0o750);
        restrict_default_root(home.root()).unwrap();
        assert_eq!(mode(home.root()), 0o700);
    }

    #[test]
    fn layout_and_folio_discovery() {
        let root = std::env::temp_dir().join(format!("sermo-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Home::new(&root);
        home.create().unwrap();
        assert!(home.tts().is_dir() && home.avatars().is_dir());
        assert!(home.saves().is_dir());
        assert_eq!(home.folio_in_home(), None);
        std::fs::write(root.join("pack.folio"), b"").unwrap();
        std::fs::write(root.join("notes.txt"), b"").unwrap();
        assert_eq!(home.folio_in_home(), Some(root.join("pack.folio")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn start_save_follows_the_file_and_asks_when_it_cannot() {
        let root = std::env::temp_dir().join(format!("sermo-cur-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Home::new(&root);
        home.create().unwrap();
        // A fresh home has no save: the user picks or creates one.
        assert_eq!(home.start_save(), Start::Pick { missing: None });
        assert_eq!(home.world(), None);
        // A home from before the record opens its default save.
        std::fs::write(home.save_path(DEFAULT_SAVE), b"").unwrap();
        assert_eq!(home.current_save().as_deref(), Some(DEFAULT_SAVE));
        // A name with no file behind it is reported, not replaced.
        home.set_current_save("second").unwrap();
        assert_eq!(
            home.start_save(),
            Start::Pick {
                missing: Some("second".into())
            }
        );
        std::fs::write(home.save_path("second"), b"").unwrap();
        assert_eq!(home.world(), Some(root.join("saves/second.sqlite")));
        // Logging out leaves the file empty and the picker is asked for, even with saves.
        home.clear_current_save().unwrap();
        assert_eq!(home.start_save(), Start::Pick { missing: None });
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_corpus_commit_restores_both_explicit_and_implicit_save_selection() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        home.create().unwrap();
        let path = home.root().join("new.folio");
        std::fs::write(&path, b"").unwrap();
        let marker = home.root().join("current_save");
        let invalid = home.root().join("corpus_path");
        std::fs::create_dir(&invalid).unwrap();
        assert!(home.switch_corpus(&path).is_err());
        assert!(!marker.exists());
        home.set_current_save("existing").unwrap();
        assert!(home.switch_corpus(&path).is_err());
        assert_eq!(std::fs::read(&marker).unwrap(), b"existing");
        std::fs::remove_dir(invalid).unwrap();
        let held = home.selection_lock().unwrap();
        assert!(home.set_current_save("racing").is_err());
        assert!(home.switch_corpus(&path).is_err());
        assert_eq!(std::fs::read(&marker).unwrap(), b"existing");
        assert!(home.chosen_corpus().is_none());
        drop(held);
        home.switch_corpus(&path).unwrap();
        assert_eq!(std::fs::read(marker).unwrap(), b"");
        assert_eq!(home.chosen_corpus(), Some(path));
    }

    #[test]
    fn the_chosen_corpus_beats_the_home_folder_and_must_exist() {
        let root = std::env::temp_dir().join(format!("sermo-pick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Home::new(&root);
        home.create().unwrap();
        std::fs::write(root.join("a.folio"), b"").unwrap();
        let elsewhere = root.join("saves/b.folio");
        std::fs::write(&elsewhere, b"").unwrap();
        home.set_chosen_corpus(&elsewhere).unwrap();
        if configured(FOLIO_ENV).is_none() {
            assert_eq!(home.resolve_folio(), Some(elsewhere.clone()));
        }
        std::fs::remove_file(&elsewhere).unwrap();
        assert_eq!(home.chosen_corpus(), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
