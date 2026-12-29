//! The settings stack owns navigation and transient edits. Only typed
//! effects or existing session commands may leave it. Never edit the draft.
use super::{
    editor::Editor,
    state::State,
    theme::{Choice, PRESETS},
};
use crate::chat::session::panel::{Action, Field};
use api::interface::{CUSTOM_MINUTES, INTERVALS, Page, SETTINGS, parse_duration};
use api::{
    endpoints::Role,
    error::{ApiError, ApiResult},
    types::Tier,
    views::{InterfaceLanguage, RoleKind, RolesView},
};
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as Mod};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Route {
    Root,
    Page(Page),
    Passcode,
    Duration,
    Theme,
    Presets,
    Models(RoleKind),
}

#[derive(Clone, Copy)]
enum Intent {
    Go(Route),
    Run(&'static str),
    Edit(Field),
    Theme(Choice),
    Preset(usize),
    Assign(RoleKind, Option<usize>),
    Compact,
    Interval(u32),
    Custom,
}

pub struct Item {
    pub title: String,
    pub detail: String,
    pub selected: Option<bool>,
    pub danger: bool,
    keywords: String,
    intent: Intent,
}
impl Item {
    fn new(title: String, intent: Intent) -> Self {
        Self {
            title,
            detail: String::new(),
            selected: None,
            danger: false,
            keywords: String::new(),
            intent,
        }
    }
    fn value(mut self, text: String) -> Self {
        self.detail = text;
        self
    }
    fn choice(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }
    fn command(title: String, line: &'static str) -> Self {
        Self::new(title, Intent::Run(line))
    }
}

pub struct Sheet {
    route: Route,
    stack: Vec<(Route, usize, Editor)>,
    pub heading: String,
    short_time: String,
    rows: Vec<Item>,
    pub index: usize,
    pub query: Editor,
    pub note: String,
    pub error: String,
    pub field: Option<(Field, Editor)>,
    pub time: Option<Editor>,
    pub replace_time: bool,
}

impl Sheet {
    pub fn heading_for<'a>(&'a self, item: &'a Item, width: usize) -> &'a str {
        use unicode_width::UnicodeWidthStr;
        if let Intent::Go(Route::Duration) = item.intent
            && item.title.width() > width
        {
            return &self.short_time;
        }
        &item.title
    }

    pub fn visible(&self) -> Vec<&Item> {
        let query = self.query.text.trim().to_lowercase();
        self.rows
            .iter()
            .filter(|r| {
                query.is_empty()
                    || r.title.to_lowercase().contains(&query)
                    || r.detail.to_lowercase().contains(&query)
                    || r.keywords.contains(&query)
            })
            .collect()
    }

    pub fn searchable(&self) -> bool {
        self.route == Route::Root
    }

    pub fn paste(&mut self, text: &str) {
        if let Some((_, edit)) = &mut self.field {
            edit.insert(text);
        } else if let Some(time) = &mut self.time {
            if text.len() <= 5 && text.bytes().all(|c| c.is_ascii_digit() || c == b':') {
                self.replace_time = false;
                time.set(text.to_owned());
                self.error.clear();
            }
        } else if self.searchable() {
            self.query.insert(text);
            self.index = 0;
        }
    }

    fn build(a: &State, route: Route) -> Self {
        use Intent::*;
        use Page::*;
        let label = |key, en, zh| a.label(key, en, zh);
        let name = |page| match page {
            Account => label("settings.page.account", "My account", "我的账号"),
            Quiet => label("settings.page.quiet", "Notifications", "通知"),
            Privacy => label(
                "settings.page.privacy",
                "Privacy and security",
                "隐私与安全",
            ),
            Chats => label("settings.page.chats", "Chat settings", "聊天设置"),
            Quota => label("quota.page", "Usage and intensity", "额度与强度"),
            Saves => label("settings.page.saves", "Saves", "存档"),
            Plugins => label("settings.page.plugins", "Plugins", "模组"),
            Advanced => label("settings.page.advanced", "Advanced", "高级"),
            Language => label("settings.page.language", "Language", "语言"),
            About => label("settings.page.about", "About", "关于"),
            Endpoints => label(
                "settings.page.endpoints",
                "Models and endpoints",
                "模型与端点",
            ),
            Corpus => label("corpus.switch", "Switch folio", "切换语料库"),
        };
        let preset_label = |name: &str| match name {
            "classic" => label("chat.classic", "Classic", "经典"),
            "day" => label("chat.day", "Day", "日间"),
            "tinted" => label("chat.tinted", "Tinted", "着色"),
            "night" => label("chat.night", "Night", "夜间"),
            _ => a.names.word(&format!("chat.{name}"), name),
        };
        let same = || label("endpoints.role.host.same", "Same as chat", "与对话相同");
        let title = |route| match route {
            Route::Root => label("menu.settings", "Settings", "设置"),
            Route::Passcode => label("lock.manage", "Set passcode", "设置锁定码"),
            Route::Duration => label("lock.title", "Auto-lock", "自动锁定"),
            Route::Presets => label("appearance.theme", "Theme", "主题"),
            Route::Theme => label("settings.page.night", "Night mode", "夜间模式"),
            Route::Page(p) => name(p),
            Route::Models(RoleKind::Chat) => label("endpoints.role.chat", "Chat", "对话"),
            Route::Models(RoleKind::Host) => a.names.host(),
        };
        let link = |route| Item::new(title(route), Go(route));
        let cmd = Item::command;
        let enabled = |on| {
            if on {
                label("privacy.on", "On", "开启")
            } else {
                label("privacy.off", "Off", "关闭")
            }
        };
        let mut note = String::new();
        let prefs = &a.preferences;
        let account = prefs.account.as_ref();
        let quiet = account.and_then(|s| s.quiet_hours.as_ref());
        let hours = quiet.map(|q| format!("{}-{}", q.from, q.to));
        let choice = |key, en, zh, line, tier| {
            let label = label(key, en, zh);
            cmd(label, line).choice(prefs.tier == Some(tier))
        };
        let rows = match route {
            Route::Root => SETTINGS
                .iter()
                .copied()
                .flatten()
                .filter_map(|&page| {
                    let mut item = match page {
                        Corpus => return None,
                        Endpoints if prefs.models.is_empty() => return None,
                        Account => link(Route::Page(page)).value(a.panel.user.clone()),
                        Privacy => {
                            let mut row = link(Route::Page(page));
                            row.keywords =
                                label("privacy.password", "Password", "密码").to_lowercase();
                            if a.protected {
                                row.keywords.push_str(
                                    &format!(
                                        " {} {}",
                                        title(Route::Passcode),
                                        title(Route::Duration)
                                    )
                                    .to_lowercase(),
                                );
                            }
                            row
                        }
                        Saves => cmd(name(page), "/save").value(a.panel.save.clone()),
                        Plugins => cmd(name(page), "/plugins"),
                        About => cmd(name(page), "/about"),
                        _ => link(Route::Page(page)),
                    };
                    if let Go(route) = item.intent {
                        let children = Sheet::build(a, route);
                        for row in children.rows {
                            item.keywords.push(' ');
                            item.keywords.push_str(&row.title.to_lowercase());
                            if row.selected == Some(true) {
                                item.detail = row.title;
                            }
                        }
                    }
                    Some(item)
                })
                .collect(),
            Route::Page(Account) => vec![
                Item::new(label("profile.name", "Name", "姓名"), Edit(Field::Name))
                    .value(a.panel.user.clone()),
                Item::new(label("profile.bio", "Bio", "个人简介"), Edit(Field::Bio))
                    .value(account.and_then(|s| s.bio.clone()).unwrap_or_default()),
                Item::new(
                    label("profile.birthday", "Birthday", "生日"),
                    Edit(Field::Birthday),
                )
                .value(
                    account
                        .and_then(|s| s.birthday.as_ref())
                        .map(|d| format!("{:02}-{:02}", d.month, d.day))
                        .unwrap_or_default(),
                ),
            ],
            Route::Page(Quiet) => {
                let mut rows = vec![
                    cmd(
                        label("quiet.dnd", "Do not disturb", "免打扰"),
                        if quiet.is_some() {
                            "/quiet off"
                        } else {
                            "/quiet on"
                        },
                    )
                    .value(enabled(quiet.is_some())),
                ];
                if let Some(range) = hours {
                    rows.push(
                        Item::new(
                            label("tui.hours", "Quiet hours", "免打扰时间"),
                            Edit(Field::Quiet),
                        )
                        .value(range),
                    );
                }
                rows
            }
            Route::Page(Privacy) => {
                let (state, intent) = if a.protected {
                    (label("privacy.on", "On", "开启"), Go(Route::Passcode))
                } else {
                    (label("privacy.off", "Off", "关闭"), Run("/password on"))
                };
                vec![Item::new(label("privacy.password", "Password", "密码"), intent).value(state)]
            }
            Route::Passcode => {
                note = label(
                    "lock.warning",
                    "If you forget your password you cannot recover this save.",
                    "忘记密码后，这份加密存档将无法找回。",
                );
                let mut off = cmd(
                    label("lock.disable", "Turn off password", "禁用锁定码"),
                    "/password off",
                );
                off.danger = true;
                vec![
                    cmd(
                        label("privacy.change", "Change password", "更改密码"),
                        "/password change",
                    ),
                    Item::new(
                        label(
                            "lock.after",
                            "Auto-lock when away for",
                            "在离开状态下多久后自动锁定：",
                        ),
                        Go(Route::Duration),
                    )
                    .value(a.duration(a.minutes)),
                    off,
                ]
            }
            Route::Duration => {
                let custom = a.minutes != 0 && !INTERVALS.contains(&a.minutes);
                let mut rows: Vec<_> = INTERVALS
                    .iter()
                    .map(|&n| Item::new(a.duration(n), Interval(n)).choice(a.minutes == n))
                    .collect();
                rows.push(
                    Item::new(
                        label("lock.custom", "Custom duration", "自定义时长"),
                        Custom,
                    )
                    .value(clock(if custom { a.minutes } else { CUSTOM_MINUTES }))
                    .choice(custom),
                );
                rows.push(Item::new(a.duration(0), Interval(0)).choice(a.minutes == 0));
                rows
            }
            Route::Page(Chats) => {
                let mut rows = vec![
                    Item::new(
                        label("appearance.compact", "Compact chat list", "紧凑对话列表"),
                        Compact,
                    )
                    .value(enabled(a.theme.compact)),
                    cmd(
                        label("settings.page.shortcuts", "Keyboard shortcuts", "快捷键"),
                        "/help",
                    ),
                ];
                if a.theme.color {
                    rows.insert(0, link(Route::Theme).value(a.theme_label()));
                    rows.insert(
                        1,
                        link(Route::Presets).value(preset_label(a.theme.tones().name)),
                    );
                }
                rows
            }
            Route::Presets => PRESETS
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    Item::new(preset_label(p.name), Preset(i))
                        .choice(a.theme.tones().name == p.name)
                })
                .collect(),
            Route::Theme => [
                (Choice::System, label("night.system", "System", "跟随系统")),
                (Choice::Light, label("night.light", "Light", "浅色")),
                (Choice::Dark, label("night.dark", "Dark", "深色")),
            ]
            .into_iter()
            .map(|(mode, title)| Item::new(title, Theme(mode)).choice(a.theme.choice() == mode))
            .collect(),
            Route::Page(Quota) => vec![
                cmd(label("quota.top", "Overview", "概览"), "/tier"),
                cmd(label("tui.stats", "Usage", "使用统计"), "/stats"),
                choice("quota.tier.low", "Low", "低", "/tier low", Tier::Low),
                choice(
                    "quota.tier.middle",
                    "Middle",
                    "中",
                    "/tier middle",
                    Tier::Middle,
                ),
                choice("quota.tier.high", "High", "高", "/tier high", Tier::High),
                choice(
                    "quota.tier.ultra",
                    "Ultra",
                    "极高",
                    "/tier ultra",
                    Tier::Ultra,
                ),
            ],
            Route::Page(Advanced) => vec![
                cmd(
                    label("settings.page.storage", "Data and storage", "数据与存储"),
                    "/storage",
                ),
                cmd(
                    label("storage.confirmAction", "Clear cache", "清理缓存"),
                    "/storage clear all",
                ),
            ],
            Route::Page(Language) => vec![
                cmd(
                    label("lang.corpus", "Corpus language", "语料语言"),
                    "/lang corpus",
                )
                .choice(prefs.language == Some(InterfaceLanguage::Corpus)),
                cmd(label("lang.english", "English", "英语"), "/lang en")
                    .choice(prefs.language == Some(InterfaceLanguage::English)),
            ],
            Route::Page(Endpoints) => {
                let mut rows = Vec::new();
                for kind in [RoleKind::Chat, RoleKind::Host] {
                    if kind == RoleKind::Host && prefs.roles.is_none() {
                        continue;
                    }
                    let value = match a.role(kind) {
                        Some(role) => format!("{} · {}", role.profile, role.model),
                        None if kind == RoleKind::Host => same(),
                        None => label("endpoints.role.none", "Not set", "未设置"),
                    };
                    rows.push(link(Route::Models(kind)).value(value));
                }
                rows
            }
            Route::Models(kind) => {
                let active = a.role(kind);
                let mut rows = Vec::new();
                if kind == RoleKind::Host {
                    rows.push(Item::new(same(), Assign(kind, None)).choice(active.is_none()));
                }
                for (i, (profile, model)) in prefs.models.iter().enumerate() {
                    let current =
                        active.is_some_and(|r| r.profile == *profile && r.model == *model);
                    rows.push(
                        Item::new(model.clone(), Assign(kind, Some(i)))
                            .value(profile.clone())
                            .choice(current),
                    );
                }
                rows
            }
            Route::Page(Corpus | Saves | Plugins | About) => {
                unreachable!("not a nested page")
            }
        };
        let index = rows
            .iter()
            .position(|r| r.selected == Some(true))
            .unwrap_or_default();
        Self {
            route,
            stack: Vec::new(),
            heading: title(route),
            short_time: title(Route::Duration),
            rows,
            index,
            query: Editor::default(),
            note,
            error: String::new(),
            field: None,
            time: None,
            replace_time: false,
        }
    }

    fn back(mut self, a: &State) -> Option<Self> {
        if self.field.take().is_some() || self.time.take().is_some() {
            self.replace_time = false;
            self.error.clear();
            return Some(self);
        }
        let (parent, index, query) = self.stack.pop()?;
        let mut prev = Self::build(a, parent);
        prev.index = index;
        prev.query = query;
        prev.stack = self.stack;
        Some(prev)
    }
}

fn clock(n: u32) -> String {
    format!("{}:{:02}", n / 60, n % 60)
}

impl State {
    fn duration(&self, n: u32) -> String {
        if n == 0 {
            return self.label("lock.never", "Never", "从不");
        }
        if n >= 60 && !n.is_multiple_of(60) {
            return clock(n);
        }
        let hours = n >= 60;
        let template = if hours {
            self.label("lock.hours", "{n} h", "{n} 小时")
        } else {
            self.label("lock.minutes", "{n} min", "{n} 分钟")
        };
        template.replace("{n}", &if hours { n / 60 } else { n }.to_string())
    }

    pub fn open_settings(&mut self) {
        self.suggestions = None;
        self.menu = None;
        self.settings = Some(Sheet::build(self, Route::Root));
    }

    fn role(&self, kind: RoleKind) -> Option<&Role> {
        let roles = self.preferences.roles.as_ref()?;
        match kind {
            RoleKind::Chat => Some(&roles.chat),
            RoleKind::Host => roles.host.as_ref(),
        }
    }

    pub fn saved_role(&mut self, result: ApiResult<(RoleKind, Option<Role>)>) {
        let Some(mut sheet) = self.settings.take() else {
            return;
        };
        match result {
            Ok((kind, role)) => {
                let roles = &mut self.preferences.roles;
                match (kind, role) {
                    (RoleKind::Chat, Some(chat)) => {
                        let host = roles.take().and_then(|r| r.host);
                        *roles = Some(RolesView { chat, host });
                    }
                    (RoleKind::Host, host) => {
                        if let Some(r) = roles {
                            r.host = host;
                        }
                    }
                    _ => unreachable!("a chat model is required"),
                }
                self.settings = sheet.back(self);
            }
            Err(error) => {
                sheet.error = match error {
                    ApiError::Busy => self.label(
                        "tui.endpoints.busy",
                        "Endpoint settings are busy or have changed. Try again.",
                        "端点设置正在使用或已更改，请重试。",
                    ),
                    other => self.names.api_error(&other),
                };
                self.settings = Some(sheet);
            }
        }
    }

    pub fn saved_interval(&mut self, minutes: u32, saved: bool) {
        if let Some(mut sheet) = self.settings.take() {
            if saved {
                self.minutes = minutes;
                sheet.time = None;
                self.settings = sheet.back(self);
            } else {
                sheet.error = self.label(
                    "lock.write",
                    "Could not save. Try again.",
                    "未能保存锁定时长，请重试。",
                );
                self.settings = Some(sheet);
            }
        }
    }

    pub fn settings_key(&mut self, key: KeyEvent) -> Option<Action> {
        let mut sheet = self.settings.take()?;
        let ctrl = key.modifiers.contains(Mod::CONTROL);
        if key.code == K::Esc || (ctrl && key.code == K::Char('c')) {
            self.settings = sheet.back(self);
            return None;
        }
        if let Some((field, edit)) = &mut sheet.field {
            if key.code == K::Enter {
                let value = edit.text.trim().to_owned();
                if !value.is_empty() || matches!(*field, Field::Bio | Field::Birthday) {
                    return Some(Action::Edit(*field, value));
                }
            } else {
                edit.key(key);
            }
        } else if let Some(time) = &mut sheet.time {
            if key.code == K::Enter {
                self.interval = parse_duration(&time.text);
                if self.interval.is_none() {
                    sheet.replace_time = true;
                    sheet.error = self.label(
                        "lock.range",
                        "Enter 0:01 to 23:59.",
                        "请输入 0:01 到 23:59 之间的时长。",
                    );
                }
            } else {
                if let K::Char(c) = key.code
                    && !ctrl
                {
                    if !(c.is_ascii_digit() || c == ':')
                        || (!sheet.replace_time && time.text.len() >= 5)
                    {
                        self.settings = Some(sheet);
                        return None;
                    }
                    if sheet.replace_time {
                        *time = Editor::default();
                    }
                }
                sheet.replace_time = false;
                time.key(key);
                sheet.error.clear();
            }
        } else {
            let visible = sheet.visible();
            match key.code {
                K::Up | K::BackTab => sheet.index = sheet.index.saturating_sub(1),
                K::Down | K::Tab => {
                    sheet.index = (sheet.index + 1).min(visible.len().saturating_sub(1))
                }
                K::Enter if !visible.is_empty() => {
                    let row = visible[sheet.index];
                    match row.intent {
                        Intent::Run(cmd) => return Some(Action::Input(cmd.into())),
                        Intent::Assign(kind, index) => {
                            if row.selected == Some(true) {
                                self.settings = sheet.back(self);
                                return None;
                            }
                            let role = index.map(|i| {
                                let (profile, model) = self.preferences.models[i].clone();
                                Role {
                                    profile,
                                    model,
                                    reasoning: self.role(kind).and_then(|r| r.reasoning.clone()),
                                }
                            });
                            self.settings = Some(sheet);
                            return Some(Action::Assign(kind, role));
                        }
                        Intent::Edit(field) => {
                            let mut edit = Editor::default();
                            edit.set(row.detail.clone());
                            sheet.field = Some((field, edit));
                        }
                        Intent::Go(route) => {
                            let mut next = Sheet::build(self, route);
                            next.stack = sheet.stack;
                            next.stack.push((sheet.route, sheet.index, sheet.query));
                            sheet = next;
                        }
                        Intent::Interval(n) => self.interval = Some(n),
                        Intent::Custom => {
                            let mut edit = Editor::default();
                            edit.set(row.detail.clone());
                            sheet.time = Some(edit);
                            sheet.replace_time = true;
                        }
                        Intent::Compact | Intent::Preset(_) => {
                            let saved = if let Intent::Preset(i) = row.intent {
                                if self.theme.choose_preset(PRESETS[i]) {
                                    self.settings = sheet.back(self);
                                    return None;
                                }
                                false
                            } else {
                                self.theme.toggle_compact()
                            };
                            if saved {
                                sheet.rows = Sheet::build(self, sheet.route).rows;
                                sheet.error.clear();
                            } else {
                                sheet.error = self.label(
                                    "tui.write",
                                    "Could not save settings.",
                                    "未能保存设置。",
                                );
                            }
                        }
                        Intent::Theme(choice) => {
                            self.theme.set(choice);
                            self.settings = sheet.back(self);
                            return None;
                        }
                    }
                }
                K::Backspace if sheet.query.text.is_empty() => {
                    self.settings = sheet.back(self);
                    return None;
                }
                _ if sheet.searchable() => {
                    sheet.query.key(key);
                    sheet.index = 0;
                }
                _ => {}
            }
        }
        self.settings = Some(sheet);
        None
    }
}
