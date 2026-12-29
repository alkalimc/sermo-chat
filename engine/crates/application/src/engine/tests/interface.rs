use super::*;

#[tokio::test]
async fn wording_never_exports_or_rewrites_model_instructions() {
    let r = rig();
    let e = &r.engine;
    for language in [InterfaceLanguage::Corpus, InterfaceLanguage::English] {
        e.set_interface_language(language).await.unwrap();
        let entries = e.wording().await.unwrap().entries;
        assert!(!entries.contains_key("harness.rules"));
        assert!(!entries.contains_key("tool.search"));
        assert_eq!(entries["host.name"], "Host");
    }
    let original = &e.corpus.as_ref().unwrap().conversation.wording;
    assert_eq!(original["harness.rules"], "agent instruction");
    assert_eq!(original["tool.search"], "tool description");
}

#[tokio::test]
async fn hidden_roles_still_protect_their_profile_and_survive_edits() {
    let home = temp_home();
    home.create().unwrap();
    let original = r#"
[[profile]]
name = "offline"
base_url = "http://localhost/v1"
wire_api = "messages"
[[profile.model]]
id = "listed"
native_tools = false
forced_tool = false
vision = false
context_window = 10000
price_in = 0.5
[[profile]]
name = "other"
base_url = "http://localhost/v1"
wire_api = "chat"
[roles]
chat = { profile = "offline", model = "listed", reasoning = "low" }
persona = { profile = "offline", model = "private-model", reasoning = "private-effort" }
"#;
    std::fs::write(home.endpoints(), original).unwrap();
    let e = Engine::open(home.clone(), None, Ports::default()).unwrap();
    let view = e.endpoints().await.unwrap();
    let roles = view.roles.as_ref().unwrap();
    assert_eq!(roles.chat.reasoning.as_deref(), Some("low"));
    assert!(!view.profiles[0].can_remove && view.profiles[1].can_remove);
    let json = serde_json::to_string(&view).unwrap();
    for hidden in ["persona", "private-model", "private-effort"] {
        assert!(!json.contains(hidden));
    }

    // The remaining reference is invisible to clients after switching chat.
    e.set_role(RoleKind::Chat, Some(chat_role("other")))
        .await
        .unwrap();
    let mut renamed = view.profiles[0].profile.clone();
    renamed.name = "renamed".into();
    e.update_profile("offline".into(), renamed.clone())
        .await
        .unwrap();
    let view = e.endpoints().await.unwrap();
    assert!(view.profiles.iter().all(|p| !p.can_remove));
    assert_eq!(
        e.remove_profile("renamed".into()).await,
        Err(ApiError::Invalid {
            field: "profile".into()
        })
    );

    let saved = std::fs::read_to_string(home.endpoints()).unwrap();
    let parsed = Endpoints::from_toml(&saved).unwrap();
    assert_eq!(parsed.profiles[0], renamed);
    let roles = parsed.roles.unwrap();
    assert_eq!(roles.chat, chat_role("other"));
    let persona = roles.persona.unwrap();
    assert_eq!(persona.profile, "renamed");
    assert_eq!(persona.model, "private-model");
    assert_eq!(persona.reasoning.as_deref(), Some("private-effort"));
}

#[tokio::test]
async fn personal_settings_share_one_device_file_without_allowing_keychain_or_plugin_edits() {
    let r = rig();
    let e = &r.engine;
    let path = e.home.params();
    std::fs::write(
        &path,
        "# note\nlanguage='en'\n[appearance]\nfuture_option=7 # future\n[future]\noption=9\n",
    )
    .unwrap();
    e.set_device_setting("theme".into(), r#""light""#.into())
        .await
        .unwrap();
    e.set_device_setting(
        "appearance".into(),
        r##"{"size":"large","reduce":true,"accent":"violet","lightPreset":"day","darkPreset":"tinted","dayAccent":"gold","tintedColor":"#12AbEF","systemAccent":true,"quickReply":false,"doubleClickReply":false,"largeEmoji":true}"##.into(),
    )
    .await
    .unwrap();
    e.set_device_setting("shot".into(), r#"{"theme":"classic","sender":true}"#.into())
        .await
        .unwrap();
    for (key, value) in [("warn_quit", "true"), ("show_tray", "false")] {
        e.set_device_setting(key.into(), value.into())
            .await
            .unwrap();
    }
    e.set_diagnostics(false).await.unwrap();
    e.add_profile(profile("machine")).await.unwrap();
    for key in [
        "profile",
        "roles",
        "plugins",
        "network",
        "diagnostics",
        "screen_lock",
    ] {
        assert!(e.set_device_setting(key.into(), "{}".into()).await.is_err());
    }
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(
        raw.contains("# note") && raw.contains("option=9") && raw.contains("diagnostics = false")
    );
    let new = Engine::open(e.home.clone(), None, e.ports.clone()).unwrap();
    assert_eq!(new.current_endpoints().profiles, [profile("machine")]);
    let data: serde_json::Value =
        serde_json::from_str(&new.device_settings().await.unwrap()).unwrap();
    assert!(raw.contains("future_option=7 # future"));
    assert!(data["appearance"].get("future_option").is_none());
    assert!(new.home.desktop().warn_quit);
    assert!(!new.home.desktop().show_tray);
    assert_eq!(data["theme"], "light");
    assert_eq!(data["appearance"]["size"], "large");
    assert_eq!(data["appearance"]["accent"], "violet");
    assert_eq!(data["appearance"]["lightPreset"], "day");
    assert_eq!(data["appearance"]["dayAccent"], "gold");
    assert_eq!(data["appearance"]["tintedColor"], "#12AbEF");
    assert_eq!(data["appearance"]["systemAccent"], true);
    assert_eq!(data["appearance"]["darkPreset"], "tinted");
    assert_eq!(data["shot"]["theme"], "classic");
    assert_eq!(data["appearance"]["quickReply"], false);
    assert_eq!(data["appearance"]["doubleClickReply"], false);
    assert_eq!(data["appearance"]["largeEmoji"], true);
    for raw in [
        r#"{"accent":"unknown"}"#,
        r##"{"nightColor":"#zzzzzz"}"##,
        r#"{"systemAccent":"on"}"#,
        r#"{"lightPreset":"tinted"}"#,
        r#"{"darkPreset":"day"}"#,
        r#"{"largeEmoji":"yes"}"#,
        r#"{"quickReply":"yes"}"#,
    ] {
        assert!(
            new.set_device_setting("appearance".into(), raw.into())
                .await
                .is_err()
        );
    }
    assert!(data.get("profile").is_none());
}
