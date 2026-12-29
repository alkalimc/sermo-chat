//! Only allow desktop-owned keys through IPC. Network settings, endpoint
//! profiles, plugin grants and credentials keep their own checked operations.
use super::{ApiError, ApiResult, Engine, Home, endpoints, io, place};
use api::views::NetworkSetting;
use save_store::config_file;
use serde_json::Value;
const DESKTOP: [&str; 12] = [
    "notifications",
    "notification_preview",
    "unread_badge",
    "run_in_background",
    "show_tray",
    "warn_quit",
    "spellcheck",
    "theme",
    "send_key",
    "appearance",
    "shortcuts",
    "shot",
];
fn valid_shortcut(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    let mut rest = value;
    let mut modified = false;
    for prefix in ["Mod+", "Alt+", "Shift+"] {
        if let Some(next) = rest.strip_prefix(prefix) {
            modified |= prefix != "Shift+";
            rest = next;
        }
    }
    if let Some(f) = rest.strip_prefix('F')
        && f.bytes().all(|c| c.is_ascii_digit())
        && f.parse::<u8>().is_ok_and(|n| (1..=12).contains(&n))
        && !f.starts_with('0')
    {
        return true;
    }
    modified
        && ((rest.len() == 1 && "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789,./;='[]\\`-".contains(rest))
            || matches!(
                rest,
                "Home"
                    | "End"
                    | "ArrowLeft"
                    | "ArrowRight"
                    | "ArrowUp"
                    | "ArrowDown"
                    | "PageUp"
                    | "PageDown"
            ))
}
fn shortcuts(value: &Value) -> bool {
    let Some(items) = value.as_object() else {
        return false;
    };
    let mut full = known_shortcuts().clone();
    for (name, v) in items {
        let Some(v) = v.as_str().filter(|s| valid_shortcut(s)) else {
            return false;
        };
        let Some(slot) = full.get_mut(name) else {
            return false;
        };
        *slot = v.to_owned();
    }
    let mut seen = std::collections::HashSet::new();
    full.values().all(|v| v.is_empty() || seen.insert(v))
}
fn owns(key: &str, name: &str) -> bool {
    match key {
        "appearance" => matches!(
            name,
            "compact"
                | "wide"
                | "reduce"
                | "hidePreview"
                | "size"
                | "lightPreset"
                | "darkPreset"
                | "classicAccent"
                | "dayAccent"
                | "tintedAccent"
                | "nightAccent"
                | "systemAccent"
                | "classicColor"
                | "dayColor"
                | "tintedColor"
                | "nightColor"
                | "accent"
                | "doubleClickReply"
                | "quickReply"
                | "largeEmoji"
        ),
        "shot" => matches!(
            name,
            "background" | "dark" | "dates" | "sender" | "follow" | "theme" | "colorful"
        ),
        "shortcuts" => known_shortcuts().contains_key(name),
        _ => false,
    }
}
fn project(key: &str, mut v: Value) -> Value {
    if let Some(fields) = v.as_object_mut() {
        fields.retain(|name, _| owns(key, name));
    }
    v
}
fn known_shortcuts() -> &'static std::collections::BTreeMap<String, String> {
    static KEYS: std::sync::OnceLock<std::collections::BTreeMap<String, String>> =
        std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        serde_json::from_str(include_str!("shortcuts.json")).expect("built-in shortcuts")
    })
}
fn valid(key: &str, value: &Value) -> bool {
    match key {
        "theme" => matches!(value.as_str(), Some("system" | "light" | "dark")),
        "send_key" => matches!(value.as_str(), Some("mod" | "enter")),
        "language" => matches!(value.as_str(), Some("corpus" | "en" | "zh")),
        "notifications"
        | "notification_preview"
        | "unread_badge"
        | "run_in_background"
        | "show_tray"
        | "warn_quit"
        | "spellcheck"
        | "update_check"
        | "diagnostics" => value.is_boolean(),
        "shortcuts" => shortcuts(value),
        "appearance" | "shot" => value.as_object().is_some_and(|fields| {
            fields.iter().all(|(name, field)| {
                owns(key, name)
                    && match name.as_str() {
                        "size" => matches!(field.as_str(), Some("small" | "regular" | "large")),
                        "theme" => matches!(
                            field.as_str(),
                            Some("system" | "classic" | "day" | "tinted" | "night")
                        ),
                        "lightPreset" => matches!(field.as_str(), Some("classic" | "day")),
                        "darkPreset" => matches!(field.as_str(), Some("tinted" | "night")),
                        "classicColor" | "dayColor" | "tintedColor" | "nightColor" => {
                            field.as_str().is_some_and(|color| {
                                color.len() == 7
                                    && color.starts_with('#')
                                    && color[1..].bytes().all(|c| c.is_ascii_hexdigit())
                            })
                        }
                        "accent" | "classicAccent" | "dayAccent" | "tintedAccent"
                        | "nightAccent" => matches!(
                            field.as_str(),
                            Some(
                                "teal"
                                    | "blue"
                                    | "violet"
                                    | "rose"
                                    | "amber"
                                    | "slate"
                                    | "gold"
                                    | "green"
                                    | "red"
                            )
                        ),
                        _ => field.is_boolean(),
                    }
            })
        }),
        _ => false,
    }
}

pub fn check_settings(home: &Home) -> ApiResult<()> {
    let path = home.params();
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io(e)),
    };
    let file: toml::Table = toml::from_str(&raw).map_err(|e: toml::de::Error| {
        let pos = e.span().map_or(0, |span| span.start);
        let seen = raw.get(..pos).unwrap_or("");
        io(format!(
            "settings.toml line {}, column {}: {}",
            seen.matches('\n').count() + 1,
            seen.rsplit('\n').next().unwrap_or("").chars().count() + 1,
            e.message()
        ))
    })?;
    for key in DESKTOP
        .into_iter()
        .chain(["language", "update_check", "diagnostics"])
    {
        if let Some(v) = file.get(key)
            && !valid(key, &project(key, serde_json::to_value(v).map_err(io)?))
        {
            return Err(io(format!("settings.toml: invalid {key}")));
        }
    }
    if let Some(v) = file.get("network") {
        let network: NetworkSetting = v
            .clone()
            .try_into()
            .map_err(|_| io("settings.toml: invalid network"))?;
        place::check_network(&network)?;
    }
    let params = crate::params::Params::from_toml(&raw)
        .map_err(|_| io("settings.toml: invalid parameters"))?;
    home.quiet_hours(&params.world.seed.quiet_hours)
        .map_err(io)?;
    if !params.media.cache_gb.is_finite() || params.media.cache_gb < 0.0 {
        return Err(io("settings.toml: invalid media.cache_gb"));
    }
    endpoints::decode(&raw)?;
    Ok(())
}
impl Engine {
    /// Only the allowlisted presentation preferences, even before a save opens.
    pub fn device_preferences(home: &Home) -> ApiResult<String> {
        Ok(Self::presentation(home)?.to_string())
    }

    /// The same validated projection for native clients without a JSON round trip.
    pub fn presentation(home: &Home) -> ApiResult<Value> {
        let mut obj = serde_json::Map::new();
        let file = config_file::read(home.root()).map_err(io)?;
        for key in DESKTOP {
            if let Some(v) = file.get(key) {
                let value = project(key, serde_json::to_value(v).map_err(io)?);
                if valid(key, &value) {
                    obj.insert(key.into(), value);
                }
            }
        }
        Ok(Value::Object(obj))
    }

    /// Patch only the requested fields. Keep preferences owned by other versions.
    pub fn patch_appearance(home: &Home, fields: &Value) -> ApiResult<()> {
        if !valid("appearance", fields) {
            return Err(ApiError::Invalid {
                field: "appearance".into(),
            });
        }
        config_file::update_group(home.root(), "appearance", fields).map_err(io)
    }
    pub(super) fn update_device(&self, key: &str, raw: &str) -> ApiResult<()> {
        let invalid = || ApiError::Invalid {
            field: "preferences".into(),
        };
        if raw.len() > 16384 || !DESKTOP.contains(&key) {
            return Err(invalid());
        }
        let value: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
        if !valid(key, &value) {
            return Err(invalid());
        }
        let mut edit = config_file::Edit::open(self.home.root()).map_err(io)?;
        if value.is_object() {
            edit.replace_fields(key, &value, |name| owns(key, name))
                .map_err(io)?;
        } else {
            edit.put(key, &value).map_err(io)?;
        }
        edit.commit().map_err(io)
    }
}
