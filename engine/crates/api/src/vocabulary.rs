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
    words.get(key).filter(|value| !value.trim().is_empty())
}

pub fn language(tag: &str) -> &str {
    tag.split(['-', '_']).next().unwrap_or_default()
}

pub fn chinese(words: &Words) -> bool {
    words
        .get("locale")
        .is_some_and(|tag| language(tag).eq_ignore_ascii_case("zh"))
}

pub fn content(words: &Words) -> Words {
    FIELDS
        .values()
        .flatten()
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
        for field in &FIELDS[family] {
            let mut tag = target;
            loop {
                if let Some(value) = entry(words, &format!("i18n.{tag}.{field}")) {
                    result.insert(field.clone(), value.clone());
                    break;
                }
                if let Some((parent, _)) = tag.rsplit_once('-') {
                    tag = parent;
                } else {
                    if (family == "identity" || language(&source) == language(target))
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
    result
}
