//! Build issue reports from a narrow, explicit allowlist. In particular
//! never serialize the settings, endpoint, save, plugin or raw error itself.
use super::{ApiError, Engine, Role};
use api::views::DiagnosticReport;
use diagnostics::{Area, Event, Operation, Record};
use serde_json::{Value, json};
use std::sync::OnceLock;

type DesktopBuild = fn() -> (String, String, String);
static DESKTOP: OnceLock<DesktopBuild> = OnceLock::new();

pub fn register_desktop_build(provider: DesktopBuild) {
    let _ = DESKTOP.set(provider);
}

// Manifest values are external input. No paths, descriptions or arbitrary
// messages, including plugin stderr, should be embedded in a report.
fn version(v: &str) -> Option<&str> {
    let numeric = |s: &str| {
        !s.is_empty()
            && s.split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    };
    let (base, suffix) = v.split_once('-').unwrap_or((v, ""));
    let safe_suffix = suffix.is_empty()
        || ["alpha", "beta", "rc", "dev"].iter().any(|s| {
            suffix
                .strip_prefix(s)
                .is_some_and(|n| n.is_empty() || numeric(n.trim_start_matches('.')))
        });
    (v.len() <= 48 && numeric(base) && safe_suffix).then_some(v)
}

fn identifier(v: &str) -> &str {
    if !v.is_empty()
        && v.len() <= 64
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    {
        v
    } else {
        "(private)"
    }
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

fn base_environment() -> Value {
    let desktop = DESKTOP.get().map(|get| {
        let (tauri, webview, os) = get();
        json!({"tauri":version(&tauri), "webview":version(&webview), "os_version":version(&os)})
    });
    json!({
        "sermo": api::VERSION, "ui": api::VERSION, "platform":std::env::consts::OS,
        "cpu_threads": std::thread::available_parallelism().map(usize::from).ok(),
        "arch":std::env::consts::ARCH, "desktop":desktop, "debug":cfg!(debug_assertions),
        "schema":world::SCHEMA_VERSION, "sqlite":world::sqlite_version(),

    })
}

pub fn startup_report(dir: &std::path::Path) -> DiagnosticReport {
    report(dir, || (base_environment(), Value::Array(vec![])))
}

fn report(dir: &std::path::Path, collect: impl FnOnce() -> (Value, Value)) -> DiagnosticReport {
    let enabled = diagnostics::enabled(dir);
    let mut report = DiagnosticReport {
        enabled,
        has_logs: diagnostics::has_logs(dir),
        environment: String::new(),
        modules: String::new(),
        events: String::new(),
    };
    if enabled {
        let (env, modules) = collect();
        report.environment = pretty(&env);
        report.modules = pretty(&modules);
        report.events = diagnostics::recent(dir)
            .iter()
            .filter_map(|r| serde_json::to_string(r).ok())
            .collect::<Vec<_>>()
            .join("\n");
    }
    report
}

impl Engine {
    fn diagnostic_environment(&self) -> (Value, Value) {
        let corpus = self.corpus.as_ref().map(|c| {
            let m = &c.manifest;
            json!({"pack":identifier(&m.pack), "version":version(&m.pack_version), "format":m.format_version,
                   "compiler_release":m.compiler_release.as_deref().and_then(version),
                   "parser":m.parser_version, "units":m.unit_count})
        });
        // Do not query the keychain while handling an error.
        let e = self.current_endpoints();
        let protocol = |role: &Role, host: bool| {
            let p = e.profile(&role.profile)?;
            let model = p.models.iter().find(|m| m.id == role.model);
            Some(json!({"protocol":p.wire_api,
                "tools":if model.is_some_and(|m| m.emulated_tools()) {"text"} else {"native"},
                "context":model.and_then(|m| m.effective_context_window()),
                "vision":model.and_then(|m|m.vision),
                "billing":model.cloned().unwrap_or_default().billing_for(host)}))
        };
        let models = e
            .roles
            .as_ref()
            .map(|r| json!({"chat":protocol(&r.chat,false), "host":protocol(r.host.as_ref().unwrap_or(&r.chat),true)}));
        let modules: Vec<_> = self.plugins_impl().into_iter().map(|m| {
            json!({"name": if m.problem.is_some() {"(invalid)"} else {identifier(&m.name)}, "version":version(&m.version),
                "enabled":m.enabled, "inactive":m.inactive.as_ref().map(|issue| identifier(&issue.code)),
                "invalid":m.problem.is_some(), "fault":m.status.is_some(), "hooks":m.hooks.len(),
                "tools":m.tools.len(), "granted":m.granted.len(), "requested":m.requested.len()})
        }).collect();
        let mut env = base_environment();
        env["corpus"] = json!(corpus);
        env["save_schema"] = json!(world::SCHEMA_VERSION);
        env["endpoints"] = json!(models);
        let device = self.home.desktop();
        env["device"] = json!({
            "tray":device.show_tray, "quit_warning":device.warn_quit, "background":device.background,
            "notifications":device.notifications, "badge":device.badge, "notification_preview":device.preview,
        });
        env["configuration"] = json!({
            "network": self.home.network().mode,
            "language": self.home.interface_language().unwrap_or_default(),
            "save_open": !self.open_save().is_empty(), "profiles": e.profiles.len(),
            "models": e.profiles.iter().map(|p|p.models.len()).sum::<usize>(),
            "separate_host_role": e.roles.as_ref().is_some_and(|r|r.host.is_some()),
            "modules": modules.len(), "active_modules":modules.iter().filter(|m|m["enabled"]==true && m["inactive"].is_null() && m["invalid"]==false).count(),
        });
        (env, Value::Array(modules))
    }

    pub(super) fn diagnostic_report(&self) -> DiagnosticReport {
        report(&self.home.logs(), || self.diagnostic_environment())
    }

    pub fn capture_environment(&self) {
        let dir = self.home.logs();
        if self.is_retired() || !diagnostics::enabled(&dir) {
            return;
        }
        let (env, modules) = self.diagnostic_environment();
        let snapshot =
            pretty(&json!({"environment":env, "modules":modules, "at_ms":self.now().ms}));
        let _ = diagnostics::write_environment(&dir, snapshot.as_bytes());
    }

    /// Log mutations and slow reads, never command arguments, IDs or result values.
    pub fn command_completed(&self, command: &'static str, elapsed_ms: u64) {
        let action = matches!(
            command,
            "app_status"
                | "new_save"
                | "create_save"
                | "switch_save"
                | "log_out"
                | "copy_save"
                | "rename_save"
                | "delete_save"
                | "export_save"
                | "import_save"
                | "choose_corpus"
                | "set_corpus"
                | "set_plugin_enabled"
                | "set_device_setting"
                | "update_settings"
                | "update_user_profile"
                | "set_tier"
                | "set_away"
                | "set_mode"
                | "set_network"
                | "set_quiet_hours"
                | "set_interface_language"
                | "set_password"
                | "unlock"
                | "set_key"
                | "set_user_avatar"
                | "set_auto_update_check"
                | "setup_endpoint"
                | "set_role"
                | "add_profile"
                | "update_profile"
                | "remove_profile"
                | "fetch_models"
                | "send_message"
                | "regenerate"
                | "delete_message"
                | "rewind"
                | "forward"
                | "open_direct"
                | "create_group"
                | "add_members"
                | "remove_member"
                | "delete_group"
                | "archive_channel"
                | "mute_channel"
                | "pin_channel"
                | "edit_fact"
                | "delete_fact"
                | "purge_fact"
                | "restore_fact"
                | "clear_storage"
        );
        if action
            || elapsed_ms >= 500
                && !matches!(
                    command,
                    "diagnostics" | "clear_diagnostics" | "set_diagnostics"
                )
        {
            self.record_command(
                command,
                if action {
                    Event::Completed
                } else {
                    Event::Slow
                },
                elapsed_ms,
            );
        }
    }

    pub fn command_failed(&self, command: &'static str, error: &ApiError, elapsed_ms: u64) {
        let event = match error {
            ApiError::Io { .. } => Event::Io,
            ApiError::Endpoint { .. } => Event::Endpoint,
            ApiError::Keychain { .. } => Event::Keychain,
            ApiError::NotImplemented => Event::NotImplemented,
            ApiError::Invalid { .. } => Event::InvalidInput,
            ApiError::Disabled { .. } | ApiError::NoPersona { .. } => Event::Unavailable,
            ApiError::NotFound => Event::Missing,
            ApiError::Busy => Event::Busy,
            ApiError::Exists | ApiError::OpenElsewhere => Event::Conflict,
            ApiError::Locked | ApiError::WrongPassword => Event::Locked,
            ApiError::NeedsMigration { .. } => Event::NeedsMigration,
            ApiError::NewerSave => Event::NewerSave,
            ApiError::QuotaExhausted { .. } => Event::RateLimited,
            ApiError::NoEndpoint => Event::NoEndpoint,
        };
        self.log_failure(command, event, elapsed_ms);
    }

    pub(super) fn log_failure(&self, command: &str, event: Event, elapsed_ms: u64) {
        self.record_command(command, event, elapsed_ms);
        if matches!(
            event,
            Event::Io | Event::Keychain | Event::Endpoint | Event::Failed
        ) {
            self.capture_environment();
        }
    }

    fn record_command(&self, command: &str, event: Event, elapsed_ms: u64) {
        if self.is_retired() {
            return;
        }
        use Operation::*;
        let op = match command {
            "app_status" => Some(Startup),
            "log_out" => Some(LogOut),
            "set_quiet_hours"
            | "quiet_hours"
            | "set_device_setting"
            | "device_settings"
            | "set_interface_language"
            | "set_auto_update_check" => Some(DevicePreference),
            "channels" | "host_channel" | "open_direct" | "favorites_channel" => Some(Channels),
            "archive_channel" | "pin_channel" | "mute_channel" | "mark_read" => {
                Some(ChatPreference)
            }
            "history" => Some(History),
            "shared_items" | "shared_thumbnail" => Some(SharedItems),
            "search_messages" | "search_channel_messages" | "find_people" => Some(Search),
            "avatar"
            | "host_avatar"
            | "user_avatar"
            | "player_picture"
            | "player_portraits"
            | "set_user_avatar"
            | "default_user_avatar" => Some(Portrait),
            "create_group" | "delete_group" | "add_members" | "remove_member"
            | "rename_channel" | "set_topic" | "set_channel_avatar" => Some(Group),
            "roster" | "person_page" | "set_mode" => Some(Roster),
            "facts" | "edit_fact" | "delete_fact" | "restore_fact" | "purge_fact"
            | "settle_plan" => Some(Memory),
            "quota" | "set_tier" | "usage_history" => Some(Quota),
            "presence" | "set_away" | "away" => Some(Presence),
            "test_endpoint" => Some(TestEndpoint),
            "fetch_models" => Some(FetchModels),
            "setup_endpoint" | "add_profile" | "update_profile" | "remove_profile" => Some(Profile),
            "set_role" => Some(Role),
            "set_key" => Some(Key),
            "set_network" | "network" => Some(Network),
            "new_save" | "create_save" | "check_new_save" => Some(NewSave),
            "switch_save" => Some(SwitchSave),
            "check_save" => Some(CheckSave),
            "copy_save" => Some(CopySave),
            "rename_save" => Some(RenameSave),
            "import_save" => Some(ImportSave),
            "export_save" => Some(ExportSave),
            "delete_save" => Some(DeleteSave),
            "unlock" => Some(Unlock),
            "set_password" => Some(Password),
            "storage_usage" | "clear_storage" | "set_home_location" => Some(Storage),
            "set_corpus" | "choose_corpus" | "read_unit" | "search_corpus" => Some(Corpus),
            "set_plugin_enabled" | "plugin_frame" => Some(Plugin),
            "settings" | "update_settings" | "update_user_profile" => Some(Settings),
            "send_message" => Some(Send),
            "forward" => Some(Forward),
            "rewind" => Some(Rewind),
            "regenerate" => Some(Regenerate),
            "delete_message" => Some(DeleteMessage),
            "check_update" => Some(Update),
            _ => None,
        };
        let area = match command {
            "set_network" | "network" | "set_key" | "test_endpoint" | "fetch_models"
            | "setup_endpoint" | "endpoints" | "set_role" => Area::Endpoint,
            "storage_usage" | "clear_storage" | "export_save" | "import_save" | "new_save"
            | "create_save" | "check_new_save" | "switch_save" | "delete_save" => Area::Storage,
            "set_corpus" | "choose_corpus" | "search_corpus" | "read_unit" => Area::Corpus,
            "set_user_avatar"
            | "avatar"
            | "host_avatar"
            | "user_avatar"
            | "player_portraits"
            | "player_picture"
            | "default_user_avatar" => Area::Media,
            "send_message" | "regenerate" | "rewind" | "delete_message" => Area::Direct,
            "create_group" | "add_members" | "remove_member" | "delete_group" => Area::Group,
            "settings"
            | "update_settings"
            | "update_user_profile"
            | "device_settings"
            | "set_device_setting" => Area::Settings,
            _ => Area::Client,
        };
        let mut row = Record::new(self.now().ms, area, event);
        row.operation = op;
        row.elapsed_ms = Some(elapsed_ms);
        diagnostics::record(&self.home.logs(), row);
    }
}
