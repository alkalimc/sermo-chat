//! Export only the opaque sRGB tokens used by the terminal. The executable
//! has no dependency on the CSS file or a runtime stylesheet parser.
use std::collections::BTreeMap;
use std::fmt::Write;

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    label: String,
    mode: String,
}

pub fn render(css: &str, presets: &[Preset]) -> String {
    let mut rules = BTreeMap::<&str, BTreeMap<&str, &str>>::new();
    for block in css.split('}') {
        let Some((header, declarations)) = block.split_once('{') else {
            continue;
        };
        let selector = header
            .rsplit("*/")
            .next()
            .unwrap()
            .split(',')
            .next()
            .unwrap()
            .trim();
        if !selector.starts_with(":root") {
            continue;
        }
        let colors = rules.entry(selector).or_default();
        for declaration in declarations.split(';') {
            let Some((key, code)) = declaration
                .rsplit("*/")
                .next()
                .unwrap()
                .trim()
                .split_once(':')
            else {
                continue;
            };
            if let Some(rgb) = code.trim().strip_prefix('#')
                && rgb.len() == 6
            {
                colors.insert(key.trim_start_matches("--"), rgb);
            }
        }
    }
    let mut out = String::from(
        "// Generated from config/themes.json and styles/tokens.css by cargo test -p sermo --test bindings.\nuse super::Tones;\n\n",
    );
    let mut names = Vec::new();
    for Preset { label: name, mode } in presets {
        assert!(matches!(mode.as_str(), "light" | "dark"));
        assert!(!name.is_empty() && name.bytes().all(|c| c.is_ascii_lowercase()));
        names.push(name.to_uppercase());
    }
    writeln!(
        out,
        "pub(super) const PRESETS: &[Tones] = &[{}];",
        names.join(", ")
    )
    .unwrap();
    for Preset { label: name, mode } in presets {
        let base = format!(":root[data-theme=\"{mode}\"]");
        let mut colors = rules[":root"].clone();
        if let Some(defaults) = rules.get(base.as_str()) {
            colors.extend(defaults)
        }
        colors.extend(&rules[format!("{base}[data-{mode}-preset=\"{name}\"]").as_str()]);
        writeln!(
            out,
            "pub(super) const {}: Tones = Tones {{",
            name.to_uppercase()
        )
        .unwrap();
        writeln!(out, "    name: {name:?},").unwrap();
        writeln!(out, "    light: {},", mode == "light").unwrap();
        for key in [
            "ink",
            "bg",
            "panel",
            "field",
            "muted",
            "accent",
            "accent-fill",
            "accent-ink",
            "own",
            "other",
            "stamp-own",
            "danger",
            "warn",
            "band",
        ] {
            writeln!(out, "    {}: 0x{},", key.replace('-', "_"), colors[key]).unwrap();
        }
        out.push_str("};\n");
    }
    out.push_str("\npub(super) const ACCENTS: &[(&str, u32, u32, u32)] = &[\n");
    for (key, colors) in &rules {
        if let Some(name) = key
            .strip_prefix(":root[data-accent=\"")
            .and_then(|x| x.strip_suffix("\"]"))
        {
            let light =
                &rules[format!(":root[data-theme=\"light\"][data-accent=\"{name}\"]").as_str()];
            writeln!(
                out,
                "    (\"{name}\", 0x{}, 0x{}, 0x{}),",
                colors["accent"], light["accent"], colors["accent-fill"]
            )
            .unwrap();
        }
    }
    out.push_str("];\n");
    out
}
