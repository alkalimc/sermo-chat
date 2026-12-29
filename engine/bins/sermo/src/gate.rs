//! A desktop session may be covered while its encrypted save stays open for
//! background work. There is exactly one credential, owned by the save.
use api::screen::{GuardRequest, GuardState};
use application::screen::{ScreenGuard, Selection};
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, SystemTime},
};
use tauri::{AppHandle, Emitter, Manager};

#[cfg(target_os = "macos")]
mod biometry;
#[cfg(not(target_os = "macos"))]
mod biometry {
    pub fn available() -> bool {
        false
    }
    pub fn authenticate() -> bool {
        false
    }
}

struct Gate {
    state: Mutex<ScreenGuard>,
    verifying: Mutex<()>,
    selecting: Mutex<()>,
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
    let verified = if matches!(
        req,
        GuardRequest::Biometric
            | GuardRequest::TouchId { enabled: true }
            | GuardRequest::Unlock { .. }
    ) {
        _serial = gate.verifying.try_lock().map_err(|_| "wait")?;
        let generation = gate.state.lock().map_err(|_| "io")?.challenge(&req)?;
        let engine = crate::shell::active_engine(app).ok_or("io")?;
        Some(ScreenGuard::verify(
            &engine,
            &req,
            generation,
            biometry::authenticate,
        )?)
    } else {
        None
    };
    // A pending selection does not mean the current save lacks a password.
    let _selection = (sync != Selection::Keep)
        .then(|| gate.selecting.lock().map_err(|_| "io"))
        .transpose()?;
    let query = _selection.is_some()
        && (sync != Selection::Retry || gate.state.lock().map_err(|_| "io")?.pending_commit());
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
    let state_dir = (before.locked != status.locked).then(|| state.root().to_owned());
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
        state: Mutex::new(ScreenGuard::with_sensor(root, biometry::available)),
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
}
