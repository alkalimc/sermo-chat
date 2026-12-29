//! A desktop session may be covered while its encrypted save stays open for
//! background work. There is exactly one credential, owned by the save.
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};
use tauri::{AppHandle, Emitter, Manager};

#[derive(Deserialize, specta::Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuardRequest {
    Status,
    Activity,
    Lock,
    Unlock { password: String },
    Idle { minutes: u32 },
}

impl Drop for GuardRequest {
    fn drop(&mut self) {
        if let Self::Unlock { password } = self {
            zeroize::Zeroize::zeroize(password);
        }
    }
}

#[derive(Clone, PartialEq, Serialize, specta::Type)]
pub struct GuardState {
    pub enabled: bool,
    pub locked: bool,
    pub minutes: u32,
    pub save: Option<String>,
}

struct State {
    root: PathBuf,
    target: Option<(String, String)>,
    minutes: u32,
    locked: bool,
    pending_commit: bool,
    last: Instant,
    wall: SystemTime,
    failures: u32,
    retry_at: Instant,
}
impl State {
    fn load(root: &Path) -> Self {
        let minutes = application::home::Home::new(root)
            .auto_lock_minutes()
            .filter(|&n| valid_interval(n))
            .unwrap_or(15);
        Self {
            root: root.to_owned(),
            minutes,
            target: None,
            locked: false,
            pending_commit: false,
            last: Instant::now(),
            wall: SystemTime::now(),
            failures: 0,
            retry_at: Instant::now(),
        }
    }
    fn status(&self) -> GuardState {
        GuardState {
            enabled: self.target.is_some(),
            locked: self.locked,
            minutes: self.minutes,
            save: self
                .target
                .as_ref()
                .filter(|_| self.locked)
                .map(|t| t.1.clone()),
        }
    }
    fn select(&mut self, target: Option<(String, String)>) {
        if self.target != target {
            // Preserve an idle/manual lock across a committed switch to
            // another encrypted selection. Only its new key may unlock it.
            self.locked &= target.is_some();
            self.target = target;
            self.failures = 0;
            self.retry_at = Instant::now();
            self.touch();
        }
    }
    fn reconcile(&mut self, sync: Selection, selected: Option<Option<(String, String)>>) {
        // Another switch may hold the engine lease just after a commit.
        // Keep its authority to rebind a locked session until we get a definite answer.
        self.pending_commit |= sync == Selection::Committed;
        if let Some(target) = selected {
            if !self.locked || self.pending_commit {
                self.select(target);
            }
            self.pending_commit = false;
        }
    }
    fn touch(&mut self) {
        self.last = Instant::now();
        self.wall = SystemTime::now();
    }
    fn expire(&mut self) {
        let timeout = Duration::from_secs(u64::from(self.minutes) * 60);
        if self.target.is_some()
            && !timeout.is_zero()
            && (self.last.elapsed() >= timeout
                || self.wall.elapsed().is_ok_and(|elapsed| elapsed >= timeout))
        {
            self.locked = true;
        }
    }
    fn run(
        &mut self,
        request: GuardRequest,
        verified: Option<(String, bool)>,
    ) -> Result<(), String> {
        self.expire();
        match request {
            GuardRequest::Status => (),
            GuardRequest::Activity if !self.locked => self.touch(),
            GuardRequest::Activity => (),
            GuardRequest::Lock => self.locked = self.target.is_some(),
            GuardRequest::Unlock { .. } => {
                let (generation, ok) = verified.ok_or("locked")?;
                if !self.locked || self.target.as_ref().is_none_or(|t| t.0 != generation) {
                    return Err("locked".into());
                }
                if !ok {
                    self.failures = self.failures.saturating_add(1);
                    if self.failures >= 5 {
                        self.retry_at = Instant::now()
                            + Duration::from_secs(5u64 << (self.failures - 5).min(4));
                    }
                    return Err("wrong".into());
                }
                self.failures = 0;
                self.touch();
                self.locked = false;
            }
            GuardRequest::Idle { minutes } => {
                if self.locked || self.target.is_none() || !valid_interval(minutes) {
                    return Err("invalid".into());
                }
                application::home::Home::new(&self.root)
                    .set_auto_lock_minutes(minutes)
                    .map_err(|_| "io")?;
                self.minutes = minutes;
                self.touch();
            }
        }
        Ok(())
    }
}

fn valid_interval(n: u32) -> bool {
    matches!(n, 0 | 1 | 5 | 15 | 30 | 60 | 300)
}

struct Gate {
    state: Mutex<State>,
    verifying: Mutex<()>,
    selecting: Mutex<()>,
}

#[derive(Clone, Copy, PartialEq)]
enum Selection {
    Keep,
    Refresh,
    Retry,
    Committed,
}

pub fn refresh(app: &AppHandle, committed: bool) {
    let selection = if committed {
        Selection::Committed
    } else {
        Selection::Refresh
    };
    let _ = request(app, GuardRequest::Status, selection);
}

fn request(app: &AppHandle, req: GuardRequest, sync: Selection) -> Result<GuardState, String> {
    let gate = app.state::<Gate>();
    // SQLCipher verification can take time. Never hold the gate or a UI
    // thread while opening the read-only connection.
    let _serial;
    let verified = if let GuardRequest::Unlock { password } = &req {
        _serial = gate.verifying.try_lock().map_err(|_| "wait")?;
        let generation = {
            let state = gate.state.lock().map_err(|_| "io")?;
            if !state.locked {
                return Err("locked".into());
            }
            if Instant::now() < state.retry_at {
                return Err("wait".into());
            }
            state.target.as_ref().ok_or("locked")?.0.clone()
        };
        let engine = crate::shell::active_engine(app).ok_or("io")?;
        let ok = match engine.verify_session(&generation, password) {
            Ok(()) => true,
            Err(api::ApiError::WrongPassword) => false,
            Err(_) => return Err("io".into()),
        };
        Some((generation, ok))
    } else {
        None
    };
    // A pending selection does not mean the current save lacks a password.
    let _selection = (sync != Selection::Keep)
        .then(|| gate.selecting.lock().map_err(|_| "io"))
        .transpose()?;
    let query = _selection.is_some()
        && (sync != Selection::Retry || gate.state.lock().map_err(|_| "io")?.pending_commit);
    let selected = query
        .then(|| crate::shell::active_engine(app))
        .flatten()
        .and_then(|e| e.protected_session().ok());
    let mut state = gate.state.lock().map_err(|_| "io")?;
    let before = state.status();
    // A transient busy engine, stale poll or failed status query cannot unlock a session.
    state.reconcile(sync, selected);
    let answer = state.run(req, verified);
    let status = state.status();
    let state_dir = (before.locked != status.locked).then(|| state.root.clone());
    if before != status {
        // Emit in lock order, including interval and configuration changes.
        let _ = app.emit("screen-guard-changed", &status);
    }
    drop(state);
    drop(_selection);
    if let Some(state_dir) = state_dir {
        use runtime::diag::{self, Area, Event, Operation, Record};
        let logs = application::home::Home::new(state_dir).logs();
        tauri::async_runtime::spawn_blocking(move || {
            let mut row = Record::new(
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as i64,
                Area::Client,
                if status.locked {
                    Event::Locked
                } else {
                    Event::Completed
                },
            );
            row.operation = Some(Operation::ScreenLock);
            diag::record(&logs, row);
        });
        if !status.locked {
            crate::shell::seen(app);
        }
    }
    answer.map(|_| status)
}

pub fn locked(app: &AppHandle) -> bool {
    !request(app, GuardRequest::Status, Selection::Keep).is_ok_and(|s| !s.locked)
}

#[tauri::command]
pub async fn screen_guard(
    app: AppHandle,
    request_data: GuardRequest,
) -> Result<GuardState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let sync = matches!(request_data, GuardRequest::Status | GuardRequest::Lock);
        request(
            &app,
            request_data,
            if sync {
                Selection::Refresh
            } else {
                Selection::Keep
            },
        )
    })
    .await
    .map_err(|_| "io".to_owned())?
}

const REOPEN: &str = ".desktop-reopen";

/// One desktop per home. A second launch asks the existing window to come
/// forward, without starting a second engine or caching a separate lock state.
pub fn claim_window(root: &Path) -> std::io::Result<Option<std::fs::File>> {
    use std::fs::{File, create_dir_all};
    create_dir_all(root)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".desktop.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => match File::create_new(root.join(REOPEN)) {
            Ok(_) => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
            Err(e) => Err(e),
        },
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

pub fn install(app: &AppHandle, root: &Path) {
    let reopen = root.join(REOPEN);
    app.manage(Gate {
        state: Mutex::new(State::load(root)),
        verifying: Mutex::new(()),
        selecting: Mutex::new(()),
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let _ = request(&app, GuardRequest::Status, Selection::Retry);
            if reopen.exists() && std::fs::remove_file(&reopen).is_ok() {
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || crate::shell::show(&handle));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use GuardRequest::*;
    #[test]
    fn second_window_wakes_the_first_for_this_home() {
        let dir = tempfile::tempdir().unwrap();
        let lease = claim_window(dir.path()).unwrap().unwrap();
        assert!(claim_window(dir.path()).unwrap().is_none());
        assert!(dir.path().join(REOPEN).exists());
        assert!(claim_window(&dir.path().join("other")).unwrap().is_some());
        drop(lease);
        assert!(claim_window(dir.path()).unwrap().is_some());
    }

    #[test]
    fn busy_after_commit_retries_even_without_frontend_activity() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = State::load(dir.path());
        s.reconcile(Selection::Committed, None);
        s.reconcile(Selection::Refresh, None);
        assert!(s.pending_commit);
        s.reconcile(Selection::Retry, Some(Some(("first".into(), "one".into()))));
        assert!(s.status().enabled && !s.pending_commit);
        s.run(Lock, None).unwrap();
        s.reconcile(Selection::Committed, None);
        s.reconcile(Selection::Retry, None);
        assert!(s.pending_commit && s.locked);
        s.reconcile(
            Selection::Retry,
            Some(Some(("second".into(), "two".into()))),
        );
        assert_eq!(s.status().save.as_deref(), Some("two"));
        assert!(!s.pending_commit);
        s.reconcile(Selection::Refresh, Some(None));
        assert!(s.locked);
        s.reconcile(Selection::Committed, Some(None));
        assert!(!s.locked && !s.status().enabled);
    }

    #[test]
    fn committed_selection_rebinds_an_in_flight_lock() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = State::load(dir.path());
        state.select(Some(("old".into(), "old save".into())));
        state.run(Lock, None).unwrap();
        state.select(Some(("new".into(), "new save".into())));
        assert!(state.status().locked);
        assert_eq!(state.status().save.as_deref(), Some("new save"));
        let unlock = || Unlock {
            password: String::new(),
        };
        assert!(state.run(unlock(), Some(("old".into(), true))).is_err());
        state.run(unlock(), Some(("new".into(), true))).unwrap();
        state.run(Lock, None).unwrap();
        state.select(None);
        assert!(!state.status().locked && !state.status().enabled);
    }

    #[test]
    fn only_a_protected_session_locks_and_only_the_same_session_can_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = State::load(dir.path());
        s.run(Lock, None).unwrap();
        assert!(!s.status().locked && !s.status().enabled);
        s.select(Some(("session".into(), "sample".into())));
        s.run(Idle { minutes: 1 }, None).unwrap();
        let raw = std::fs::read_to_string(dir.path().join("settings.toml")).unwrap();
        assert_eq!(raw.trim(), "auto_lock_minutes = 1");
        s.wall -= Duration::from_secs(61);
        s.run(Activity, None).unwrap();
        assert!(s.status().locked);
        assert!(s.run(Idle { minutes: 0 }, None).is_err());
        let unlock = || Unlock {
            password: String::new(),
        };
        assert!(s.run(unlock(), Some(("session".into(), false))).is_err());
        assert!(s.run(unlock(), Some(("old".into(), true))).is_err());
        assert!(s.status().locked);
        s.run(unlock(), Some(("session".into(), true))).unwrap();
        assert!(!s.status().locked);
        s.run(Idle { minutes: 0 }, None).unwrap();
        s.wall -= Duration::from_secs(36000);
        s.run(Status, None).unwrap();
        assert!(!s.status().locked);
        s.select(None);
        assert!(!s.status().enabled);
    }
}
