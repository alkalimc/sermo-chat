//! What the app wires around the engine: the tray, notifications, the corpus picker and
//! the delivery of events to the window. The engine and its ports come from `runtime`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use api::Api;
use api::error::ApiResult;
use api::port;
use application::Engine;
use application::home::Home;
use runtime::{Options, Runtime};
#[cfg(target_os = "macos")]
use tauri::menu::{AboutMetadataBuilder, MenuItemKind, PredefinedMenuItem};
use tauri::menu::{CheckMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;

use crate::banner::{self, Banner};
#[cfg(any(target_os = "macos", windows))]
use crate::grid;
use crate::native::{Labels, Language};
use crate::presence;

/// How often idle conversations are wrapped up and due seeds looked at.
const TICK: Duration = Duration::from_secs(60);

// ---- the menu bar ----

/// The default menu bar with an About item that carries the credit: the name, version and
/// copyright, the author and the project page (the native panel shows only the credits
/// text).
#[cfg(target_os = "macos")]
pub fn app_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let info = api::views::AppInfo::current();
    let about = PredefinedMenuItem::about(
        app,
        None,
        Some(
            AboutMetadataBuilder::new()
                .name(Some("Sermo"))
                .version(Some(info.version.clone()))
                .copyright(app.config().bundle.copyright.clone())
                .authors(Some(vec![info.author.clone()]))
                .credits(Some(format!(
                    "by {} \u{b7} {}",
                    info.author, info.repository
                )))
                .website(Some(info.repository.clone()))
                .website_label(Some("github.com/alkalimc/sermo-chat"))
                .build(),
        ),
    )?;
    let menu = Menu::default(app)?;
    // The About item is the first of the app menu.
    if let Some(MenuItemKind::Submenu(sub)) = menu.items()?.into_iter().next() {
        sub.remove_at(0)?;
        sub.insert(&about, 0)?;
        // The macOS default ends with a native terminate: item. That action can
        // bypass Tauri's cancellable exit request, so own the Cmd+Q command.
        let last = sub.items()?.len().saturating_sub(1);
        if let Some(MenuItemKind::Predefined(quit)) = sub.items()?.get(last) {
            let item = MenuItem::with_id(app, "app-quit", quit.text()?, true, Some("CmdOrCtrl+Q"))?;
            sub.remove_at(last)?;
            sub.append(&item)?;
        }
    }
    Ok(menu)
}

// ---- events and notifications ----

/// Everything the engine and the agent push goes to the window. A message from the host
/// or a person (an opening, a reply, a due item, a group line) also becomes one system
/// notification while the window is hidden or not in front.
struct AppSink {
    app: AppHandle,
    engine: Mutex<Weak<Engine>>,
}

/// The tray's unseen count and recent ids belong to one corpus at a time.
#[derive(Default)]
struct Arrivals {
    recent: Mutex<presence::Recent>,
    unseen: AtomicU32,
}

pub(super) fn notification_current(app: &AppHandle, target: &banner::Target) -> bool {
    app.state::<Current>()
        .get()
        .is_some_and(|rt| !rt.engine.is_retired() && target.matches(&rt.engine.selection_token()))
}

impl AppSink {
    fn deliver(&self, event: port::Event) {
        let Some(engine) = self
            .engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade()
        else {
            return;
        };
        if engine.is_retired() {
            return;
        }
        if matches!(&event, port::Event::TurnActivity(turn)
            if matches!(turn.state, api::events::ActivityState::Failed { .. }))
        {
            let snapshot = engine.clone();
            tauri::async_runtime::spawn_blocking(move || snapshot.capture_environment());
        }
        // The `Notification` event the agent sends for an opening is not used: the same
        // line arrives as a message, which covers every kind of arrival once.
        if let port::Event::MessageAdded(added) = &event {
            self.notify(engine, &added.message);
        }
        if let port::Event::AwayChanged(changed) = &event {
            show_away(&self.app, changed.away);
        }
        if !crate::gate::locked(&self.app) {
            crate::events::emit(&self.app, event);
        }
    }

    fn notify(&self, engine: Arc<Engine>, m: &api::views::Message) {
        if matches!(m.author, api::types::Author::User) {
            return;
        }
        let session = engine.selection_token();
        let window = self.app.get_webview_window("main");
        let flag = |f: Option<bool>| f.unwrap_or(false);
        let (visible, focused) = (
            flag(window.as_ref().and_then(|w| w.is_visible().ok())),
            flag(window.as_ref().and_then(|w| w.is_focused().ok())),
        );
        let private = crate::gate::locked(&self.app);
        if !private && !presence::unattended(visible, focused) {
            return;
        }
        // The switch and the quiet hours are the user's: honoured here, at the one place
        // a notification leaves the app.
        if banner::blocked(&self.app)
            || !engine.may_notify_channel(&m.channel).unwrap_or(false)
            || !engine.notification_author_visible(&m.author)
        {
            return;
        }
        let corpus = engine.corpus_handle();
        let (host_name, scene) = corpus.as_ref().map_or_else(
            || (String::from("host"), ("*".to_owned(), "*".to_owned())),
            |c| (c.host_name().to_owned(), c.scene_marker().clone()),
        );
        let style = presence::Style {
            host_name: &host_name,
            scene: (&scene.0, &scene.1),
        };
        let target = banner::Target::new(
            session,
            (engine.open_save(), m.channel.0.clone(), m.id.0.clone()),
        );
        if !target.matches(&engine.selection_token()) {
            return;
        }
        let arrivals = self.app.state::<Arrivals>();
        let found = presence::arrival(
            &m.author,
            &target.key(),
            &m.text,
            &style,
            |id| {
                corpus
                    .as_ref()
                    .map_or_else(|| id.to_owned(), |c| c.display(id))
            },
            &mut arrivals.recent.lock().unwrap_or_else(|e| e.into_inner()),
        );
        let Some(found) = found else { return };
        let unseen = arrivals.unseen.fetch_add(1, Ordering::Relaxed) + 1;
        let desktop = engine.home().desktop();
        set_badge(&self.app, unseen, desktop.badge);
        // Cached pictures only: a notification never waits for a fetch. Choosing and
        // drawing the picture reads files, so where a picture shows (macOS, Windows) it
        // runs off this thread together with the send.
        let author = m.author.clone();
        let channel = m.channel.clone();
        let logs = engine.home().logs();
        let app = self.app.clone();
        let send = move || {
            if !notification_current(&app, &target) {
                return;
            }
            #[cfg(any(target_os = "macos", windows))]
            let group = engine
                .group_faces(&channel)
                .map(|faces| || grid::group_image(&engine, faces));
            #[cfg(not(any(target_os = "macos", windows)))]
            let group = {
                let _ = &channel;
                None::<fn() -> Option<std::path::PathBuf>>
            };
            let image = if desktop.preview && !private {
                presence::notice_image(
                    &author,
                    group,
                    |id| engine.cached_person_avatar(id),
                    || engine.cached_host_avatar(),
                )
            } else {
                None
            };
            // Avatar lookup is asynchronous. A setting or even the entire
            // database may have changed since this event arrived.
            if banner::blocked(&app)
                || !engine.may_notify_channel(&channel).unwrap_or(false)
                || !engine.notification_author_visible(&author)
                || !notification_current(&app, &target)
            {
                return;
            }
            let visible_preview = desktop.preview
                && !private
                && engine.home().desktop().preview
                && !crate::gate::locked(&app);
            let (title, body, image) = if visible_preview {
                (found.title, found.body, image)
            } else {
                (
                    "Sermo".into(),
                    app.state::<Tray>().labels().new_message.to_owned(),
                    None,
                )
            };
            use runtime::diag::{self, Area, Event, Operation, Record};
            let mut event = Record::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64),
                Area::Client,
                if !visible_preview {
                    Event::NotificationHidden
                } else {
                    Event::NotificationQueued
                },
            );
            event.operation = Some(Operation::Notification);
            let notification_logs = logs.clone();
            tauri::async_runtime::spawn_blocking(move || diag::record(&notification_logs, event));
            banner::show(
                &app,
                Banner {
                    title,
                    body,
                    image,
                    target,
                },
                move |_| {
                    // An app started from the Finder has no terminal: the log is where this shows.
                    let ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as i64);
                    use runtime::diag::{self, Area, Event, Record};
                    diag::record(
                        &logs,
                        Record::new(ms, Area::Client, Event::NotificationFailed),
                    );
                },
            );
        };
        #[cfg(any(target_os = "macos", windows))]
        tauri::async_runtime::spawn_blocking(send);
        #[cfg(not(any(target_os = "macos", windows)))]
        send();
    }
}

const TRAY: &str = "main";

/// Owned by the application for its full lifetime, including while the window
/// is hidden and while the engine is being replaced.
struct Tray {
    icon: TrayIcon,
    show: MenuItem<tauri::Wry>,
    away: CheckMenuItem<tauri::Wry>,
    open: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
    language: Mutex<Language>,
}

impl Tray {
    fn language(&self) -> Language {
        *self.language.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn labels(&self) -> Labels {
        self.language().labels()
    }

    fn show_tray(&self, visible: bool) -> tauri::Result<bool> {
        #[cfg(target_os = "macos")]
        {
            // Keep one status item. Removing it in tray-icon and recreating it
            // loses the template size, badge length and AppKit's menu position.
            self.icon.with_inner_tray_icon(move |icon| {
                icon.ns_status_item().is_some_and(|item| {
                    if item.isVisible() != visible {
                        item.setVisible(visible);
                    }
                    if !visible {
                        return false;
                    }
                    // AppKit may keep isVisible true for an item that did
                    // not fit. Its window is then parked off the menu bar.
                    let Some(button) = item.button(objc2::MainThreadMarker::new().unwrap()) else {
                        return false;
                    };
                    let Some(window) = button.window() else {
                        return false;
                    };
                    let Some(screen) = window.screen() else {
                        return false;
                    };
                    let frame = window.frame();
                    let bounds = screen.frame();
                    let on_bar = presence::on_menu_bar(
                        (
                            frame.origin.x,
                            frame.origin.y,
                            frame.size.width,
                            frame.size.height,
                        ),
                        (
                            bounds.origin.x,
                            bounds.origin.y,
                            bounds.size.width,
                            bounds.size.height,
                        ),
                    );
                    item.isVisible() && on_bar && button.image().is_some()
                })
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.icon.set_visible(visible)?;
            Ok(visible)
        }
    }
}

#[tauri::command]
pub fn set_native_locale(app: AppHandle, locale: String) -> Result<(), String> {
    let tray = app.state::<Tray>();
    let language = Language::from_locale(&locale);
    let labels = language.labels();
    tray.show.set_text(labels.show).map_err(|e| e.to_string())?;
    tray.away.set_text(labels.away).map_err(|e| e.to_string())?;
    tray.open.set_text(labels.open).map_err(|e| e.to_string())?;
    tray.quit.set_text(labels.quit).map_err(|e| e.to_string())?;
    *tray.language.lock().unwrap_or_else(|e| e.into_inner()) = language;
    #[cfg(debug_assertions)]
    if std::env::var_os("SERMO_TRAY_TEST").is_some() {
        eprintln!(
            "sermo: tray {:?}, {:?}, {:?}, {:?}, {:?}",
            tray.icon.rect(),
            tray.show.text(),
            tray.away.text(),
            tray.open.text(),
            tray.quit.text()
        );
    }
    let count = app.state::<Arrivals>().unseen.load(Ordering::Relaxed);
    set_badge(
        &app,
        count,
        count != 0 && app.state::<Current>().home.desktop().badge,
    );
    Ok(())
}

fn show_away(app: &AppHandle, away: bool) {
    let _ = app.state::<Tray>().away.set_checked(away);
}

/// The tray item was clicked: flip the engine's state (its event moves the check mark).
fn toggle_away(app: &AppHandle) {
    let Some(runtime) = app.state::<Current>().get() else {
        return show_away(app, false);
    };
    let engine = runtime.engine.clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let on = engine.away().await.unwrap_or(false);
        if let Err(e) = engine.set_away(!on).await {
            eprintln!("sermo: could not switch away mode: {e:?}");
            show_away(&app, on);
        }
    });
}

/// The number beside the tray icon and in its tooltip.
fn set_badge(app: &AppHandle, unseen: u32, enabled: bool) {
    let unseen = if enabled { unseen } else { 0 };
    let tray = app.state::<Tray>();
    #[cfg(target_os = "macos")]
    {
        let _ = tray.icon.set_title(presence::badge(unseen));
        let _ = tray.icon.with_inner_tray_icon(move |icon| {
            if let Some(item) = icon.ns_status_item() {
                item.setLength(if unseen == 0 {
                    objc2_app_kit::NSSquareStatusItemLength
                } else {
                    objc2_app_kit::NSVariableStatusItemLength
                });
            }
        });
    }
    let _ = tray.icon.set_tooltip(Some(tray.language().tooltip(unseen)));
}

/// The window came to the front: what arrived is seen.
pub fn seen(app: &AppHandle) {
    if crate::gate::locked(app) {
        return;
    }
    if app.state::<Arrivals>().unseen.swap(0, Ordering::Relaxed) > 0 {
        set_badge(app, 0, false);
    }
}

/// Hide the Dock icon only when the menu bar provides a way to reopen the window.
pub fn sync_dock(app: &AppHandle) {
    let tray = app.state::<Tray>();
    let reachable = tray
        .show_tray(app.state::<Current>().home.desktop().show_tray)
        .unwrap_or_else(|e| {
            eprintln!("sermo: could not update the tray icon: {e}");
            false
        });
    #[cfg(target_os = "macos")]
    {
        let visible = app
            .get_webview_window("main")
            .is_some_and(|w| w.is_visible().unwrap_or(false));
        if std::env::var_os("SERMO_TRAY_TEST").is_some() {
            eprintln!(
                "sermo: tray visible={reachable}, window visible={visible}, {:?}",
                app.state::<Tray>().icon.rect()
            );
        }
        let policy = match presence::dock_for(visible, reachable) {
            presence::Dock::Shown => tauri::ActivationPolicy::Regular,
            presence::Dock::Hidden => tauri::ActivationPolicy::Accessory,
        };
        if let Err(e) = app.set_activation_policy(policy) {
            eprintln!("sermo: could not change the Dock icon: {e}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = reachable;
}

#[cfg(target_os = "macos")]
pub fn warn_quit(app: &AppHandle) -> bool {
    use std::sync::atomic::AtomicBool;
    static ASKING: AtomicBool = AtomicBool::new(false);
    if !app.state::<Current>().home.desktop().warn_quit {
        return false;
    }
    if !ASKING.swap(true, Ordering::Relaxed) {
        let (question, quit, cancel) = match app.state::<Tray>().language() {
            Language::English => (
                "Quit Sermo? You’ll stop receiving messages.",
                "Quit",
                "Cancel",
            ),
            Language::Simplified => ("确定退出 Sermo？退出后将停止接收消息。", "退出", "取消"),
            Language::Traditional => ("確定退出 Sermo？退出後將停止接收訊息。", "退出", "取消"),
        };
        let handle = app.clone();
        app.dialog()
            .message(question)
            .title("Sermo")
            .buttons(tauri_plugin_dialog::MessageDialogButtons::OkCancelCustom(
                quit.into(),
                cancel.into(),
            ))
            .show(move |ok| {
                ASKING.store(false, Ordering::Relaxed);
                if ok {
                    handle.exit(0);
                }
            });
    }
    true
}

/// Keep the application running when the window closes.
pub fn close_window(app: &AppHandle) {
    if app.state::<Current>().home.desktop().background {
        hide(app);
    } else {
        app.exit(0);
    }
}

pub fn hide(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        #[cfg(not(target_os = "macos"))]
        if !app.state::<Current>().home.desktop().show_tray {
            let _ = w.minimize();
            return;
        }
        let _ = w.hide();
    }
    sync_dock(app);
}

impl port::Sink for AppSink {
    fn emit(&self, event: port::Event) {
        self.deliver(event);
    }
}

// ---- opening ----

/// Window commands, the tray and the background task must agree on the
/// runtime, including when it has no corpus and therefore no bridge.
struct Current {
    home: Home,
    active: Mutex<Option<Arc<Runtime>>>,
    opening: Mutex<()>,
}

impl Current {
    fn new(home: Home) -> Self {
        Self {
            home,
            active: Mutex::default(),
            opening: Mutex::default(),
        }
    }

    fn get(&self) -> Option<Arc<Runtime>> {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    // An unsuccessful start can be retried by the next app_status call.
    fn load(
        &self,
        build: impl FnOnce(Option<PathBuf>) -> ApiResult<Runtime>,
    ) -> ApiResult<Arc<Runtime>> {
        if let Some(active) = self.get() {
            return Ok(active);
        }
        let _opening = self.opening.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = self.get() {
            return Ok(active);
        }
        // SERMO_FOLIO is a startup choice. A foreground switch carries its
        // own validated snapshot and never resolves the environment again.
        let runtime = Arc::new(build(self.home.resolve_folio())?);
        self.replace(runtime.clone());
        Ok(runtime)
    }

    fn replace(&self, runtime: Arc<Runtime>) {
        let previous = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(runtime);
        if let Some(bridge) = previous.as_ref().and_then(|r| r.bridge.as_ref()) {
            bridge.cancel();
        }
    }
}

pub(super) fn active_engine(app: &AppHandle) -> Option<Arc<Engine>> {
    app.state::<Current>().get().map(|rt| rt.engine.clone())
}

pub(super) fn preferences(app: &AppHandle) -> ApiResult<String> {
    Engine::device_preferences(&app.state::<Current>().home)
}

pub(super) fn for_diagnostics(
    app: &AppHandle,
) -> Result<Arc<Runtime>, api::views::DiagnosticReport> {
    let state = app.state::<Current>();
    state
        .get()
        .ok_or_else(|| application::engine::startup_report(&state.home.logs()))
}

pub(super) fn current(app: &AppHandle) -> ApiResult<Arc<Runtime>> {
    let state = app.state::<Current>();
    state.load(|folio| {
        let runtime = build(app, state.home.clone(), folio, None).inspect_err(|_| {
            use runtime::diag::{self, Area, Event, Record};
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            diag::record(
                &state.home.logs(),
                Record::new(ms, Area::Client, Event::StartupFailed),
            );
        })?;
        workers(app, &runtime.engine);
        Ok(runtime)
    })
}

fn build(
    app: &AppHandle,
    home: Home,
    folio: Option<PathBuf>,
    prepared: Option<application::corpus::Selection>,
) -> ApiResult<Runtime> {
    let sink = Arc::new(AppSink {
        app: app.clone(),
        engine: Mutex::new(Weak::new()),
    });
    let prepare_corpus: application::engine::PrepareCorpus = {
        let (app, home) = (app.clone(), home.clone());
        Arc::new(move |selection| {
            // A failed build must return through set_corpus before any
            // pointer, password, worker or window is changed.
            let runtime = Arc::new(build(&app, home.clone(), None, Some(selection))?);
            let app = app.clone();
            Ok(Box::new(move || {
                app.state::<Current>().replace(runtime.clone());
                crate::gate::refresh(&app, true);
                *app.state::<Arrivals>()
                    .recent
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Default::default();
                banner::clear_pending(&app);
                runtime.engine.start_plugins();
                workers(&app, &runtime.engine);
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || {
                    reload(&handle);
                    show(&handle);
                });
            }))
        })
    };
    // Moving home needs a fresh process for the file scope and tray.
    let again = {
        let app = app.clone();
        Arc::new(move || {
            let app = app.clone();
            tauri::async_runtime::spawn(async move { app.restart() });
        })
    };
    let dialog = {
        let app = app.clone();
        Arc::new(move || {
            let labels = app.state::<Tray>().labels();
            let mut picker = app
                .dialog()
                .file()
                .set_title(labels.open)
                .add_filter(labels.corpus, &["folio"]);
            // Keep the dialog with the window when it is visible. A hidden
            // window must never host the tray's file picker as a sheet.
            if let Some(window) = app.get_webview_window("main")
                && window.is_visible().unwrap_or(false)
                && !window.is_minimized().unwrap_or(false)
            {
                picker = picker.set_parent(&window);
            }
            picker
                .blocking_pick_file()
                .and_then(|p| p.into_path().ok())
                .map(|p| p.display().to_string())
        })
    };
    let folder = {
        let app = app.clone();
        Arc::new(move || {
            app.dialog()
                .file()
                .set_title(app.state::<Tray>().labels().folder)
                .blocking_pick_folder()
                .and_then(|p| p.into_path().ok())
                .map(|p| p.display().to_string())
        })
    };
    let options = Options {
        prepared,
        prepare_corpus: Some(prepare_corpus),
        restart: Some(again),
        choose_file: Some(dialog),
        choose_folder: Some(folder),
        open_url: Some(Arc::new(open_in_browser)),
        ..Options::default()
    };
    application::engine::register_desktop_build(desktop_versions);
    let Runtime { engine, bridge } = Runtime::open(home, folio, sink.clone(), options)?;
    *sink.engine.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&engine);
    Ok(Runtime { engine, bridge })
}

fn desktop_versions() -> (String, String, String) {
    static BUILD: std::sync::OnceLock<(String, String, String)> = std::sync::OnceLock::new();
    BUILD
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            let os = std::process::Command::new("/usr/bin/sw_vers")
                .arg("-productVersion")
                .output()
                .ok()
                .map(|v| String::from_utf8_lossy(&v.stdout).trim().to_string())
                .unwrap_or_default();
            #[cfg(target_os = "windows")]
            let os = {
                use std::os::windows::process::CommandExt;
                std::process::Command::new("cmd.exe")
                    .args(["/d", "/c", "ver"])
                    .creation_flags(0x08000000)
                    .output()
                    .ok()
                    .and_then(|v| {
                        String::from_utf8_lossy(&v.stdout)
                            .split(|c: char| !c.is_ascii_digit() && c != '.')
                            .find(|s| s.matches('.').count() >= 2)
                            .map(str::to_owned)
                    })
                    .unwrap_or_default()
            };
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            let os = String::new();
            (
                tauri::VERSION.into(),
                tauri::webview_version().unwrap_or_default(),
                os,
            )
        })
        .clone()
}

fn workers(app: &AppHandle, engine: &Arc<Engine>) {
    // Off the first screen's path: the retrieval index, and the network answer the form needs.
    let warm = engine.clone();
    tauri::async_runtime::spawn(async move {
        let index = warm.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            index.capture_environment();
            index.warm()
        })
        .await;
    });
    let probe = engine.clone();
    tauri::async_runtime::spawn(async move {
        probe.probe_network().await;
    });
    // The terminal client shares the world database; notice what it writes.
    tauri::async_runtime::spawn(application::Engine::watch_external(Arc::downgrade(engine)));
    let away = engine.clone();
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let value = away.away().await.unwrap_or(false);
        if !away.is_retired() {
            show_away(&handle, value);
        }
    });
}

fn show_error(app: &AppHandle, error: api::ApiError) {
    if crate::gate::locked(app) {
        return;
    }
    app.dialog()
        .message(error.to_string())
        .kind(tauri_plugin_dialog::MessageDialogKind::Error)
        .show(|_| {});
}

/// The tray uses the same validated handoff as the window.
/// Cancelling the picker leaves both the current and the remembered file alone.
async fn choose_corpus(engine: &dyn Api, allowed: impl FnOnce() -> bool) -> ApiResult<()> {
    if let Some(path) = engine.choose_corpus().await?
        && allowed()
    {
        engine.set_corpus(path).await?;
    }
    Ok(())
}

fn pick_corpus(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = async {
            let runtime = current(&app)?;
            choose_corpus(runtime.engine.as_ref(), || !crate::gate::locked(&app)).await
        }
        .await;
        if let Err(e) = result {
            show_error(&app, e);
        }
    });
}

fn reload(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main")
        && let Err(error) = w.reload()
        && w.eval("location.reload()").is_err()
    {
        show_error(
            app,
            api::ApiError::Io {
                detail: error.to_string(),
            },
        );
    }
}

pub fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        // The Dock icon must be back before the window is asked to take the focus.
        sync_dock(app);
        let _ = w.set_focus();
    }
    seen(app);
}

fn install_tray(app: &tauri::App) -> tauri::Result<()> {
    let labels = Language::default().labels();
    let show_item = MenuItem::with_id(app, "show", labels.show, true, None::<&str>)?;
    let away_item = CheckMenuItem::with_id(app, "away", labels.away, true, false, None::<&str>)?;
    let open_item = MenuItem::with_id(app, "open", labels.open, true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", labels.quit, true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &away_item, &open_item, &quit_item])?;
    let mut tray = TrayIconBuilder::with_id(TRAY)
        .tooltip("Sermo")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "show" => show(app),
            "open" | "away" if crate::gate::locked(app) => show(app),
            "away" => toggle_away(app),
            "open" => pick_corpus(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show(tray.app_handle());
            }
        });
    // On macOS the menu bar takes a black silhouette and tints it for light and dark bars;
    // elsewhere the tray shows the app icon itself.
    #[cfg(target_os = "macos")]
    {
        tray = tray
            .autosave_name("io.github.alkalimc.sermo.tray")
            .icon_templated(tauri::include_image!("icons/tray.png"));
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    let icon = tray.build(app)?;
    #[cfg(target_os = "macos")]
    icon.with_inner_tray_icon(|tray| {
        if let Some(item) = tray.ns_status_item() {
            let button = item.button(objc2::MainThreadMarker::new().unwrap());
            if let Some(image) = button.and_then(|button| button.image()) {
                let mut size = image.size();
                size.width = 18.0;
                size.height = 18.0;
                image.setSize(size);
            }
            item.setLength(objc2_app_kit::NSSquareStatusItemLength);
        }
    })?;
    app.manage(Tray {
        icon,
        show: show_item,
        away: away_item,
        open: open_item,
        quit: quit_item,
        language: Mutex::default(),
    });
    Ok(())
}

/// Window, tray and background steps. Called once from `setup`.
pub fn start(app: &mut tauri::App, home: Home) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    app.manage(Arrivals::default());
    banner::install(&handle);
    crate::gate::install(&handle, home.root());
    app.manage(Current::new(home.clone()));
    install_tray(app)?;
    // The webview may read the cached media and the pictures the user chose, and nothing
    // else; the home can be moved (`SERMO_HOME`, or the folder chosen in the app), so
    // the scope is not static.
    let scope = app.asset_protocol_scope();
    for dir in [home.media(), home.uploads()] {
        // The scope canonicalizes its paths, so they must exist (a fresh home has none of them yet).
        let _ = std::fs::create_dir_all(&dir);
        let _ = scope.allow_directory(dir, true);
    }
    // With no corpus the window asks for one itself (a file dialog or a typed path).
    #[cfg(all(debug_assertions, target_os = "macos"))]
    banner::preview(&handle, &home.avatars());
    if current(&handle).is_err() {
        // The webview will retry and receive the actual error via app_status.
        eprintln!("sermo: could not start the engine");
    }

    // The window starts shown, so the Dock icon starts shown.
    sync_dock(&handle);

    // The app keeps running with the window closed: conversations that went idle are
    // wrapped up, due commitments and the day's seeds may open, without anyone looking.
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(TICK).await;
            if let Some(runtime) = handle.state::<Current>().get()
                && let Some(bridge) = runtime.bridge.as_ref()
            {
                let engine = &runtime.engine;
                engine.probe_network().await;
                if !engine.is_retired() && engine.chat_configured() {
                    let shown = !crate::gate::locked(&handle)
                        && handle.get_webview_window("main").is_some_and(|w| {
                            w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(true)
                        });
                    // In the tray the user is still reachable through a notification, so
                    // persons may come with the window closed; the quota bands, the daily
                    // limits and the quiet hours apply as they do with it open.
                    let notifiable =
                        !banner::blocked(&handle) && engine.may_notify().unwrap_or(false);
                    bridge.tick(presence::reachable(shown, notifiable)).await;
                }
            }
        }
    });
    Ok(())
}

/// Hand an http(s) address to the system's default browser; the engine has already checked
/// the address, and it goes as one argument, never through a shell.
fn open_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = std::process::Command::new("xdg-open");
    if let Err(e) = command.arg(url).spawn() {
        eprintln!("sermo: could not open the browser: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use api::ApiError;
    use application::Ports;

    #[test]
    fn startup_retries_and_a_bridgeless_runtime_stays_active_until_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let state = Current::new(Home::new(dir.path()));
        assert!(matches!(
            state.load(|_| Err(ApiError::Busy)),
            Err(ApiError::Busy)
        ));
        assert!(state.get().is_none());
        let runtime = state
            .load(|_| {
                let engine = Engine::open(state.home.clone(), None, Ports::default())?;
                Ok(Runtime {
                    engine: Arc::new(engine),
                    bridge: None,
                })
            })
            .unwrap();
        let repeated = state
            .load(|_| panic!("a live runtime was reopened"))
            .unwrap();
        assert!(Arc::ptr_eq(&runtime, &repeated));

        let replacement = Arc::new(Runtime {
            engine: Arc::new(Engine::open(state.home.clone(), None, Ports::default()).unwrap()),
            bridge: None,
        });
        state.replace(replacement.clone());
        assert!(Arc::ptr_eq(&replacement, &state.get().unwrap()));
    }

    #[test]
    fn tray_cancellation_and_invalid_corpora_leave_the_choice_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path());
        let old = dir.path().join("original.folio");
        let invalid = dir.path().join("invalid.folio");
        std::fs::write(&old, []).unwrap();
        std::fs::write(&invalid, b"unreadable").unwrap();
        home.set_chosen_corpus(&old).unwrap();
        for (selection, expected) in [
            (None, Ok(())),
            (
                Some(dir.path().join("missing.folio")),
                Err(ApiError::NotFound),
            ),
            (
                Some(invalid),
                Err(ApiError::Invalid {
                    field: "corpus".into(),
                }),
            ),
        ] {
            let engine = Engine::open(
                home.clone(),
                None,
                Ports {
                    choose_file: Some(Arc::new(move || {
                        selection.as_ref().map(|p| p.display().to_string())
                    })),
                    restart: Arc::new(|| panic!("unexpected restart")),
                    ..Ports::default()
                },
            )
            .unwrap();
            assert_eq!(
                tauri::async_runtime::block_on(choose_corpus(&engine, || true)),
                expected
            );
            assert_eq!(home.chosen_corpus().as_ref(), Some(&old));
        }
    }
}
