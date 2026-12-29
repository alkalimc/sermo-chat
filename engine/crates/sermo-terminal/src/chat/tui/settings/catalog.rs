//! Terminal-specific contents. The shared interface orders and groups the
//! top-level pages, supplies lock intervals, and owns the page identifiers.
//! These descriptions contain no runtime state or terminal I/O.
use super::{Choice, Field};
use api::{
    interface::Page,
    types::Tier,
    views::{InterfaceLanguage, RoleKind},
};

/// Wording key and the two fallbacks for corpora without that key.
pub(super) type Label = (&'static str, &'static str, &'static str);

pub(super) enum Destination {
    Open(&'static Group),
    Run(Label, &'static str),
    Omit,
}

pub(super) struct Group {
    pub title: Label,
    pub rows: &'static [Row],
}

#[derive(Clone, Copy)]
pub(super) enum Row {
    Command(Label, &'static str),
    Danger(Label, &'static str),
    Edit(Label, Field),
    QuietSwitch(Label, &'static str, &'static str),
    Password(Label, &'static str),
    Duration(Label),
    NightMode,
    Presets,
    Compact(Label),
    Role(RoleKind),
    Intensity(Label, Tier, &'static str),
    Language(Label, InterfaceLanguage, &'static str),
}

pub(super) const fn destination(page: Page) -> Destination {
    use Destination::*;
    use Row::*;
    match page {
        Page::Account => Open(&Group {
            title: ("settings.page.account", "My account", "我的账号"),
            rows: &[
                Edit(("profile.name", "Name", "姓名"), Field::Name),
                Edit(("profile.bio", "Bio", "个人简介"), Field::Bio),
                Edit(("profile.birthday", "Birthday", "生日"), Field::Birthday),
            ],
        }),
        Page::Quiet => Open(&Group {
            title: ("settings.page.quiet", "Notifications", "通知"),
            rows: &[
                QuietSwitch(
                    ("quiet.dnd", "Do not disturb", "免打扰"),
                    "/quiet on",
                    "/quiet off",
                ),
                Edit(("tui.hours", "Quiet hours", "免打扰时间"), Field::Quiet),
            ],
        }),
        Page::Privacy => Open(&Group {
            title: (
                "settings.page.privacy",
                "Privacy and security",
                "隐私与安全",
            ),
            rows: &[Password(
                ("privacy.password", "Password", "密码"),
                "/password on",
            )],
        }),
        Page::Chats => Open(&Group {
            title: ("settings.page.chats", "Chat settings", "聊天设置"),
            rows: &[
                NightMode,
                Presets,
                Compact(("appearance.compact", "Compact chat list", "紧凑对话列表")),
                Command(
                    ("settings.page.shortcuts", "Keyboard shortcuts", "快捷键"),
                    "/help",
                ),
            ],
        }),
        Page::Endpoints => Open(&Group {
            title: (
                "settings.page.endpoints",
                "Models and endpoints",
                "模型与端点",
            ),
            rows: &[Role(RoleKind::Chat), Role(RoleKind::Host)],
        }),
        Page::Quota => Open(&Group {
            title: ("quota.page", "Usage and intensity", "额度与强度"),
            rows: &[
                Command(("quota.top", "Overview", "概览"), "/tier"),
                Command(("tui.stats", "Usage", "使用统计"), "/stats"),
                Intensity(("quota.tier.low", "Low", "低"), Tier::Low, "/tier low"),
                Intensity(
                    ("quota.tier.middle", "Middle", "中"),
                    Tier::Middle,
                    "/tier middle",
                ),
                Intensity(("quota.tier.high", "High", "高"), Tier::High, "/tier high"),
                Intensity(
                    ("quota.tier.ultra", "Ultra", "极高"),
                    Tier::Ultra,
                    "/tier ultra",
                ),
            ],
        }),
        Page::Saves => Run(("settings.page.saves", "Saves", "存档"), "/save"),
        Page::Corpus => Omit,
        Page::Plugins => Run(("settings.page.plugins", "Plugins", "模组"), "/plugins"),
        Page::Advanced => Open(&Group {
            title: ("settings.page.advanced", "Advanced", "高级"),
            rows: &[
                Command(
                    ("settings.page.storage", "Data and storage", "数据与存储"),
                    "/storage",
                ),
                Command(
                    ("storage.confirmAction", "Clear cache", "清理缓存"),
                    "/storage clear all",
                ),
            ],
        }),
        Page::Language => Open(&Group {
            title: ("settings.page.language", "Language", "语言"),
            rows: &[
                Language(
                    ("lang.corpus", "Corpus language", "语料语言"),
                    InterfaceLanguage::Corpus,
                    "/lang corpus",
                ),
                Language(
                    ("lang.english", "English", "英语"),
                    InterfaceLanguage::English,
                    "/lang en",
                ),
                Language(
                    ("lang.chinese", "简体中文", "简体中文"),
                    InterfaceLanguage::Chinese,
                    "/lang zh",
                ),
            ],
        }),
        Page::About => Run(("settings.page.about", "About", "关于"), "/about"),
    }
}

pub(super) const PASSCODE: Group = Group {
    title: ("lock.manage", "Set passcode", "设置锁定码"),
    rows: &[
        Row::Command(
            ("privacy.change", "Change password", "更改密码"),
            "/password change",
        ),
        Row::Duration((
            "lock.after",
            "Auto-lock when away for",
            "在离开状态下多久后自动锁定：",
        )),
        Row::Danger(
            ("lock.disable", "Turn off password", "禁用锁定码"),
            "/password off",
        ),
    ],
};
pub(super) const WARNING: Label = (
    "lock.warning",
    "If you forget your password you cannot recover this save.",
    "忘记密码后，这份加密存档将无法找回。",
);
pub(super) const SETTINGS: Label = ("menu.settings", "Settings", "设置");
pub(super) const DURATION: Label = ("lock.title", "Auto-lock", "自动锁定");
pub(super) const CUSTOM: Label = ("lock.custom", "Custom duration", "自定义时长");
pub(super) const THEME: Label = ("settings.page.night", "Night mode", "夜间模式");
pub(super) const PRESET: Label = ("appearance.theme", "Theme", "主题");
pub(super) const CHAT: Label = ("endpoints.role.chat", "Chat", "对话");
pub(super) const SAME: Label = ("endpoints.role.host.same", "Same as chat", "与对话相同");
pub(super) const UNSET: Label = ("endpoints.role.none", "Not set", "未设置");
pub(super) const ON: Label = ("privacy.on", "On", "开启");
pub(super) const OFF: Label = ("privacy.off", "Off", "关闭");

pub(super) const NEVER: Label = ("lock.never", "Never", "从不");
pub(super) const HOURS: Label = ("lock.hours", "{n} h", "{n} 小时");
pub(super) const MINUTES: Label = ("lock.minutes", "{n} min", "{n} 分钟");
pub(super) const RANGE_ERROR: Label = (
    "lock.range",
    "Enter 0:01 to 23:59.",
    "请输入 0:01 到 23:59 之间的时长。",
);
pub(super) const INTERVAL_ERROR: Label = (
    "lock.write",
    "Could not save. Try again.",
    "未能保存锁定时长，请重试。",
);
pub(super) const WRITE_ERROR: Label = ("tui.write", "Could not save settings.", "未能保存设置。");
pub(super) const ENDPOINTS_BUSY: Label = (
    "tui.endpoints.busy",
    "Endpoint settings are busy or have changed. Try again.",
    "端点设置正在使用或已更改，请重试。",
);

pub(super) const MODES: &[Choice] = &[Choice::System, Choice::Light, Choice::Dark];

pub(super) const fn mode(choice: Choice) -> Label {
    match choice {
        Choice::System => ("night.system", "System", "跟随系统"),
        Choice::Light => ("night.light", "Light", "浅色"),
        Choice::Dark => ("night.dark", "Dark", "深色"),
    }
}

/// The generated palette owns the preset list and order, including new names.
pub(super) fn preset(name: &str) -> Option<Label> {
    Some(match name {
        "classic" => ("chat.classic", "Classic", "经典"),
        "day" => ("chat.day", "Day", "日间"),
        "tinted" => ("chat.tinted", "Tinted", "着色"),
        "night" => ("chat.night", "Night", "夜间"),
        _ => return None,
    })
}
