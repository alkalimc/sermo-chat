//! Only these content fields can cross into a client. Optional translations
//! are flat i18n.<language-tag>.<field> entries, so readers can skip new keys.
use crate::views::InterfaceLanguage;
use std::collections::BTreeMap;
use std::sync::LazyLock;

type Words = BTreeMap<String, String>;
static FIELDS: LazyLock<BTreeMap<String, Vec<String>>> =
    LazyLock::new(|| serde_json::from_str(include_str!("content.json")).expect("content contract"));

// A blank entry in an older pack must not hide a parent translation or
// a built-in default. Preserve whitespace in nonempty templates.
fn entry<'a>(words: &'a Words, key: &str) -> Option<&'a String> {
    let field = key
        .strip_prefix("i18n.")
        .and_then(|rest| rest.split_once('.'))
        .map_or(key, |(_, field)| field);
    words.get(key).filter(|value| {
        !value.trim().is_empty()
            && (!field.starts_with(PLAYER_LABEL)
                || (value.chars().take(65).count() <= 64 && !value.chars().any(char::is_control)))
            && (!(field == PLAYER_SUMMARY || field.starts_with(PLAYER_PREFIX))
                || (value.chars().take(321).count() <= 320 && !value.chars().any(char::is_control)))
    })
}

pub fn language(tag: &str) -> &str {
    tag.split(['-', '_']).next().unwrap_or_default()
}

pub fn chinese(words: &Words) -> bool {
    words
        .get("locale")
        .is_some_and(|tag| language(tag).eq_ignore_ascii_case("zh"))
}

pub const PLAYER_SUMMARY: &str = "user.summary";
const PLAYER_PREFIX: &str = "user.summary.";
const PLAYER_LABEL: &str = "user.label.";
const PLAYER_DEFAULT: &str = "user.default";

/// A variant is a source declaration, never a key invented by a translation.
fn profile(key: &str) -> bool {
    key.strip_prefix(PLAYER_PREFIX).is_some_and(valid_player_id)
}

pub fn valid_player_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().take(49).count() <= 48
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
}

pub fn player_identity<'a>(words: &'a Words, id: Option<&'a str>) -> Option<&'a str> {
    let declared =
        |id: &&str| valid_player_id(id) && entry(words, &format!("{PLAYER_PREFIX}{id}")).is_some();
    id.filter(declared).or_else(|| {
        entry(words, PLAYER_DEFAULT)
            .map(String::as_str)
            .filter(declared)
    })
}

/// Display names and occupational titles are independent. Older packs can
/// still offer a generic profile with no named default.
pub fn player_label<'a>(words: &'a Words, id: Option<&str>) -> Option<&'a str> {
    player_identity(words, id)
        .and_then(|id| entry(words, &format!("{PLAYER_LABEL}{id}")))
        .or_else(|| entry(words, "user.you"))
        .map(String::as_str)
}

pub fn player_summary<'a>(words: &'a Words, id: Option<&str>) -> Option<&'a str> {
    player_identity(words, id)
        .and_then(|id| entry(words, &format!("{PLAYER_PREFIX}{id}")))
        .or_else(|| entry(words, PLAYER_SUMMARY))
        .map(String::as_str)
}

pub fn content(words: &Words) -> Words {
    FIELDS
        .values()
        .flatten()
        .chain(words.keys().filter(|key| {
            profile(key)
                || key.strip_prefix(PLAYER_LABEL).is_some_and(|id| {
                    valid_player_id(id) && entry(words, &format!("{PLAYER_PREFIX}{id}")).is_some()
                })
        }))
        .filter_map(|key| entry(words, key).map(|value| (key.clone(), value.clone())))
        .collect()
}

/// Select the exact content translation, then progressively less specific
/// tags. Untranslated proper names survive even across language families.
pub fn interface(words: &Words, choice: InterfaceLanguage) -> Words {
    let source = entry(words, "locale").map_or("en", String::as_str);
    let source = source.to_ascii_lowercase().replace('_', "-");
    let target = match choice {
        InterfaceLanguage::English => "en",
        InterfaceLanguage::Chinese => "zh-cn",
        InterfaceLanguage::Corpus if matches!(language(&source), "zh" | "en") => &source,
        InterfaceLanguage::Corpus => "en",
    };
    let mut result = Words::new();
    if language(target) == "zh" {
        result.insert("locale".into(), "zh-CN-u-hc-h23".into());
    }
    for family in ["identity", "localized"] {
        let variants = words.keys().filter(|key| match family {
            "identity" => key.strip_prefix(PLAYER_LABEL).is_some_and(|id| {
                valid_player_id(id) && entry(words, &format!("{PLAYER_PREFIX}{id}")).is_some()
            }),
            _ => profile(key) && entry(words, key).is_some(),
        });
        for field in FIELDS[family].iter().chain(variants) {
            let mut tag = target;
            loop {
                if let Some(value) = entry(words, &format!("i18n.{tag}.{field}")) {
                    result.insert(field.clone(), value.clone());
                    break;
                }
                if let Some((parent, _)) = tag.rsplit_once('-') {
                    tag = parent;
                } else {
                    if (family == "identity"
                        || field == PLAYER_SUMMARY
                        || field.starts_with(PLAYER_PREFIX)
                        || language(&source) == language(target))
                        && let Some(value) = entry(words, field)
                    {
                        result.insert(field.clone(), value.clone());
                    }
                    break;
                }
            }
        }
    }
    // Aliases describe how an existing group is addressed, not a UI label.
    if let Some(alias) = entry(words, "host.alias") {
        result.insert("host.alias".into(), alias.clone());
    }
    if let Some(id) = player_identity(words, None) {
        result.insert(PLAYER_DEFAULT.into(), id.to_owned());
    }
    result
}
