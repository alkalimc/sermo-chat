//! Check the checked-in bindings without changing the UI checkout.

#[path = "bindings/palette.rs"]
mod palette;
use std::fs;
use std::path::PathBuf;

#[test]
fn export_bindings() {
    let path = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("run with cargo test"))
        .join("../../../frontend/ui/src/api/gen.ts");
    use api::interface::*;
    let css = path.parent().unwrap().join("../styles/tokens.css");
    let themes: Vec<palette::Preset> = serde_json::from_str(
        &fs::read_to_string(path.parent().unwrap().join("../config/themes.json")).unwrap(),
    )
    .unwrap();
    let colors = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/sermo-terminal/src/chat/tui/theme/colors.rs");
    let generated = palette::render(&fs::read_to_string(css).unwrap(), &themes);
    if std::env::var("SERMO_UPDATE_BINDINGS").as_deref() == Ok("1") {
        fs::write(&colors, &generated).unwrap();
    }
    assert_eq!(
        fs::read_to_string(colors).unwrap(),
        generated,
        "regenerate the terminal colors"
    );
    let interface = path.parent().unwrap().join("../lib/interface.ts");
    let contract = format!(
        "// Generated from api::interface and config/themes.json by cargo test -p sermo --test bindings.\nexport const settings = {} as const;\nexport const intervals = {:?} as const;\nexport const customMinutes = {};\nexport const maxMinutes = {};\nexport const themes = {} as const;\n",
        serde_json::to_string(SETTINGS).unwrap(),
        INTERVALS,
        CUSTOM_MINUTES,
        MAX_MINUTES,
        serde_json::to_string(&themes).unwrap()
    );
    if std::env::var("SERMO_UPDATE_BINDINGS").as_deref() == Ok("1") {
        fs::write(&interface, &contract).unwrap();
    }
    assert_eq!(
        fs::read_to_string(interface).unwrap(),
        contract,
        "regenerate the shared client settings"
    );
    let limits = path.parent().unwrap().join("../config/biography.json");
    let policy = format!(
        "{{ \"min\": {}, \"max\": {} }}\n",
        application::BIO_MIN,
        application::BIO_MAX
    );
    if std::env::var("SERMO_UPDATE_BINDINGS").as_deref() == Ok("1") {
        fs::write(&limits, &policy).unwrap();
    }
    assert_eq!(
        fs::read_to_string(limits).unwrap(),
        policy,
        "profile limits"
    );
    let shortcuts = path.parent().unwrap().join("../lib/shortcuts.json");
    let defaults = include_str!("../../../crates/application/src/engine/shortcuts.json");
    if std::env::var("SERMO_UPDATE_BINDINGS").as_deref() == Ok("1") {
        fs::write(&shortcuts, defaults).unwrap();
    }
    assert_eq!(
        fs::read_to_string(shortcuts).unwrap(),
        defaults,
        "desktop shortcuts are out of date"
    );
    let dir = tempfile::tempdir().unwrap();
    let export = || {
        let file = dir.path().join("gen.ts");
        sermo::export_bindings(&file).expect("export TypeScript bindings");
        let text = fs::read_to_string(&file).unwrap();
        fs::remove_file(file).unwrap();
        text
    };
    let first = export();
    assert!(first == export(), "export is not deterministic");
    // Specta inserts trailing spaces before inline field documentation.
    let expected = first
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    if std::env::var("SERMO_UPDATE_BINDINGS").as_deref() == Ok("1") {
        fs::write(&path, &expected).expect("write TypeScript bindings");
    }
    let actual = fs::read_to_string(&path).expect("read bindings from the frontend checkout");
    if actual != expected {
        let line = actual
            .split_inclusive('\n')
            .zip(expected.split_inclusive('\n'))
            .take_while(|(a, b)| a == b)
            .count()
            + 1;
        panic!(
            "gen.ts differs at line {line}. Review the contract, then run \
             SERMO_UPDATE_BINDINGS=1 cargo test --locked -p sermo --test bindings"
        );
    }
}
