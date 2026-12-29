//! All key handling is independent of terminal I/O. Only a submitted action
//! crosses into the session, so a filter, paste or completion cannot send.
use std::collections::HashMap;
use std::sync::Arc;

use api::types::{ChannelId, MessageId};
use ratatui::crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as Mod};
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use rustyline::completion::Pair;

use super::super::{complete::Completions, is_command_line, session::panel::*, show::Names};
use super::editor::{Editor, clean};
use super::theme::{Choice, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Chats,
    People,
    Actions,
    Library,
    Messages,
    Recent,
}

impl Mode {
    pub fn search(self) -> bool {
        matches!(self, Self::Library | Self::Messages)
    }
}

pub struct Menu {
    pub mode: Mode,
    pub query: Editor,
    pub rows: Vec<Row>,
    pub index: usize,
    pub submitted: bool,
}

impl Menu {
    pub fn visible(&self) -> Vec<&Row> {
        let query = self.query.text.to_lowercase();
        self.rows
            .iter()
            .filter(|r| {
                self.mode.search()
                    || query.is_empty()
                    || r.title.to_lowercase().contains(&query)
                    || r.detail.to_lowercase().contains(&query)
            })
            .collect()
    }

    fn key(&mut self, key: KeyEvent) -> Option<Action> {
        let rows = self.visible();
        match key.code {
            K::Enter if self.mode.search() && !self.submitted => {
                let query = self.query.text.trim().to_owned();
                if !query.is_empty() {
                    return Some(Action::Search {
                        query,
                        messages: self.mode == Mode::Messages,
                    });
                }
            }
            K::Enter => {
                let row = rows.get(self.index)?;
                if key.modifiers.contains(Mod::ALT)
                    && let Action::Person(id) = &row.action
                {
                    return Some(Action::Profile(id.clone()));
                }
                return Some(row.action.clone());
            }
            K::Up | K::PageUp => {
                self.index = self
                    .index
                    .saturating_sub(if key.code == K::Up { 1 } else { 6 })
            }
            K::Down | K::PageDown => {
                self.index = (self.index + if key.code == K::Down { 1 } else { 6 })
                    .min(rows.len().saturating_sub(1))
            }
            _ => {
                let old = self.query.text.clone();
                self.query.key(key);
                if self.query.text != old {
                    self.changed();
                }
            }
        }
        None
    }

    fn changed(&mut self) {
        self.index = 0;
        if self.mode.search() {
            self.rows.clear();
            self.submitted = false;
        }
    }
}

pub struct Suggestions {
    start: usize,
    pub choices: Vec<Pair>,
    pub index: usize,
}

impl Suggestions {
    fn accept(&self, edit: &mut Editor) {
        edit.text.drain(self.start..edit.pos);
        edit.pos = self.start;
        edit.insert(&clean(&self.choices[self.index].replacement));
    }
}

#[derive(Default)]
struct Draft {
    reply: Option<(MessageId, String)>,
    forward: Option<(Vec<Forward>, Editor)>,
    edit: Editor,
    history: Vec<String>,
    recall: Option<(usize, String)>,
}

impl Draft {
    fn pending(&self) -> bool {
        self.forward.is_some() || !self.edit.text.is_empty()
    }

    /// Keep the destination's original editor, cursor and reply out of the
    /// comment. Neither sending nor cancelling forwards that earlier draft.
    fn end_forward(&mut self) {
        if let Some((_, saved)) = self.forward.take() {
            self.edit = saved;
            self.recall = None;
        }
    }

    fn remember(&mut self, line: &str) {
        self.recall = None;
        if !line.trim().is_empty() && !self.history.last().is_some_and(|s| s == line) {
            if self.history.len() == 100 {
                self.history.remove(0);
            }
            self.history.push(line.to_owned());
        }
    }

    fn recall(&mut self, up: bool) {
        let (index, saved) = self
            .recall
            .take()
            .unwrap_or_else(|| (self.history.len(), self.edit.text.clone()));
        let next = if up {
            index.saturating_sub(1)
        } else {
            index + 1
        };
        if let Some(line) = self.history.get(next) {
            self.edit.set(line.clone());
            self.recall = Some((next, saved));
        } else {
            self.edit.set(saved);
        }
    }
}

pub enum Tap {
    Shortcut(KeyEvent),
    Open(Action),
    Select(usize),
    Close,
    Ignore,
}

pub struct State {
    pub corpus: String,
    pub names: Arc<Names>,
    pub panel: Panel,
    pub menu: Option<Menu>,
    pub settings: Option<super::settings::Sheet>,
    pub preferences: Preferences,
    pub protected: bool,
    pub minutes: u32,
    pub interval: Option<u32>,
    pub lock_now: bool,
    pub suggestions: Option<Suggestions>,
    pub theme: Theme,
    pub busy: bool,
    pub stream: String,
    pub result: String,
    pub targets: Vec<(Rect, Tap)>,
    pub sheet: bool,
    pub collapsed: bool,
    pub offset: usize,
    pub highlight: Option<MessageId>,
    pub limit: usize,
    pub page: usize,
    pub quit: bool,
    confirmation: Editor,
    draft: Draft,
    drafts: HashMap<Option<ChannelId>, Draft>,
    completions: Completions,
    back: Option<Menu>,
}

impl State {
    pub fn new(corpus: String, names: Arc<Names>, completions: Completions, theme: Theme) -> Self {
        Self {
            corpus,
            names,
            completions,
            theme,
            panel: Panel::default(),
            menu: None,
            settings: None,
            preferences: Preferences::default(),
            protected: false,
            minutes: 0,
            interval: None,
            lock_now: false,
            suggestions: None,
            busy: false,
            stream: String::new(),
            result: String::new(),
            targets: Vec::new(),
            sheet: false,
            collapsed: false,
            offset: 0,
            highlight: None,
            limit: 0,
            page: 1,
            quit: false,
            confirmation: Editor::default(),
            draft: Draft::default(),
            drafts: HashMap::new(),
            back: None,
        }
    }

    pub fn quote(&self) -> Option<&str> {
        self.draft
            .reply
            .as_ref()
            .map(|(_, preview)| preview.as_str())
    }

    pub fn forward(&self) -> Option<&[Forward]> {
        self.draft
            .forward
            .as_ref()
            .map(|(messages, _)| messages.as_slice())
    }

    pub fn expire_forward(&mut self) {
        self.draft.end_forward();
        self.result = self.names.api_error(&api::ApiError::NotFound);
    }

    pub fn editor(&self) -> &Editor {
        if self.panel.question.is_some() {
            &self.confirmation
        } else {
            &self.draft.edit
        }
    }

    pub fn has_draft(&self, row: &Row) -> bool {
        let Action::Open(id) = &row.action else {
            return false;
        };
        if Some(id) == self.panel.current.as_ref() {
            return self.draft.pending();
        }
        self.drafts
            .get(&Some(id.clone()))
            .is_some_and(Draft::pending)
    }

    pub fn label(&self, key: &str, en: &str, zh: &str) -> String {
        let zh_locale = self.names.word("locale", "en").starts_with("zh");
        self.names.word(key, if zh_locale { zh } else { en })
    }

    fn actions(&self) -> Vec<Row> {
        [
            ("/host", self.names.host()),
            ("/fav", self.names.text("cli.favorites.title")),
            (
                "/history",
                self.label("chatlist.search.messages", "Messages", "消息"),
            ),
            ("/sources", self.label("tui.sources", "Sources", "引用来源")),
            ("/memories", self.label("tui.memories", "Memories", "记忆")),
            (
                "/chats archived",
                self.label("chatlist.archived", "Archived chats", "已归档会话"),
            ),
            ("/save", self.label("settings.page.saves", "Saves", "存档")),
            (
                if self.panel.away {
                    "/away off"
                } else {
                    "/away on"
                },
                self.label("cli.prompt.away", "Away", "离开"),
            ),
            (
                if self.panel.library {
                    "/library off"
                } else {
                    "/library"
                },
                self.label("nav.library", "Library", "资料库"),
            ),
            (
                "/tier",
                self.label("settings.page.quota", "Quota and intensity", "额度与强度"),
            ),
            (
                "/quiet",
                self.label("settings.page.quiet", "Quiet hours", "免打扰"),
            ),
            (
                "/storage",
                self.label("settings.page.storage", "Data and storage", "数据与存储"),
            ),
            (
                "/lang",
                self.label("settings.page.language", "Language", "语言"),
            ),
            ("/stats", self.label("tui.stats", "Usage", "使用统计")),
            ("/about", self.label("settings.page.about", "About", "关于")),
            ("/help", self.label("tui.help", "All commands", "全部命令")),
        ]
        .into_iter()
        .map(|(line, title)| Row::new(title, line.into(), Action::Input(line.into())))
        .collect()
    }

    pub fn open(&mut self, mode: Mode) -> Option<Action> {
        self.suggestions = None;
        self.back = None;
        let rows = match mode {
            Mode::Chats => self.panel.chats.clone(),
            Mode::Actions => self.actions(),
            Mode::Recent => self
                .panel
                .history
                .iter()
                .rev()
                .filter(|b| !b.service)
                .map(|b| {
                    let preview = b
                        .lines
                        .iter()
                        .find(|(scene, text)| !scene && !text.is_empty())
                        .or_else(|| b.lines.first())
                        .map(|(_, text)| text.clone())
                        .unwrap_or_else(|| b.context.join(" "));
                    Row::new(
                        format!("{}  ·  {}", b.author, b.at),
                        preview,
                        Action::Keep(b.id.clone()),
                    )
                })
                .collect(),
            _ => Vec::new(),
        };
        let index = rows.iter().position(|r| matches!(&r.action, Action::Open(id) if Some(id) == self.panel.current.as_ref())).unwrap_or_default();
        self.menu = Some(Menu {
            mode,
            query: Editor::default(),
            rows,
            index,
            submitted: false,
        });
        (mode == Mode::People).then_some(Action::Roster)
    }

    fn complete(&mut self) {
        let edit = self.editor();
        let (start, choices) = self.completions.complete(&edit.text, edit.pos);
        if choices.is_empty() {
            return;
        }
        let suggestions = Suggestions {
            start,
            choices,
            index: 0,
        };
        if suggestions.choices.len() == 1 {
            suggestions.accept(&mut self.draft.edit);
        } else {
            self.suggestions = Some(suggestions);
        }
    }

    /// During a turn, edit the next message but never queue a second send.
    pub fn compose(&mut self, key: KeyEvent) {
        if key.code == K::Enter && key.modifiers.is_empty() {
            self.draft.edit.insert("\n");
        } else {
            self.draft.edit.key(key);
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.suggestions = None;
        let text = clean(&text.replace("\r\n", "\n").replace('\r', "\n"));
        if let Some(sheet) = &mut self.settings {
            sheet.paste(&text.replace('\n', " "));
        } else if let Some(menu) = &mut self.menu {
            menu.query.insert(&text.replace('\n', " "));
            menu.changed();
        } else if self.panel.question.is_none() {
            self.draft.edit.insert(&text);
        }
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Option<Action> {
        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = event.kind == MouseEventKind::ScrollUp;
                if self.settings.is_some() || self.menu.is_some() || self.suggestions.is_some() {
                    return self.key(if up { K::Up } else { K::Down }.into());
                }
                self.scroll(up, 3);
            }
            MouseEventKind::Down(MouseButton::Left)
                if self.panel.question.is_none() && self.suggestions.is_none() =>
            {
                let pos = Position::new(event.column, event.row);
                let (_, tap) = self
                    .targets
                    .iter()
                    .rev()
                    .find(|(area, _)| area.contains(pos))?;
                match tap {
                    Tap::Shortcut(key) => return self.key(*key),
                    Tap::Open(action) => return Some(action.clone()),
                    Tap::Select(i) if self.settings.is_some() => {
                        self.settings.as_mut()?.index = *i;
                        return self.key(K::Enter.into());
                    }
                    Tap::Select(i) => {
                        self.menu.as_mut()?.index = *i;
                        return self.key(K::Enter.into());
                    }
                    Tap::Close => {
                        self.menu = None;
                        self.settings = None;
                    }
                    Tap::Ignore => {}
                }
            }
            _ => {}
        }
        None
    }

    pub fn scroll(&mut self, up: bool, lines: usize) {
        self.highlight = None;
        self.offset = if up == self.sheet {
            self.offset.saturating_sub(lines)
        } else {
            self.offset.saturating_add(lines).min(self.limit)
        };
    }

    pub fn theme_label(&self) -> String {
        match self.theme.choice() {
            Choice::System => self.label("night.system", "System", "跟随系统"),
            Choice::Light => self.label("night.light", "Light", "浅色"),
            Choice::Dark => self.label("night.dark", "Dark", "深色"),
        }
    }

    pub fn shortcuts(&self) -> String {
        let keys = self.label("tui.shortcuts",
            "Ctrl B   Chats and saves     Ctrl P   People\nCtrl F   Search the library or messages (Tab to switch)\nCtrl R   Reply or save a recent message\nCtrl K   Quick actions\nCtrl T   Theme (System → Light → Dark)\nEnter    New line or run a slash command\nCtrl S   Send (also Alt Enter)    Tab   Complete\n↑ ↓      Recall drafts        PgUp / PgDn   Scroll\nEsc      Back     Ctrl C   Cancel     Ctrl D   Exit",
            "Ctrl B   会话与存档       Ctrl P   人物名册\nCtrl F   搜索资料库或聊天消息，Tab 切换范围\nCtrl R   引用回复或收藏最近的消息\nCtrl K   快捷操作\nCtrl T   主题（跟随系统 → 浅色 → 深色）\nEnter    换行或执行斜杠命令\nCtrl S   发送，也可用 Alt Enter     Tab 补全\n↑ ↓      输入历史         PgUp / PgDn 翻页\nEsc 返回     Ctrl C 取消     Ctrl D 退出");
        let mut help = format!(
            "{keys}\n/forward 1,2 host\nF4       {}",
            self.label("menu.settings", "Settings", "设置")
        );
        if self.protected {
            help.push_str(&format!(
                "\nCtrl L   {}",
                self.label("lock.now", "Lock Sermo", "锁定 Sermo")
            ));
        }
        help
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(Mod::CONTROL);
        let modal = self.panel.question.is_some();
        let picker = self.panel.picking;
        if ctrl && key.code == K::Char('d') {
            self.quit = true;
            return None;
        }
        if ctrl && key.code == K::Char('l') && self.protected {
            self.lock_now = true;
            return None;
        }
        if ctrl && key.code == K::Char('t') && self.settings.is_none() {
            self.theme.cycle();
            return None;
        }
        // A confirmation owns a separate, short-lived editor. It must never
        // submit or discard the conversation's draft, quote or recall history.
        if modal {
            match key.code {
                K::Esc | K::Char('c') if ctrl || key.code == K::Esc => {
                    return Some(Action::Input(String::new()));
                }
                K::Enter | K::Char('s') if ctrl || key.code == K::Enter => {
                    return Some(Action::Input(std::mem::take(&mut self.confirmation).text));
                }
                K::PageUp | K::PageDown => self.scroll(key.code == K::PageUp, self.page),
                _ => self.confirmation.key(key),
            }
            return None;
        }
        if self.settings.is_some() {
            return self.settings_key(key);
        }
        if !picker && (key.code == K::F(4) || (ctrl && key.code == K::Char(','))) {
            self.open_settings();
            return None;
        }
        if let Some(s) = &mut self.suggestions {
            match key.code {
                K::Down | K::Tab => {
                    s.index = (s.index + 1) % s.choices.len();
                    return None;
                }
                K::Up | K::BackTab => {
                    s.index = (s.index + s.choices.len() - 1) % s.choices.len();
                    return None;
                }
                K::Enter => {
                    s.accept(&mut self.draft.edit);
                    self.suggestions = None;
                    return None;
                }
                K::Esc => {
                    self.suggestions = None;
                    return None;
                }
                _ => self.suggestions = None,
            }
        }
        match key.code {
            K::F(2) => return self.open(Mode::Chats),
            K::Char('b') if ctrl => return self.open(Mode::Chats),
            K::F(3) if !picker => return self.open(Mode::People),
            K::Char('p') if ctrl && !picker => return self.open(Mode::People),
            K::Char('k') if ctrl && !picker => return self.open(Mode::Actions),
            K::Char('f') if ctrl && !picker => return self.open(Mode::Library),
            K::Char('r') if ctrl && self.panel.current.is_some() && self.forward().is_none() => {
                return self.open(Mode::Recent);
            }
            K::F(1) if !picker => return Some(Action::Input("/help".into())),
            _ => {}
        }
        if let Some(menu) = &mut self.menu {
            match key.code {
                K::Esc => self.menu = None,
                K::Enter | K::Char('s')
                    if menu.mode == Mode::Recent && (key.code == K::Enter || ctrl) =>
                {
                    let rows = menu.visible();
                    let row = rows.get(menu.index)?;
                    let Action::Keep(id) = &row.action else {
                        return None;
                    };
                    if key.code == K::Enter && key.modifiers.contains(Mod::ALT) {
                        return self.panel.history.iter().find(|b| b.id == *id)?.original();
                    }
                    if key.code == K::Char('s') {
                        return (!self.panel.favorites).then(|| row.action.clone());
                    }
                    if !self.panel.library || self.panel.favorites {
                        self.draft.reply =
                            Some((id.clone(), format!("{}  ·  {}", row.title, row.detail)));
                        self.menu = None;
                        self.result.clear();
                        self.offset = 0;
                    }
                }
                K::Tab | K::BackTab if !picker => {
                    if menu.mode.search() {
                        menu.mode = if menu.mode == Mode::Library {
                            Mode::Messages
                        } else {
                            Mode::Library
                        };
                        menu.changed();
                    } else {
                        let mode = if menu.mode == Mode::Chats {
                            Mode::People
                        } else {
                            Mode::Chats
                        };
                        return self.open(mode);
                    }
                }
                K::Char('c') if ctrl => self.menu = None,
                _ => return menu.key(key),
            }
            return None;
        }
        // A library query is local. Favorites still accept multiline notes,
        // and slash commands retain their normal grammar.
        let lookup = self.panel.library
            && !self.panel.favorites
            && !picker
            && !self.editor().text.trim_start().starts_with('/');
        let submit = ctrl && key.code == K::Char('s')
            || key.code == K::Enter
                && (lookup
                    || picker
                    || key.modifiers.intersects(Mod::ALT | Mod::CONTROL)
                    || is_command_line(&self.editor().text)
                        && (self.forward().is_none() || !self.editor().text.starts_with("//")));
        if submit {
            if let Some(message) = self.forward() {
                let comment = self.editor().text.trim();
                if !comment.starts_with('/') || comment.starts_with("//") {
                    // Keep both parts until the session acknowledges each write.
                    let comment = comment.strip_prefix('/').unwrap_or(comment);
                    return Some(Action::Forward(message.to_vec(), comment.to_owned()));
                }
            }
            let line = std::mem::take(&mut self.draft.edit).text;
            if !picker {
                self.draft.remember(&line);
            }
            if lookup {
                let query = line.split_whitespace().collect::<Vec<_>>().join(" ");
                self.open(Mode::Library);
                self.menu.as_mut()?.query.set(query.clone());
                return (!query.is_empty()).then_some(Action::Search {
                    query,
                    messages: false,
                });
            }
            if !picker
                && !line.trim().is_empty()
                && !line.trim_start().starts_with('/')
                && let Some((id, _)) = self.draft.reply.take()
            {
                return Some(Action::Reply(id, line));
            }
            return Some(Action::Input(line));
        }
        match key.code {
            K::Esc => {
                if self.forward().is_some() && self.back.is_none() {
                    self.draft.end_forward();
                } else if self.result.is_empty() {
                    self.draft.reply = None;
                }
                self.highlight = None;
                self.menu = self.back.take();
                if !picker {
                    self.result.clear();
                }
                self.offset = 0;
            }
            K::Char('c') if ctrl => {
                self.draft.edit = Editor::default();
                self.draft.recall = None;
            }
            K::PageUp | K::PageDown => self.scroll(key.code == K::PageUp, self.page),
            K::Tab if !picker => self.complete(),
            K::Up | K::Down if !picker => self.draft.recall(key.code == K::Up),
            K::Enter => self.draft.edit.insert("\n"),
            K::Char('j') if ctrl && !modal && !picker => self.draft.edit.insert("\n"),
            _ => self.draft.edit.key(key),
        }
        None
    }

    pub fn finish(
        &mut self,
        panel: Panel,
        mut outcome: Outcome,
        text: String,
        prefill: Option<String>,
    ) {
        self.busy = false;
        self.highlight = None;
        self.stream.clear();
        if self.panel.epoch != panel.epoch || self.panel.picking != panel.picking {
            self.settings = None;
            self.preferences = Preferences::default();
            self.drafts.clear();
            self.draft = Draft::default();
            self.menu = None;
            self.back = None;
        } else if panel.current != self.panel.current {
            let next = self.drafts.remove(&panel.current).unwrap_or_default();
            self.drafts.insert(
                self.panel.current.take(),
                std::mem::replace(&mut self.draft, next),
            );
        }
        self.confirmation = Editor::default();
        if panel.library && !panel.favorites {
            self.draft.end_forward();
        }
        if self.draft.reply.as_ref().is_some_and(|(id, _)| {
            panel.library && !panel.favorites || !panel.history.iter().any(|m| m.id == *id)
        }) {
            self.draft.reply = None;
        }
        self.panel = panel;
        if let Some(line) = prefill {
            self.draft.edit.set(clean(&line));
        }
        if let Some(menu) = &mut self.menu
            && let Outcome::List(rows) = &mut outcome
        {
            menu.rows = std::mem::take(rows);
            menu.index = 0;
            menu.submitted = true;
            if !menu.rows.is_empty() || text.is_empty() {
                return;
            }
        }
        self.back = self.menu.take().filter(|m| {
            (m.mode.search() || m.mode == Mode::People && matches!(outcome, Outcome::Profile))
                && !text.is_empty()
        });
        let result = || clean(text.trim_end());
        self.result = match outcome {
            Outcome::Assigned(result) => {
                self.saved_role(result);
                String::new()
            }
            Outcome::Preview(message) => {
                if self.forward().is_some() {
                    self.label(
                        "tui.forward.pending",
                        "Cancel the current forward first (Esc)",
                        "请先按 Esc 取消当前转发",
                    )
                } else {
                    self.draft.forward = Some((message, std::mem::take(&mut self.draft.edit)));
                    self.draft.recall = None;
                    result()
                }
            }
            Outcome::ForwardProgress(sent) => {
                self.draft.edit = Editor::default();
                if let Some((messages, _)) = &mut self.draft.forward {
                    messages.drain(..sent);
                    if messages.is_empty() {
                        self.draft.end_forward();
                    }
                }
                result()
            }
            Outcome::ForwardUnavailable => {
                self.draft.end_forward();
                result()
            }
            Outcome::Locate(id) if self.panel.history.iter().any(|m| m.id == id) => {
                self.highlight = Some(id);
                String::new()
            }
            _ => result(),
        };
        self.offset = 0;
    }
}
