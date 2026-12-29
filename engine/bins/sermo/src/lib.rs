//! Sermo launches a terminal session or the desktop app on the main thread.
//! The window, the tray and the engine behind the `api` seam run in one
//! process that opens no port. Closing the window keeps the tray running. On macOS
//! the Dock remains available if the system has hidden the menu bar item.
//!
//! Startup opens the corpus from `$SERMO_FOLIO`, else the one chosen in the
//! window, else the newest `.folio` in `$SERMO_HOME` (default `~/.sermo`), else the window asks for a file and the home
//! remembers the choice. Debug builds load the UI from the Vite dev server (`devUrl`); builds
//! with the `custom-protocol` feature (what `tauri build` enables) embed `frontend/ui/dist`, which
//! must be built first. See the README's "Desktop app" section. A debug build also sends a
//! sample notification at startup when `$SERMO_NOTIFY_TEST` is set (see `banner::preview`).

mod banner;
mod gate;
#[cfg(any(target_os = "macos", windows, test))]
mod grid;
mod launch;
mod native;
mod picker;
mod presence;
mod shell;

#[cfg(target_os = "macos")]
use tauri::RunEvent;
use tauri::{Manager, WindowEvent};

pub fn run() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    if picker::run_panel()? {
        return Ok(());
    }
    if let Some(terminal) = launch::terminal() {
        return terminal.run(env!("CARGO_PKG_NAME"));
    }
    let home = application::home::Home::from_env();
    home.prepare_root()?;
    if let Some(_instance) = gate::claim_window(home.root())? {
        desktop(home);
    }
    Ok(())
}

fn desktop(home: application::home::Home) {
    let bindings = builder();
    let builder = tauri::Builder::default();
    // The menu bar is macOS's; elsewhere it would sit inside the window.
    #[cfg(target_os = "macos")]
    let builder = builder.menu(shell::app_menu).on_menu_event(|app, event| {
        if event.id.as_ref() == "app-quit" && !shell::warn_quit(app) {
            app.exit(0);
        }
    });
    builder
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(bindings.invoke_handler())
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                shell::close_window(window.app_handle());
            }
            WindowEvent::Focused(true) => {
                banner::refresh_permission(window.app_handle());
                shell::seen(window.app_handle());
            }
            _ => {}
        })
        .setup(move |app| {
            bindings.mount_events(app)?;
            shell::start(app, home)
        })
        .build(tauri::generate_context!())
        .expect("the app failed to start")
        .run(|app, event| {
            // Clicking the Dock icon brings the hidden window back.
            #[cfg(target_os = "macos")]
            if let RunEvent::ExitRequested {
                code: None, api, ..
            } = &event
                && shell::warn_quit(app)
            {
                api.prevent_exit();
            }
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen { .. } = event {
                shell::show(app);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}

/// Command and event registration for the app, and the source of the TypeScript export.
fn builder() -> tauri_specta::Builder<tauri::Wry> {
    tauri_specta::Builder::<tauri::Wry>::new()
        .commands(commands::collect())
        // The UI and mock both consume tagged success and failure values.
        .error_handling(tauri_specta::ErrorHandlingMode::Result)
        .events(events::collect())
        // Types here serialize and deserialize alike; one TS name per type, not three.
        .disable_serde_phases()
}

/// Write the TypeScript bindings. Deterministic: same types, same bytes.
pub fn export_bindings(path: &std::path::Path) -> Result<(), specta_typescript::Error> {
    builder().export(
        specta_typescript::Typescript::default()
            .header("// Generated from the engine and desktop commands by `cargo test -p sermo`. Do not edit.\n"),
        path,
    )
}

mod commands {
    use api::Api;
    use api::{ApiResult, endpoints::*, types::*, views::*};

    macro_rules! runtime_for {
        (diagnostics, $app:ident) => {
            match crate::shell::for_diagnostics(&$app) {
                Ok(runtime) => runtime,
                Err(report) => return Ok(report),
            }
        };
        ($name:ident, $app:ident) => {
            crate::shell::current(&$app)?
        };
    }

    macro_rules! execute {
        (device_settings, $app:ident,) => {
            crate::shell::preferences(&$app)
        };
        ($name:ident, $app:ident, $($arg:ident),*) => {{
            if stringify!($name) != "log_out" && crate::gate::locked(&$app) {
                return Err(api::ApiError::Locked);
            }
            let __runtime = runtime_for!($name,$app);
            let start = std::time::Instant::now();
            let result = __runtime.engine.$name($($arg),*).await;
            if let Err(error) = &result {
                __runtime.engine.command_failed(stringify!($name), error, start.elapsed().as_millis() as u64);
            } else {
                __runtime.engine.command_completed(stringify!($name), start.elapsed().as_millis() as u64);
            }
            match stringify!($name) {
                "unlock" | "log_out" | "switch_save" | "rename_save" | "set_home_location" =>
                    crate::gate::refresh(&$app, result.is_ok()),
                // Even a failed rekey can reopen the same save on a fresh connection.
                "set_password" => crate::gate::refresh(&$app, true),
                "app_status" => crate::gate::refresh(&$app, false),
                _ => {}
            }
            if result.is_ok() && stringify!($name) == "set_device_setting" {
                let handle = $app.clone();
                let _ = $app.run_on_main_thread(move || crate::shell::sync_dock(&handle));
            }
            if crate::gate::locked(&$app) {
                return Err(api::ApiError::Locked);
            }
            result
        }};
    }

    macro_rules! handlers {
        ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
            $(
                $(#[$doc])*
                #[tauri::command]
                async fn $name(app: tauri::AppHandle, $($arg: $ty),*) -> ApiResult<$ret> {
                    execute!($name,app,$($arg),*)
                }
            )*

            pub(super) fn collect() -> tauri_specta::Commands<tauri::Wry> {
                tauri_specta::collect_commands![
                    $($name,)*
                    crate::gate::screen_guard,
                    crate::shell::set_native_locale,
                    crate::banner::take_notification,
                    crate::picker::pick_image,
                    crate::picker::save_shot,
                ]
            }
        };
    }

    api::visit_commands!(handlers);
}

mod events {
    use api::port::Event;
    use tauri_specta::Event as _;

    macro_rules! bindings {
        ($($name:ident),*) => {
            $(
                // The adapter owns the Tauri trait implementation. Keep serialization
                // and the exported payload definition identical to the engine's type.
                #[derive(Clone, serde::Serialize, tauri_specta::Event)]
                #[serde(transparent)]
                struct $name(api::events::$name);

                impl specta::Type for $name {
                    fn definition(types: &mut specta::Types) -> specta::datatype::DataType {
                        <api::events::$name as specta::Type>::definition(types)
                    }
                }
            )*

            pub(super) fn collect() -> tauri_specta::Events {
                tauri_specta::collect_events![$($name),*]
            }

            /// Deliver one engine event to the window as its typed Tauri event.
            pub fn emit<H: tauri::Emitter<tauri::Wry> + tauri::Manager<tauri::Wry>>(
                app: &H,
                event: Event,
            ) {
                let sent = match event {
                    $(Event::$name(value) => $name(value).emit(app),)*
                };
                if let Err(e) = sent {
                    eprintln!("sermo: could not deliver an event: {e}");
                }
            }
        };
    }

    api::visit_events!(bindings);
}
