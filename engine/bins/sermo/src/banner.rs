//! Notifications wake the same window and use the same save-scoped route on
//! both platforms. A wake event carries no chat data. Read the pending route
//! only once the webview has installed its listener and unlocked its save.
use std::path::PathBuf;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
#[cfg(any(target_os = "macos", windows))]
use tauri::Emitter;
use tauri::{AppHandle, Manager};

#[cfg(target_os = "macos")]
mod apple;
type Route = (String, String, String);

/// A save name and rowid can both be reused. A system banner can even
/// survive an app restart, when the engine generation starts at one again.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Target {
    route: Route,
    session: String,
    launch: u128,
}

fn launch_id() -> u128 {
    static START: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
    *START.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    })
}

impl Target {
    pub fn new(session: String, route: Route) -> Self {
        Self {
            session,
            route,
            launch: launch_id(),
        }
    }
    pub fn key(&self) -> String {
        format!("{}:{}", self.session, self.route.2)
    }
    pub fn matches(&self, session: &str) -> bool {
        self.launch == launch_id() && self.session == session
    }
}

#[test]
fn routes_and_duplicates_belong_to_one_open_save() {
    let route = ("test".into(), "1".into(), "2".into());
    let first = Target::new("1".into(), route.clone());
    let next = Target::new("2".into(), route);
    let mut click: Target = serde_json::from_str(&serde_json::to_string(&first).unwrap()).unwrap();
    assert_eq!(first.key(), click.key());
    assert_ne!(first.key(), next.key());
    assert!(click.matches("1"));
    assert!(!click.matches("2"));
    click.launch = 0;
    assert!(!click.matches("1"));
}

#[derive(Default)]
struct Pending {
    click: Mutex<Option<Target>>,
    blocked: AtomicBool,
}

/// A pending click belongs to the outgoing save. Permission is app-wide.
pub fn clear_pending(app: &AppHandle) {
    app.state::<Pending>()
        .click
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
}

#[tauri::command]
pub fn take_notification(app: AppHandle) -> Result<(bool, Option<Route>), String> {
    if crate::gate::locked(&app) {
        return Ok((false, None));
    }
    let state = app.state::<Pending>();
    let target = state.click.lock().unwrap_or_else(|e| e.into_inner()).take();
    let route = target
        .filter(|t| crate::shell::notification_current(&app, t))
        .map(|t| t.route);
    Ok((state.blocked.load(Ordering::Relaxed), route))
}

#[cfg(any(target_os = "macos", windows))]
fn activate(app: &AppHandle, target: Target) {
    let app = app.clone();
    let handle = app.clone();
    let _ = handle.run_on_main_thread(move || {
        *app.state::<Pending>()
            .click
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(target);
        crate::shell::show(&app);
        let _ = app.emit("notification-open", ());
    });
}

#[cfg(any(target_os = "macos", windows))]
fn permission(app: &AppHandle, blocked: bool) {
    if app
        .state::<Pending>()
        .blocked
        .swap(blocked, Ordering::Relaxed)
        != blocked
    {
        let _ = app.emit("notification-open", ());
    }
}

pub fn install(app: &AppHandle) {
    app.manage(Pending::default());
    #[cfg(target_os = "macos")]
    apple::install(app);
    #[cfg(windows)]
    check_permission(app);
}

pub fn blocked(app: &AppHandle) -> bool {
    app.state::<Pending>().blocked.load(Ordering::Relaxed)
}

pub fn refresh_permission(app: &AppHandle) {
    if app.try_state::<Pending>().is_none() {
        return;
    }
    #[cfg(windows)]
    check_permission(app);
    #[cfg(target_os = "macos")]
    apple::refresh_permission(app);
}

#[cfg(windows)]
fn check_permission(app: &AppHandle) {
    use windows::{
        UI::Notifications::{NotificationSetting, ToastNotificationManager},
        core::HSTRING,
    };
    let setting = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id(app)))
        .and_then(|notifier| notifier.Setting());
    match setting {
        Ok(value) => permission(app, value != NotificationSetting::Enabled),
        Err(e) => eprintln!("sermo: notification settings: {e}"),
    }
}

#[cfg(windows)]
fn app_id(app: &AppHandle) -> String {
    let dev = tauri::utils::platform::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.to_owned()))
        .is_some_and(|dir| dir.ends_with("target/debug") || dir.ends_with("target/release"));
    if dev {
        tauri_winrt_notification::Toast::POWERSHELL_APP_ID.to_owned()
    } else {
        app.config().identifier.clone()
    }
}

pub struct Banner {
    pub title: String,
    pub body: String,
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    pub image: Option<PathBuf>,
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    pub target: Target,
}

#[cfg(not(windows))]
pub fn show(app: &AppHandle, banner: Banner, on_error: impl FnOnce(String) + Send + 'static) {
    use tauri_plugin_notification::NotificationExt;
    #[cfg(target_os = "macos")]
    if apple::bundled() {
        return apple::show(banner, on_error);
    }
    // An unbundled development binary has no notification center identity.
    if let Err(e) = app
        .notification()
        .builder()
        .title(banner.title)
        .body(banner.body)
        .show()
    {
        on_error(e.to_string());
    }
}

#[cfg(windows)]
pub fn show(app: &AppHandle, banner: Banner, on_error: impl FnOnce(String) + Send + 'static) {
    use tauri_winrt_notification::{IconCrop, Toast};
    let handle = app.clone();
    let target = banner.target;
    let mut toast = Toast::new(&app_id(app))
        .title(&banner.title)
        .text1(&banner.body)
        .on_activated(move |_| {
            activate(&handle, target.clone());
            Ok(())
        });
    if let Some(path) = banner.image.as_deref() {
        toast = toast.icon(path, IconCrop::Circular, "");
    }
    if let Err(e) = toast.show() {
        on_error(format!("{e:?}"));
    }
}

/// Debug builds only: `SERMO_NOTIFY_TEST` sends one sample banner at startup, whatever
/// the window and the settings, to see the picture without waiting for a message. The
/// value picks the place (`icon`, `thumbnail`, or `none` for no picture); the picture is
/// the first one in the avatar cache. `group`, `group2` and `group3` send the grid a group
/// without a picture of its own gets, with the first four, three or two cached avatars as
/// its tiles (the first stands in for the user's own).
#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn preview(app: &AppHandle, avatars: &std::path::Path) {
    let Some(mode) = std::env::var("SERMO_NOTIFY_TEST")
        .ok()
        .filter(|v| !v.is_empty())
    else {
        return;
    };
    let mut found: Vec<_> = std::fs::read_dir(avatars)
        .map(|d| {
            d.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    let tiles = match mode.as_str() {
        "group" => Some(4),
        "group3" => Some(3),
        "group2" => Some(2),
        _ => None,
    };
    let image = if let Some(tiles) = tiles {
        let bytes: Vec<_> = found
            .iter()
            .take(tiles)
            .map(|p| std::fs::read(p).ok())
            .collect();
        crate::grid::compose(&bytes).and_then(|png| {
            let path = std::env::temp_dir().join("sermo-sample-group.png");
            std::fs::write(&path, png).ok().map(|()| path)
        })
    } else {
        (mode != "none").then(|| found.into_iter().next()).flatten()
    };
    eprintln!("sermo: sample notification ({mode}) with {image:?}");
    let banner = Banner {
        target: Default::default(),
        title: "Sample".into(),
        body: "A line to see where the picture goes.".into(),
        image,
    };
    show(app, banner, |e| {
        eprintln!("sermo: sample notification failed: {e}");
    });
}
