//! The settings stack owns navigation and transient edits. Only typed
//! effects or existing session commands may leave it. Never edit the draft.
mod catalog;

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
    views::{RoleKind, RolesView},
};
use catalog::{Destination, Group, Label, Row};
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as Mod};

#[derive(Clone, Copy)]
enum Route {
    Root,
    Group(&'static Group),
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

impl State {
    fn text(&self, (key, en, zh): Label) -> String {
        self.label(key, en, zh)
    }

    pub fn theme_label(&self) -> String {
        self.text(catalog::mode(self.theme.choice()))
    }

    fn preset_label(&self, name: &str) -> String {
        catalog::preset(name).map_or_else(
            || self.names.word(&format!("chat.{name}"), name),
            |label| self.text(label),
        )
    }

    fn title(&self, route: Route) -> String {
        self.text(match route {
            Route::Root => catalog::SETTINGS,
            Route::Group(group) => group.title,
            Route::Passcode => catalog::PASSCODE.title,
            Route::Duration => catalog::DURATION,
            Route::Theme => catalog::THEME,
            Route::Presets => catalog::PRESET,
            Route::Models(RoleKind::Chat) => catalog::CHAT,
            Route::Models(RoleKind::Host) => return self.names.host(),
        })
    }

    fn bind(&self, row: Row) -> Option<Item> {
        let prefs = &self.preferences;
        let account = prefs.account.as_ref();
        let quiet = account.and_then(|s| s.quiet_hours.as_ref());
        let enabled = |on| self.text(if on { catalog::ON } else { catalog::OFF });
        let link = |route| Item::new(self.title(route), Intent::Go(route));
        let command = |label, cmd| Item::command(self.text(label), cmd);
        Some(match row {
            Row::Command(label, line) => command(label, line),
            Row::Danger(label, line) => Item {
                danger: true,
                ..command(label, line)
            },
            Row::Edit(label, field) => {
                let value = match field {
                    Field::Name => self.panel.user.clone(),
                    Field::Bio => account.and_then(|s| s.bio.clone()).unwrap_or_default(),
                    Field::Birthday => account
                        .and_then(|s| s.birthday.as_ref())
                        .map(|d| format!("{:02}-{:02}", d.month, d.day))
                        .unwrap_or_default(),
                    Field::Quiet => {
                        let q = quiet?;
                        format!("{}-{}", q.from, q.to)
                    }
                };
                Item::new(self.text(label), Intent::Edit(field)).value(value)
            }
            Row::QuietSwitch(label, on, off) => {
                command(label, if quiet.is_some() { off } else { on })
                    .value(enabled(quiet.is_some()))
            }
            Row::Password(label, enable) => {
                let intent = if self.protected {
                    Intent::Go(Route::Passcode)
                } else {
                    Intent::Run(enable)
                };
                Item::new(self.text(label), intent).value(enabled(self.protected))
            }
            Row::Duration(label) => Item::new(self.text(label), Intent::Go(Route::Duration))
                .value(self.duration(self.minutes)),
            Row::NightMode | Row::Presets if !self.theme.color => return None,
            Row::NightMode => link(Route::Theme).value(self.theme_label()),
            Row::Presets => link(Route::Presets).value(self.preset_label(self.theme.tones().name)),
            Row::Compact(label) => {
                Item::new(self.text(label), Intent::Compact).value(enabled(self.theme.compact))
            }
            Row::Role(kind) => {
                if kind == RoleKind::Host && prefs.roles.is_none() {
                    return None;
                }
                link(Route::Models(kind)).value(match self.role(kind) {
                    Some(role) => format!("{} · {}", role.profile, role.model),
                    None if kind == RoleKind::Host => self.text(catalog::SAME),
                    None => self.text(catalog::UNSET),
                })
            }
            Row::Intensity(label, tier, line) => {
                command(label, line).choice(prefs.tier == Some(tier))
            }
            Row::Language(label, language, line) => {
                command(label, line).choice(prefs.language == Some(language))
            }
        })
    }

    fn page_item(&self, page: Page) -> Option<Item> {
        let mut item = match catalog::destination(page) {
            Destination::Omit => return None,
            Destination::Run(title, line) => Item::command(self.text(title), line),
            Destination::Open(group) => {
                if page == Page::Endpoints && self.preferences.models.is_empty() {
                    return None;
                }
                let mut item = Item::new(self.text(group.title), Intent::Go(Route::Group(group)));
                // Index exactly the available rows, without building nested sheets.
                for row in group.rows.iter().filter_map(|&r| self.bind(r)) {
                    item.keywords.push(' ');
                    item.keywords.push_str(&row.title.to_lowercase());
                    if row.selected == Some(true) {
                        item.detail = row.title;
                    }
                }
                item
            }
        };
        match page {
            Page::Account => item.detail.clone_from(&self.panel.user),
            Page::Saves => item.detail.clone_from(&self.panel.save),
            Page::Privacy if self.protected => {
                for route in [Route::Passcode, Route::Duration] {
                    item.keywords.push(' ');
                    item.keywords.push_str(&self.title(route).to_lowercase());
                }
            }
            _ => {}
        }
        Some(item)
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
        matches!(self.route, Route::Root)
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
        let group_rows = |group: &Group| group.rows.iter().filter_map(|&row| a.bind(row)).collect();
        let mut note = String::new();
        let rows = match route {
            Route::Root => SETTINGS
                .iter()
                .copied()
                .flatten()
                .filter_map(|&page| a.page_item(page))
                .collect(),
            Route::Group(group) => group_rows(group),
            Route::Passcode => {
                note = a.text(catalog::WARNING);
                group_rows(&catalog::PASSCODE)
            }
            Route::Duration => {
                let custom = a.minutes != 0 && !INTERVALS.contains(&a.minutes);
                let mut rows: Vec<_> = INTERVALS
                    .iter()
                    .map(|&n| Item::new(a.duration(n), Interval(n)).choice(a.minutes == n))
                    .collect();
                rows.push(
                    Item::new(a.text(catalog::CUSTOM), Custom)
                        .value(clock(if custom { a.minutes } else { CUSTOM_MINUTES }))
                        .choice(custom),
                );
                rows.push(Item::new(a.duration(0), Interval(0)).choice(a.minutes == 0));
                rows
            }
            Route::Presets => PRESETS
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    Item::new(a.preset_label(p.name), Preset(i))
                        .choice(a.theme.tones().name == p.name)
                })
                .collect(),
            Route::Theme => catalog::MODES
                .iter()
                .map(|&mode| {
                    Item::new(a.text(catalog::mode(mode)), Theme(mode))
                        .choice(a.theme.choice() == mode)
                })
                .collect(),
            Route::Models(kind) => {
                let active = a.role(kind);
                let mut rows = Vec::new();
                if kind == RoleKind::Host {
                    rows.push(
                        Item::new(a.text(catalog::SAME), Assign(kind, None))
                            .choice(active.is_none()),
                    );
                }
                for (i, (profile, model)) in a.preferences.models.iter().enumerate() {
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
        };
        let index = rows
            .iter()
            .position(|r| r.selected == Some(true))
            .unwrap_or_default();
        Self {
            route,
            stack: Vec::new(),
            heading: a.title(route),
            short_time: a.title(Route::Duration),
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
            return self.text(catalog::NEVER);
        }
        if n >= 60 && !n.is_multiple_of(60) {
            return clock(n);
        }
        let hours = n >= 60;
        let template = if hours {
            self.text(catalog::HOURS)
        } else {
            self.text(catalog::MINUTES)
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
                    ApiError::Busy => self.text(catalog::ENDPOINTS_BUSY),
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
                sheet.error = self.text(catalog::INTERVAL_ERROR);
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
                    sheet.error = self.text(catalog::RANGE_ERROR);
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
                                sheet.error = self.text(catalog::WRITE_ERROR);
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
