//! Read model for the full-screen client. Only the session owns the current
//! channel, pending confirmations and command numbering.
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Start(Option<String>),
    Edit(Field, String),
    Input(String),
    Open(ChannelId),
    /// Keep the matching text, even for hits outside the last history page.
    Match(ChannelId, MessageId, String),
    Person(PersonId),
    Profile(PersonId),
    Roster,
    Search {
        query: String,
        messages: bool,
    },
    Read(usize),
    Reply(MessageId, String),
    Keep(MessageId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    Name,
    Bio,
    Birthday,
    Quiet,
}

/// Read only on opening settings, never on a keystroke or a chat refresh.
#[derive(Default)]
pub struct Preferences {
    pub account: Option<Settings>,
    pub language: Option<InterfaceLanguage>,
    pub tier: Option<Tier>,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub title: String,
    pub detail: String,
    pub unread: u32,
    pub action: Action,
}

impl Row {
    pub fn new(title: String, detail: String, action: Action) -> Self {
        Self {
            title,
            detail,
            action,
            unread: 0,
        }
    }
}

/// Drop the potentially large attachment data once its placeholder is known.
pub struct Bubble {
    pub id: MessageId,
    pub own: bool,
    pub service: bool,
    pub author: String,
    pub at: String,
    pub context: Vec<String>,
    pub lines: Vec<(bool, String)>,
    pub sources: Option<String>,
}

#[derive(Default)]
pub struct Panel {
    pub epoch: u64,
    pub save: String,
    pub user: String,
    pub library: bool,
    pub away: bool,
    pub picking: bool,
    pub question: Option<String>,
    pub current: Option<ChannelId>,
    pub title: String,
    pub favorites: bool,
    pub chats: Vec<Row>,
    pub history: Vec<Bubble>,
}

pub enum Outcome {
    Quit,
    Done,
    List(Vec<Row>),
    Profile,
    Locate(MessageId),
}

impl Session {
    pub(in crate::chat) fn screen_guard(&self) -> application::screen::ScreenGuard {
        application::screen::ScreenGuard::load(self.engine.home().root())
    }

    pub(in crate::chat) fn bind_screen(
        &self,
        guard: &mut application::screen::ScreenGuard,
    ) -> anyhow::Result<()> {
        let target = self
            .engine
            .protected_session()
            .map_err(|_| anyhow::anyhow!("Cannot check the selected save"))?;
        guard.reconcile(application::screen::Selection::Committed, Some(target));
        Ok(())
    }

    pub(in crate::chat) fn verify_screen(
        &self,
        guard: &mut application::screen::ScreenGuard,
        password: String,
    ) -> Result<(), String> {
        let req = api::screen::GuardRequest::Unlock { password };
        let generation = guard.challenge(&req)?;
        let result =
            application::screen::ScreenGuard::verify(&self.engine, &req, generation, || false)?;
        guard.run(req, Some(result))
    }

    pub fn screen_setup(&mut self, secret: Secret) -> (Arc<Names>, Completions) {
        self.secret = secret;
        self.show.follow(None);
        (self.names.clone(), self.completions.clone())
    }

    fn bubble(&self, m: &api::views::Message) -> Bubble {
        let mut lines = Vec::new();
        for line in m.text.lines() {
            if let Some(scene) = self.show.marker().inner(line) {
                lines.push((true, scene.to_owned()));
            } else {
                let text = api::cites::strip(line);
                if !text.trim().is_empty() || line.trim().is_empty() {
                    lines.push((false, text));
                }
            }
        }
        while lines.last().is_some_and(|(_, l)| l.trim().is_empty()) {
            lines.pop();
        }
        Bubble {
            id: m.id.clone(),
            own: m.author == Author::User,
            service: m.service,
            author: self.names.author(&m.author),
            at: Self::stamp(&m.at),
            context: self.show.context(m),
            lines,
            sources: (!m.cites.is_empty()).then(|| {
                self.names
                    .say("cli.sources.count", &[("n", &m.cites.len())])
            }),
        }
    }

    pub async fn preferences(&self) -> Preferences {
        Preferences {
            account: self.engine.settings().await.ok(),
            language: self.engine.interface_language().await.ok(),
            tier: self.engine.quota().await.ok().map(|q| q.tier),
        }
    }

    pub async fn panel(&self) -> Panel {
        let current = self.current.as_ref().map(|c| c.channel.clone());
        self.show.follow(current.clone());
        let mut panel = Panel {
            epoch: self.save_epoch,
            save: self
                .engine
                .app_status()
                .await
                .ok()
                .and_then(|s| s.save)
                .unwrap_or_default(),
            user: self.names.user(),
            library: self.library,
            away: self.show.is_away(),
            picking: self.picking,
            question: self.question().map(str::to_owned),
            title: self
                .current
                .as_ref()
                .map(|c| c.label.clone())
                .unwrap_or_default(),
            current,
            favorites: self.in_favorites(),
            ..Panel::default()
        };
        if self.picking {
            for (i, name) in self.pickable.iter().enumerate() {
                let number = (i + 1).to_string();
                panel.chats.push(Row::new(
                    name.clone(),
                    number.clone(),
                    Action::Input(number),
                ));
            }
            return panel;
        }
        if let Some(channel) = &panel.current {
            match self.engine.history(channel.clone(), None, 60).await {
                Ok(messages) => {
                    panel.history = messages
                        .into_iter()
                        .filter_map(|m| self.visible_message(m))
                        .map(|m| self.bubble(&m))
                        .collect()
                }
                Err(e) => self.fail(&e),
            }
        }
        let mut channels = self.visible_channels().await.unwrap_or_else(|e| {
            self.fail(&e);
            Vec::new()
        });
        let pins = self.engine.pinned_channels().await.unwrap_or_default();
        channels.sort_by_key(|c| (!pins.contains(&c.id), std::cmp::Reverse(c.last_at.clone())));
        // Empty conversations have no history row yet. A draft still needs
        // a visible destination, even before the first message is sent.
        if let Some(c) = &self.current
            && !channels.iter().any(|v| v.id == c.channel)
            && matches!(&c.kind, Kind::Group(_) | Kind::Person(_))
            && !matches!(&c.kind, Kind::Person(id) if !self.visible_person(id))
        {
            panel.chats.push(Row::new(
                c.label.clone(),
                self.msg(if matches!(c.kind, Kind::Group(_)) {
                    "cli.chats.kind.group"
                } else {
                    "cli.chats.kind.direct"
                }),
                Action::Open(c.channel.clone()),
            ));
        }
        for (kind, name, line) in [
            (ChannelKind::Host, self.names.host(), "/host"),
            (
                ChannelKind::Favorites,
                self.msg("cli.favorites.title"),
                "/fav",
            ),
        ] {
            if !channels.iter().any(|c| c.kind == kind && !c.archived) {
                panel
                    .chats
                    .push(Row::new(name, line.into(), Action::Input(line.into())));
            }
        }
        let favorites = channels
            .iter()
            .find(|c| c.kind == ChannelKind::Favorites)
            .map(|c| c.id.clone());
        for c in channels {
            let title = self.title_of(&c);
            if Some(&c.id) == panel.current.as_ref() {
                panel.title.clone_from(&title);
            }
            if c.archived {
                continue;
            }
            let kind = self.msg(match c.kind {
                ChannelKind::Host => "cli.chats.kind.host",
                ChannelKind::Direct => "cli.chats.kind.direct",
                ChannelKind::Group => "cli.chats.kind.group",
                ChannelKind::Favorites => "cli.chats.kind.favorites",
            });
            let detail = match c.last_at.as_ref() {
                Some(t) => format!("{} · {}", kind, Self::stamp(t).get(5..).unwrap_or_default()),
                None if c.kind == ChannelKind::Favorites => "/fav".into(),
                None if c.kind == ChannelKind::Host => "/host".into(),
                None => kind,
            };
            panel.chats.push(Row {
                title,
                detail,
                unread: c.unread,
                action: Action::Open(c.id),
            });
        }
        if let Some(index) = panel.chats.iter().position(|r| {
            matches!(&r.action, Action::Input(line) if line == "/fav")
                || matches!(&r.action,
            Action::Open(id) if Some(id) == favorites.as_ref())
        }) {
            panel.chats[..=index].rotate_right(1);
        }
        panel
    }

    async fn rows(&mut self, action: &Action) -> ApiResult<Vec<Row>> {
        Ok(match action {
            Action::Roster => self
                .engine
                .roster()
                .await?
                .into_display_rows()
                .into_iter()
                .map(|r| {
                    let detail = format!(
                        "{} · {}",
                        r.person.id.0,
                        if r.has_persona {
                            self.names.mode_word(r.mode)
                        } else {
                            self.names.word("person.unavailable", "Not available yet")
                        }
                    );
                    let target = if r.has_persona && r.mode != Mode::Disabled {
                        Action::Person(r.person.id)
                    } else {
                        Action::Profile(r.person.id)
                    };
                    Row::new(r.person.name, detail, target)
                })
                .collect(),
            Action::Search {
                query,
                messages: true,
            } => {
                let channels = self.visible_channels().await?;
                self.engine
                    .search_messages(query.clone())
                    .await?
                    .into_iter()
                    .filter_map(|m| {
                        let m = self.visible_message(m)?;
                        let channel = channels.iter().find(|c| c.id == m.channel)?;
                        let title = self.title_of(channel);
                        Some(Row::new(
                            format!("{} · {}", title, self.names.author(&m.author)),
                            excerpt(&api::cites::strip(&m.text), 150),
                            Action::Match(
                                m.channel,
                                m.id,
                                format!(
                                    "{}   ·   {}\n\n{}",
                                    self.names.author(&m.author),
                                    Self::stamp(&m.at),
                                    super::super::render::message(
                                        &m.text,
                                        self.show.marker(),
                                        self.term.style
                                    )
                                ),
                            ),
                        ))
                    })
                    .collect()
            }
            Action::Search {
                query,
                messages: false,
            } => {
                self.found.clear();
                self.search(query).await;
                self.found
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        Row::new(
                            unit_label(p).to_owned(),
                            excerpt(&p.text, 150),
                            Action::Read(i + 1),
                        )
                    })
                    .collect()
            }
            _ => unreachable!(),
        })
    }

    pub async fn perform(&mut self, action: &Action) -> Outcome {
        use Outcome::*;
        match action {
            Action::Start(person) => self.start(person.as_deref()).await,
            Action::Input(line) => {
                if self.input(line).await == Flow::Quit {
                    return Quit;
                }
            }
            _ if self.save_changed().await || self.picking || self.pending.is_some() => {
                return Done;
            }
            Action::Edit(field, value) => {
                let command = match field {
                    Field::Name => Command::Name(value.clone()),
                    Field::Bio => Command::Bio(Some(value.clone())),
                    Field::Birthday => Command::Birthday(Some(if value.is_empty() {
                        "clear".into()
                    } else {
                        value.clone()
                    })),
                    Field::Quiet => Command::Quiet(Some(value.clone())),
                };
                self.handle(command).await;
                return Done;
            }
            Action::Open(id) | Action::Match(id, ..) => match self.visible_channels().await {
                Ok(channels) => match channels.into_iter().find(|c| c.id == *id) {
                    Some(channel) => {
                        self.open_chat(channel).await;
                        if let Action::Match(_, message, text) = action
                            && self.current.as_ref().is_some_and(|c| &c.channel == id)
                        {
                            self.term.line(text);
                            self.mark_seen().await;
                            return Locate(message.clone());
                        }
                    }
                    None if self.current.as_ref().is_some_and(|c| &c.channel == id) => {}
                    None => self.fail(&ApiError::NotFound),
                },
                Err(e) => self.fail(&e),
            },
            Action::Person(id) => {
                if self.library && !self.no_model {
                    self.set_library(false);
                }
                self.open_person(id.clone()).await;
            }
            Action::Reply(id, text) => {
                if self.library && !self.in_favorites() {
                    self.needs_model();
                } else {
                    self.say_reply(text, Some(id.clone())).await;
                }
            }
            Action::Keep(id) => {
                self.forward_to(
                    id.clone(),
                    ForwardTo::Favorites,
                    self.msg("cli.favorites.title"),
                )
                .await
            }
            Action::Profile(id) => {
                self.person_page(id.clone()).await;
                return Profile;
            }
            Action::Read(n) => self.read_unit(&n.to_string()).await,
            Action::Roster | Action::Search { .. } => match self.rows(action).await {
                Ok(rows) => return List(rows),
                Err(e) => self.fail(&e),
            },
        }
        self.mark_seen().await;
        Done
    }
}
