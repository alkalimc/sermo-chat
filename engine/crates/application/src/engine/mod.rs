//! The engine behind the seam: every command that needs no model call, answered over the
//! world database and the corpus, and every command that does, handed to the ports.
//!
//! One [`Engine`] per opened home directory. It owns its own connections (the agent opens
//! its own too; the database uses a rollback journal and a busy timeout, so the two take
//! turns).

mod channel_flags;
mod chat;
use channel_flags::Flag;
mod preferences;
mod reports;
pub use preferences::check_settings;
pub use reports::{register_desktop_build, startup_report};
mod endpoints;
mod extensions;
mod external;
mod facts;
mod library;
mod people;
mod place;
mod saves;
mod shared;
mod storage;
mod update;
mod uploads;

use saves::ActiveSave;
pub use uploads::{Face, GROUP_TILES, GroupFaces};

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use world::World;
use world::clock::Now;

use crate::clock::{Clock, LocalClock};
use crate::corpus::{self, Corpus};
use crate::display::Namer;
use crate::home::{Home, Start};
use crate::lock::SaveLock;
use crate::params::Params;
use crate::tracking::Seen;
use api::commands::Api;
use api::endpoints::{Endpoints, Profile, Role};
use api::error::{ApiError, ApiResult};
use api::events::{AwayChanged, QuotaChanged, WorldChange, WorldChanged};
use api::port::{
    AgentPort, Event, KeyStore, LlmPort, MemoryKeys, NetPort, NoSink, Offline, Sink, Unwired,
};
use api::types::*;
use api::views::*;
use media::MediaCache;
use projection::convert::{self, world_err};

/// Everything the engine reaches outside its own files.
#[derive(Clone)]
pub struct Ports {
    pub agent: Arc<dyn AgentPort>,
    pub llm: Arc<dyn LlmPort>,
    pub keys: Arc<dyn KeyStore>,
    pub net: Arc<dyn NetPort>,
    pub sink: Arc<dyn Sink>,
    pub clock: Arc<dyn Clock>,
    /// What `sink` has announced; see [`Seen`]. Wire the same one into a [`crate::tracking::Tracking`]
    /// sink that every event source shares.
    pub seen: Arc<Seen>,
    /// Prepare a replacement before leaving the old world. The returned commit
    /// only publishes the already-open runtime and cannot fail.
    pub prepare_corpus: Option<PrepareCorpus>,
    /// Restart after moving home, or after a switch on clients without a live handoff.
    pub restart: Arc<dyn Fn() + Send + Sync>,
    /// Shows the system's file dialog for a corpus and answers the path chosen (`None`:
    /// cancelled). Absent where there is no dialog; the user types the path instead.
    pub choose_file: Option<ChooseFile>,
    /// Shows the system's folder dialog and answers the path chosen; absent where there
    /// is none.
    pub choose_folder: Option<ChooseFile>,
    /// Opens a web address in the system browser. Absent where there is none.
    pub open_url: Option<OpenUrl>,
    /// Settings for the same plugin host that supplies the agent's hooks.
    pub plugins: Arc<dyn plugin_api::Settings>,
}

pub type CommitCorpus = Box<dyn FnOnce() + Send>;
pub type PrepareCorpus = Arc<dyn Fn(corpus::Selection) -> ApiResult<CommitCorpus> + Send + Sync>;

/// See [`Ports::open_url`].
pub type OpenUrl = Arc<dyn Fn(&str) + Send + Sync>;

/// See [`Ports::choose_file`].
pub type ChooseFile = Arc<dyn Fn() -> Option<String> + Send + Sync>;

impl Default for Ports {
    /// Nothing wired: library form, no network, keys in memory.
    fn default() -> Self {
        Self {
            agent: Arc::new(Unwired),
            llm: Arc::new(Unwired),
            keys: Arc::new(MemoryKeys::default()),
            net: Arc::new(Offline),
            sink: Arc::new(NoSink),
            clock: Arc::new(LocalClock),
            seen: Arc::default(),
            prepare_corpus: None,
            restart: Arc::new(|| {}),
            choose_file: None,
            choose_folder: None,
            open_url: None,
            plugins: Arc::new(plugin_api::NoPlugins),
        }
    }
}

/// Avatar downloads in flight at once.
const AVATAR_FETCHES: usize = 3;

pub struct Engine {
    home: Home,
    params: Params,
    ports: Ports,
    world: Mutex<World>,
    /// The name of the save `world` is; empty while none is open (`world` is then an empty
    /// stand-in, as for a locked save).
    save: Mutex<String>,
    /// Logical reservation only. Callbacks and futures may outlive a database guard.
    selection: tokio::sync::RwLock<()>,
    picker: Arc<tokio::sync::Semaphore>,
    retired: AtomicBool,
    /// The recorded last save that was not there at start, for the picker to mention.
    missing_save: Mutex<Option<String>>,
    /// The open save is encrypted and was not unlocked: `world` is an empty stand-in.
    locked: AtomicBool,
    /// The shared lock telling other processes this one has the open save (see `lock.rs`).
    held: Mutex<Option<SaveLock>>,
    /// The file of the open save was replaced, renamed, deleted or encrypted by another
    /// process: `world` is an empty stand-in, so nothing is written to the old file.
    elsewhere: AtomicBool,
    /// Passwords entered in this process, by save name. Memory only, never written.
    passwords: Mutex<HashMap<String, zeroize::Zeroizing<String>>>,
    corpus: Option<Arc<Corpus>>,
    state: CorpusState,
    endpoints: Mutex<Endpoints>,
    media: MediaCache,
    /// Bounds concurrent avatar downloads: a roster opens dozens at once, and the source
    /// site is a volunteer-run server.
    fetches: tokio::sync::Semaphore,
    /// The last reachability probe of the chat endpoint; assumed up until one says otherwise.
    online: AtomicBool,
    /// What other processes have written since the last poll; see `external.rs`.
    watch: Mutex<external::Watch>,
    extensions: extensions::Hub,
}

fn io(e: impl std::fmt::Display) -> ApiError {
    ApiError::Io {
        detail: e.to_string(),
    }
}

/// An in-process handoff when reopening the same save on the same corpus.
/// Only the application can construct or inspect it. It is never serialized.
pub struct ReopenPassword {
    path: PathBuf,
    value: String,
}

impl Engine {
    /// Open the home directory and, when there is one, the corpus. A corpus that is
    /// absent, refused or unreadable does not fail the open: the state says why and the
    /// corpus commands answer `NotFound`.
    pub fn open(home: Home, folio: Option<PathBuf>, ports: Ports) -> ApiResult<Self> {
        Self::open_with_password(home, folio, ports, None)
    }

    /// [`Engine::open`] with the password of the current save, if it is encrypted. Without
    /// the right one the engine still comes up, locked (see `AppStatus::locked`), so a
    /// front end can ask for it.
    fn open_with_password(
        home: Home,
        folio: Option<PathBuf>,
        ports: Ports,
        password: Option<ReopenPassword>,
    ) -> ApiResult<Self> {
        home.create().map_err(io)?;
        let params = Params::load(&home.params()).map_err(io)?;
        let selection =
            corpus::Selection::open(folio.as_deref(), params.retrieve.clone(), &home.prompts());
        Self::open_configured(home, selection, ports, password, params)
    }

    /// Use the same configuration snapshot as the host's other services.
    pub fn open_configured(
        home: Home,
        selection: corpus::Selection,
        ports: Ports,
        password: Option<ReopenPassword>,
        params: Params,
    ) -> ApiResult<Self> {
        let corpus::Selection {
            corpus,
            state,
            switching,
        } = selection;
        let (_access, endpoints) = endpoints::load(&home.endpoints())?;

        let mut passwords = HashMap::new();
        let mut held = None;
        // A prepared replacement must never open or stamp the outgoing save,
        // even if its version matches and the old pointer still names it.
        let start = if switching {
            Start::Pick { missing: None }
        } else {
            home.start_save()
        };
        let (save, missing, world, locked) = match start {
            Start::Open(save) => {
                let path = home.save_path(&save);
                let password = password.filter(|p| p.path == path).map(|p| p.value);
                // A save last opened with other versions, or in another format, waits at the
                // picker for the user's say, before anything is written to it.
                let waits = match world::meta::peek(&path, password.as_deref()) {
                    Ok(s) => !crate::saves::changes(
                        &crate::saves::stamp_view(s),
                        &saves::running_stamp(corpus.as_deref()),
                    )
                    .is_empty(),
                    Err(world::Error::Incompatible) => true,
                    Err(_) => false,
                };
                if waits {
                    passwords.extend(password.map(|p| (save.clone(), zeroize::Zeroizing::new(p))));
                    (String::new(), None, saves::stand_in()?, false)
                } else {
                    held = Some(SaveLock::shared(&path)?);
                    match World::open_existing(&path, password.as_deref()) {
                        Ok(w) => {
                            saves::stamp_opened(&w, corpus.as_deref())?;
                            passwords.extend(
                                password.map(|p| (save.clone(), zeroize::Zeroizing::new(p))),
                            );
                            (save, None, w, false)
                        }
                        Err(world::Error::Locked) => (save, None, saves::stand_in()?, true),
                        Err(world::Error::Incompatible) => {
                            held = None;
                            (String::new(), None, saves::stand_in()?, false)
                        }
                        Err(e) => return Err(crate::saves::open_err(&path, e)),
                    }
                }
            }
            Start::Pick { missing } => (String::new(), missing, saves::stand_in()?, false),
        };
        ports.agent.set_endpoints(endpoints::selection(
            &home.endpoints(),
            &endpoints,
            &ports.keys,
        ))?;
        // Only the engine chooses the initial save. A locked or pending save must
        // never be opened independently by a background task.
        if !save.is_empty() && !locked {
            home.adopt_local_schedule(&world, &params.world.seed.quiet_hours)
                .map_err(io)?;
            ports.agent.switch_world(
                &home.save_path(&save),
                passwords.get(&save).map(|p| p.as_str()),
            );
        }
        let mut media = MediaCache::new(home.media(), params.media.cache_bytes());
        if let Some(corpus) = &corpus {
            media = media.for_corpus(corpus.path(), &corpus.manifest.build_fingerprint);
        }
        Ok(Self {
            home,
            params,
            ports,
            world: Mutex::new(world),
            save: Mutex::new(save),
            selection: tokio::sync::RwLock::new(()),
            picker: Arc::new(tokio::sync::Semaphore::new(1)),
            retired: AtomicBool::new(false),
            missing_save: Mutex::new(missing),
            locked: AtomicBool::new(locked),
            held: Mutex::new(held),
            elsewhere: AtomicBool::new(false),
            passwords: Mutex::new(passwords),
            corpus,
            state,
            endpoints: Mutex::new(endpoints),
            media,
            fetches: tokio::sync::Semaphore::new(AVATAR_FETCHES),
            online: AtomicBool::new(true),
            watch: Mutex::new(external::Watch::fresh()),
            extensions: extensions::Hub::default(),
        })
    }

    pub fn home(&self) -> &Home {
        &self.home
    }

    pub fn corpus_handle(&self) -> Option<Arc<Corpus>> {
        self.corpus.clone()
    }

    /// Whether a chat role is configured: the app is in full form only with one.
    pub fn chat_configured(&self) -> bool {
        self.has_chat()
    }

    /// A cheap check for clients without a periodic presence tick. Closed
    /// saves and library-only sessions must never start an inference job.
    pub fn has_due_commitment(&self) -> bool {
        if self.is_retired() || !self.has_chat() {
            return false;
        }
        let Ok(_guard) = self.active_save() else {
            return false;
        };
        world::fact::has_due_plan(&self.w(), self.now().ms).unwrap_or(false)
    }

    /// Build the retrieval index now (it takes longer than the first screen may).
    pub fn warm(&self) {
        if let Some(c) = &self.corpus {
            c.warm();
        }
    }

    /// Probe the chat endpoint's host and remember the answer for `app_status`: with no
    /// network the app falls back to library form.
    pub async fn probe_network(&self) -> bool {
        let e = self.current_endpoints();
        let base = e
            .roles
            .as_ref()
            .and_then(|r| e.profile(&r.chat.profile))
            .map(|p| p.base_url.clone());
        let up = match base {
            Some(b) => self.ports.net.reachable(&b).await,
            None => true,
        };
        self.online.store(up, Ordering::Relaxed);
        up
    }

    /// Quiet hours, away mode and the notification switch, for whoever raises a system
    /// notification.
    pub fn may_notify(&self) -> ApiResult<bool> {
        let now = self.now();
        Ok(self
            .home
            .allows_notification(&self.params.world.seed.quiet_hours, now)
            .map_err(io)?
            && !world::away::is_away(&self.w()).map_err(world_err)?)
    }

    // ---- shared helpers ----

    pub(crate) fn now(&self) -> Now {
        self.ports.clock.now()
    }

    pub(crate) fn w(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn corpus(&self) -> ApiResult<&Arc<Corpus>> {
        self.corpus.as_ref().ok_or(ApiError::NotFound)
    }

    pub(crate) fn current_endpoints(&self) -> Endpoints {
        self.endpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn emit(&self, e: Event) {
        self.ports.sink.emit(e);
    }

    pub(crate) fn changed(&self, changes: Vec<WorldChange>) {
        if !changes.is_empty() {
            self.emit(Event::WorldChanged(WorldChanged { changes }));
        }
    }

    /// The host's name in the corpus's wording.
    pub(crate) fn host_name(&self) -> String {
        self.corpus
            .as_ref()
            .map_or(HOST_MEMBER, |c| c.host_name())
            .to_owned()
    }

    /// How the user is named in corpus text right now.
    pub(crate) fn namer(&self) -> ApiResult<Namer> {
        let conn = self.w();
        let name = world::settings::user_name(&conn).map_err(world_err)?;
        let player = world::settings::player_identity(&conn).map_err(world_err)?;
        let (placeholder, you) = match &self.corpus {
            Some(c) => (
                c.conversation.user_placeholder.clone(),
                api::vocabulary::player_label(&c.conversation.wording, player.as_deref())
                    .map(str::to_owned),
            ),
            None => (String::new(), None),
        };
        Ok(Namer::new(&placeholder, name.as_deref(), you.as_deref()))
    }

    pub(crate) fn person_ref(&self, id: &str) -> PersonRef {
        PersonRef {
            pronoun: self
                .corpus
                .as_ref()
                .and_then(|c| c.person(id))
                .and_then(|p| p.pronoun),
            id: PersonId(id.to_owned()),
            name: self
                .corpus
                .as_ref()
                .map(|c| c.display(id))
                .unwrap_or_else(|| id.to_owned()),
        }
    }

    pub(crate) fn has_chat(&self) -> bool {
        self.endpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .roles
            .is_some()
    }

    /// The person must be on the roster, have a persona and not be disabled.
    pub(crate) fn require_available(&self, person: &PersonId) -> ApiResult<()> {
        let corpus = self.corpus()?;
        if corpus.person(&person.0).is_none() {
            return Err(ApiError::NotFound);
        }
        if !corpus.has_persona(&person.0) {
            return Err(ApiError::NoPersona {
                person: person.clone(),
            });
        }
        world::bond::ensure_available(&self.w(), &convert::world_person(person)).map_err(world_err)
    }

    // ---- app ----

    fn status_impl(&self) -> AppStatus {
        let full = self.corpus.is_some()
            && self.has_chat()
            && self.ports.agent.wired()
            && self.online.load(Ordering::Relaxed);
        AppStatus {
            form: if full {
                AppForm::Full
            } else {
                AppForm::Library
            },
            corpus: self.state.clone(),
            // Every first-run answer is optional: once the questions were seen, a save
            // with no name is not asked again.
            needs_setup: {
                let w = self.w();
                world::settings::user_name(&w).ok().flatten().is_none()
                    && !world::settings::get::<bool>(&w, world::settings::USER_INTRODUCED)
                        .ok()
                        .flatten()
                        .unwrap_or(false)
            },
            locked: self.locked.load(Ordering::Relaxed),
            changed_elsewhere: self.elsewhere.load(Ordering::Relaxed),
            save: Some(self.open_save()).filter(|s| !s.is_empty()),
            missing_save: self
                .missing_save
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            home_dir: self.home.root().display().to_string(),
            saves_dir: self.home.saves().display().to_string(),
        }
    }

    fn wording_impl(&self) -> Wording {
        let Some(c) = &self.corpus else {
            return Wording {
                entries: api::vocabulary::interface(
                    &BTreeMap::new(),
                    self.home.interface_language().unwrap_or_default(),
                ),
                ..Wording::default()
            };
        };
        Wording {
            entries: interface_entries(
                &c.conversation.wording,
                self.home.interface_language().unwrap_or_default(),
            ),
            scene_marker: SceneMarker {
                open: c.conversation.scene_marker.0.clone(),
                close: c.conversation.scene_marker.1.clone(),
            },
        }
    }

    fn clock_impl(&self) -> ApiResult<Clock_> {
        let year_offset = self
            .corpus
            .as_ref()
            .map_or(0, |c| c.conversation.year_offset);
        let now = self.now();
        let d = world::clock::in_world_date(now, year_offset as i32);
        let today = now.local_date();
        let key = format!("{:04}-{:02}-{:02}", today.year, today.month, today.day);
        let holiday = self.corpus.as_ref().and_then(|c| {
            let mut on = c.conversation.holidays.iter().filter(|h| h.date == key);
            let first = on.next()?;
            let major = std::iter::once(first).chain(on).find(|h| h.major);
            Some(major.unwrap_or(first).name.clone())
        });
        Ok(Clock_ {
            in_world: InWorldDate {
                year: d.year,
                month: d.month,
                day: d.day,
            },
            local_time: world::clock::local_time(now),
            holiday,
        })
    }

    // ---- quota and settings ----

    pub(crate) fn quota_view(&self) -> ApiResult<QuotaStatus> {
        let now = self.now();
        let w = self.w();
        let tier = world::settings::intensity(&w).map_err(world_err)?;
        let status =
            world::quota::status(&w, tier, now, &self.params.world.quota).map_err(world_err)?;
        convert::quota_status(&w, &status, now, &self.params.world).map_err(world_err)
    }
}

impl ActiveSave<'_> {
    fn set_tier_impl(&self, tier: Tier) -> ApiResult<()> {
        world::settings::set(
            &self.w(),
            world::settings::INTENSITY,
            &convert::world_tier(tier),
        )
        .map_err(world_err)?;
        let status = self.quota_view()?;
        self.emit(Event::QuotaChanged(QuotaChanged { status }));
        Ok(())
    }

    async fn set_away_impl(&self, away: bool) -> ApiResult<()> {
        if away {
            let began = {
                let w = self.w();
                world::away::begin(&w, self.now().ms).map_err(world_err)?
            };
            if began {
                self.emit(Event::AwayChanged(AwayChanged {
                    away: true,
                    by_message: false,
                }));
            }
            return Ok(());
        }
        if self.ports.agent.wired() {
            return self.ports.agent.end_away().await;
        }
        let ended = {
            let mut params = self.params.world.clone();
            params.seed.quiet_hours = self.home.schedule(&params.seed.quiet_hours).map_err(io)?;
            world::away::end(&self.w(), self.now(), &params).map_err(world_err)?
        };
        if ended.is_some() {
            self.emit(Event::AwayChanged(AwayChanged {
                away: false,
                by_message: false,
            }));
        }
        Ok(())
    }
}

impl Engine {
    fn settings_impl(&self) -> ApiResult<Settings> {
        let values = world::settings::Preferences::read(&self.w()).map_err(world_err)?;
        let default = || {
            self.corpus.as_ref().and_then(|c| {
                api::vocabulary::player_identity(&c.conversation.wording, None).map(str::to_owned)
            })
        };
        Ok(Settings {
            user_name: values.user_name,
            player_identity: values.player_identity.or_else(default),
            birthday: values.birthday.map(|d| MonthDay {
                month: d.month,
                day: d.day,
            }),
            bio: values.bio,
        })
    }
}

fn profile_preferences(s: Settings) -> ApiResult<world::settings::Preferences> {
    let invalid = |field: &str| ApiError::Invalid {
        field: field.into(),
    };
    let birthday = match s.birthday {
        Some(d) => Some(
            world::MonthDay::parse(&format!("{:02}-{:02}", d.month, d.day))
                .ok_or_else(|| invalid("birthday"))?,
        ),
        None => None,
    };
    if s.bio
        .as_ref()
        .is_some_and(|b| !b.trim().is_empty() && !world::settings::valid_bio(b))
    {
        return Err(invalid("bio"));
    }
    if let Some(id) = s.player_identity.as_deref()
        && !api::vocabulary::valid_player_id(id)
    {
        return Err(invalid("player_identity"));
    }
    Ok(world::settings::Preferences {
        user_name: s.user_name,
        player_identity: s.player_identity,
        birthday,
        bio: s.bio,
    })
}

impl ActiveSave<'_> {
    async fn update_settings_impl(
        &self,
        s: Settings,
        avatar: world::settings::AvatarChange<'_>,
    ) -> ApiResult<()> {
        let previous = world::settings::player_identity(&self.w()).map_err(world_err)?;
        let renamed = profile_preferences(s)?
            .save_profile(
                &self.w(),
                avatar,
                self.corpus.as_ref().and_then(|c| {
                    api::vocabulary::player_label(&c.conversation.wording, previous.as_deref())
                }),
            )
            .map_err(world_err)?;
        if renamed {
            // Segments are never rewritten, so a new name reaches the model by rolling over.
            self.ports.agent.on_rename().await?;
        }
        Ok(())
    }
}

/// Service messages are written in the source language, even when menus
/// use another locale. Only expose the three values needed for routing.
fn interface_entries(
    all: &BTreeMap<String, String>,
    language: InterfaceLanguage,
) -> BTreeMap<String, String> {
    let mut entries = api::vocabulary::interface(all, language);
    if !all.is_empty() {
        let model = prompt::text::Wording::new(all);
        for key in ["joined", "left", "collective"] {
            entries.insert(
                format!("service.{key}"),
                model.get(&format!("harness.{key}")).to_owned(),
            );
        }
    }
    entries
}

type Clock_ = api::views::Clock;

#[async_trait]
impl Api for Engine {
    async fn app_status(&self) -> ApiResult<AppStatus> {
        Ok(self.status_impl())
    }
    async fn wording(&self) -> ApiResult<Wording> {
        Ok(self.wording_impl())
    }
    async fn interface_language(&self) -> ApiResult<InterfaceLanguage> {
        Ok(self.home.interface_language().unwrap_or_default())
    }
    async fn set_interface_language(&self, language: InterfaceLanguage) -> ApiResult<()> {
        self.home
            .set_interface_language(language)
            .map_err(|e| ApiError::Io {
                detail: e.to_string(),
            })
    }
    async fn app_info(&self) -> ApiResult<AppInfo> {
        Ok(self.app_info_impl())
    }
    async fn diagnostics(&self) -> ApiResult<DiagnosticReport> {
        Ok(self.diagnostic_report())
    }
    async fn set_diagnostics(&self, enabled: bool) -> ApiResult<()> {
        diagnostics::set_enabled(&self.home.logs(), enabled).map_err(io)
    }
    async fn clear_diagnostics(&self) -> ApiResult<()> {
        diagnostics::clear(&self.home.logs()).map_err(io)
    }
    async fn update_status(&self) -> ApiResult<UpdateStatus> {
        Ok(self.update_status_impl())
    }
    async fn check_update(&self, force: bool) -> ApiResult<UpdateStatus> {
        self.check_update_impl(force).await
    }
    async fn plugin_frame(
        &self,
        channel: Option<ChannelId>,
        input: Option<PluginInput>,
    ) -> ApiResult<Vec<PluginCard>> {
        self.plugin_frame_impl(channel, input)
    }
    async fn plugins(&self) -> ApiResult<Vec<PluginInfo>> {
        Ok(self.plugins_impl())
    }
    async fn set_plugin_enabled(
        &self,
        name: String,
        enabled: bool,
        grants: Vec<String>,
    ) -> ApiResult<()> {
        self.set_plugin_enabled_impl(&name, enabled, &grants)
    }
    async fn set_auto_update_check(&self, auto: bool) -> ApiResult<()> {
        self.home.set_auto_update_check(auto).map_err(io)
    }
    async fn presence(&self) -> ApiResult<Digest> {
        self.active_save()?.presence_impl().await
    }
    async fn coldstart(&self) -> ApiResult<Vec<Candidate>> {
        self.coldstart_impl()
    }
    async fn clock(&self) -> ApiResult<Clock_> {
        self.clock_impl()
    }
    async fn digest(&self) -> ApiResult<Digest> {
        self.digest_impl()
    }
    async fn roster(&self) -> ApiResult<Roster> {
        self.roster_impl()
    }
    async fn person_page(&self, person: PersonId) -> ApiResult<PersonPage> {
        self.person_page_impl(&person)
    }
    async fn find_people(&self, topic: String) -> ApiResult<Vec<Candidate>> {
        self.find_people_impl(&topic)
    }
    async fn set_mode(&self, target: Target, mode: Mode) -> ApiResult<()> {
        self.active_save()?.set_mode_impl(target, mode)
    }
    async fn channels(&self) -> ApiResult<Vec<ChannelSummary>> {
        self.channels_impl()
    }
    async fn shared_items(&self, channel: ChannelId) -> ApiResult<Vec<SharedItem>> {
        self.active_save()?.shared_items_impl(&channel)
    }
    async fn shared_thumbnail(
        &self,
        channel: ChannelId,
        message: MessageId,
    ) -> ApiResult<Option<String>> {
        let save = self.active_save()?;
        let Some(bytes) = save.shared_photo_bytes(&channel, &message)? else {
            return Ok(None);
        };
        // Decoding never holds the world connection or blocks the async executor.
        tokio::task::spawn_blocking(move || media::picture::thumbnail(&bytes).ok())
            .await
            .map_err(io)
    }
    async fn search_messages(&self, query: String) -> ApiResult<Vec<Message>> {
        self.search_messages_impl(None, &query)
    }
    async fn search_channel_messages(
        &self,
        channel: ChannelId,
        query: String,
    ) -> ApiResult<Vec<Message>> {
        self.search_messages_impl(Some(&channel), &query)
    }
    async fn history(
        &self,
        channel: ChannelId,
        before: Option<MessageId>,
        limit: u32,
    ) -> ApiResult<Vec<Message>> {
        self.history_impl(&channel, before.as_ref(), limit)
    }
    async fn open_direct(&self, person: PersonId) -> ApiResult<ChannelId> {
        self.active_save()?.open_direct_impl(&person)
    }
    async fn host_channel(&self) -> ApiResult<ChannelId> {
        self.active_save()?.host_channel_impl()
    }
    async fn send_message(
        &self,
        channel: ChannelId,
        text: String,
        image: Option<ImagePart>,
        reply_to: Option<MessageId>,
    ) -> ApiResult<MessageId> {
        self.active_save()?
            .send_message_impl(channel, text, image, reply_to)
            .await
    }
    async fn rewind(&self, channel: ChannelId, message: MessageId) -> ApiResult<String> {
        self.active_save()?.rewind_impl(channel, message).await
    }
    async fn delete_message(&self, channel: ChannelId, message: MessageId) -> ApiResult<()> {
        self.active_save()?
            .delete_message_impl(channel, message)
            .await
    }
    async fn regenerate(&self, channel: ChannelId, message: MessageId) -> ApiResult<()> {
        self.active_save()?.regenerate_impl(channel, message).await
    }

    async fn wrapup(&self, channel: ChannelId) -> ApiResult<()> {
        self.active_save()?.wrapup_impl(channel).await
    }
    async fn forward(&self, message: MessageId, to: ForwardTo) -> ApiResult<ChannelId> {
        self.active_save()?.forward_impl(message, to).await
    }
    async fn favorites_channel(&self) -> ApiResult<ChannelId> {
        self.active_save()?.favorites_channel_impl()
    }
    async fn delete_saved(&self, message: MessageId) -> ApiResult<()> {
        self.active_save()?.delete_saved_impl(&message)
    }
    async fn mark_read(&self, channel: ChannelId, up_to: MessageId) -> ApiResult<()> {
        self.active_save()?.mark_read_impl(&channel, &up_to)
    }
    async fn create_group(
        &self,
        members: Vec<PersonId>,
        topic: Option<String>,
    ) -> ApiResult<ChannelId> {
        self.active_save()?.create_group_impl(members, topic)
    }
    async fn open_offer(&self, message: MessageId, action: u32) -> ApiResult<ChannelId> {
        self.active_save()?.open_offer_impl(&message, action).await
    }
    async fn open_found(
        &self,
        message: MessageId,
        action: u32,
        person: PersonId,
    ) -> ApiResult<ChannelId> {
        self.active_save()?
            .open_found_impl(&message, action, &person)
            .await
    }
    async fn open_invite(
        &self,
        message: MessageId,
        action: u32,
        person: PersonId,
    ) -> ApiResult<ChannelId> {
        self.active_save()?
            .open_invite_impl(&message, action, &person)
            .await
    }
    async fn delete_group(&self, channel: ChannelId) -> ApiResult<()> {
        self.active_save()?.delete_group_impl(&channel)
    }
    async fn add_members(&self, channel: ChannelId, persons: Vec<PersonId>) -> ApiResult<()> {
        self.active_save()?
            .add_members_impl(&channel, persons)
            .await
    }
    async fn remove_member(&self, channel: ChannelId, person: PersonId) -> ApiResult<()> {
        self.active_save()?
            .remove_member_impl(&channel, &person)
            .await
    }
    async fn rename_channel(&self, channel: ChannelId, name: Option<String>) -> ApiResult<()> {
        self.active_save()?
            .rename_channel_impl(&channel, name)
            .await
    }
    async fn set_topic(&self, channel: ChannelId, topic: Option<String>) -> ApiResult<()> {
        self.active_save()?.set_topic_impl(&channel, topic).await
    }
    async fn set_channel_avatar(
        &self,
        channel: ChannelId,
        image: Option<ImagePart>,
    ) -> ApiResult<Option<MediaFile>> {
        self.active_save()?.set_channel_avatar_impl(&channel, image)
    }
    async fn device_settings(&self) -> ApiResult<String> {
        Self::device_preferences(&self.home)
    }
    async fn set_device_setting(&self, key: String, value: String) -> ApiResult<()> {
        self.update_device(&key, &value)
    }
    async fn pinned_channels(&self) -> ApiResult<Vec<ChannelId>> {
        self.active_save()?.flagged(Flag::Pin)
    }
    async fn pin_channel(&self, channel: ChannelId, pinned: bool) -> ApiResult<()> {
        self.active_save()?.flag(Flag::Pin, &channel, pinned)
    }
    async fn muted_channels(&self) -> ApiResult<Vec<ChannelId>> {
        self.active_save()?.flagged(Flag::Mute)
    }
    async fn mute_channel(&self, channel: ChannelId, muted: bool) -> ApiResult<()> {
        self.active_save()?.flag(Flag::Mute, &channel, muted)
    }
    async fn archive_channel(&self, channel: ChannelId, archived: bool) -> ApiResult<()> {
        self.active_save()?.archive_channel_impl(&channel, archived)
    }
    async fn facts(&self, filter: FactFilter) -> ApiResult<FactList> {
        self.facts_impl(filter)
    }
    async fn edit_fact(&self, fact: FactId, text: String) -> ApiResult<FactId> {
        self.active_save()?.edit_fact_impl(&fact, &text)
    }
    async fn delete_fact(&self, fact: FactId) -> ApiResult<()> {
        self.active_save()?.retract_impl(&fact, true)
    }
    async fn restore_fact(&self, fact: FactId) -> ApiResult<()> {
        self.active_save()?.retract_impl(&fact, false)
    }
    async fn purge_fact(&self, fact: FactId, expected_save: String) -> ApiResult<()> {
        let active = self.active_save()?;
        if active.selection_token() != expected_save {
            return Err(ApiError::Busy);
        }
        active.purge_fact_impl(&fact)
    }
    async fn settle_plan(&self, fact: FactId, mark: PlanMark) -> ApiResult<()> {
        self.active_save()?.settle_plan_impl(&fact, mark)
    }
    async fn search_corpus(
        &self,
        query: String,
        persons: Vec<PersonId>,
        templates: Vec<String>,
    ) -> ApiResult<SearchResults> {
        self.search_impl(&query, &persons, &templates)
    }
    async fn read_unit(&self, unit: String, around: u32) -> ApiResult<UnitView> {
        self.read_unit_impl(&unit, around)
    }
    async fn corpus_templates(&self) -> ApiResult<Vec<String>> {
        self.templates_impl()
    }
    async fn resolve_citation(&self, citation: Citation) -> ApiResult<CitationView> {
        self.resolve_impl(&citation)
    }
    async fn avatar(&self, person: PersonId) -> ApiResult<Option<MediaFile>> {
        self.avatar_impl(&person).await
    }
    async fn host_avatar(&self) -> ApiResult<Option<MediaFile>> {
        self.host_avatar_impl().await
    }
    async fn player_portraits(&self) -> ApiResult<Vec<String>> {
        Ok(self
            .corpus
            .as_ref()
            .map(|c| c.player_choices.keys().cloned().collect())
            .unwrap_or_default())
    }
    async fn player_picture(&self, name: String) -> ApiResult<ImagePart> {
        let portrait = self
            .corpus
            .as_ref()
            .and_then(|c| c.player_choices.get(&name))
            .cloned()
            .ok_or(ApiError::NotFound)?;
        let file = self
            .cached_avatar(Some(portrait))
            .await?
            .ok_or(ApiError::NotFound)?;
        let (mime, bytes) =
            media::picture::read(std::path::Path::new(&file.path)).map_err(|_| {
                ApiError::Invalid {
                    field: "picture".into(),
                }
            })?;
        Ok(ImagePart {
            mime: mime.to_owned(),
            data_base64: media::base64_encode(&bytes),
            file_name: None,
        })
    }
    async fn default_user_avatar(&self) -> ApiResult<Option<MediaFile>> {
        self.default_user_avatar_impl().await
    }
    async fn user_avatar(&self) -> ApiResult<Option<MediaFile>> {
        self.user_avatar_impl().await
    }
    async fn set_user_avatar(&self, image: Option<ImagePart>) -> ApiResult<Option<MediaFile>> {
        self.active_save()?.set_user_avatar_impl(image, None).await
    }
    async fn storage_usage(&self) -> ApiResult<StorageUsage> {
        self.storage_usage_impl()
    }
    async fn clear_storage(&self, categories: Vec<StorageKind>) -> ApiResult<StorageUsage> {
        self.clear_storage_impl(&categories)
    }
    async fn quota(&self) -> ApiResult<QuotaStatus> {
        self.quota_view()
    }
    async fn usage_history(&self, days: u32, offset: u32) -> ApiResult<UsageHistory> {
        self.active_save()?;
        convert::usage_history(&self.w(), self.now(), days, offset)
    }
    async fn set_tier(&self, tier: Tier) -> ApiResult<()> {
        self.active_save()?.set_tier_impl(tier)
    }
    async fn away(&self) -> ApiResult<bool> {
        world::away::is_away(&self.w()).map_err(world_err)
    }
    async fn set_away(&self, away: bool) -> ApiResult<()> {
        self.active_save()?.set_away_impl(away).await
    }
    async fn quiet_hours(&self) -> ApiResult<QuietHours> {
        self.home
            .quiet_hours(&self.params.world.seed.quiet_hours)
            .map_err(io)
    }
    async fn set_quiet_hours(&self, hours: QuietHours) -> ApiResult<QuietHours> {
        self.home.set_quiet_hours(hours).map_err(|error| {
            if error.kind() == std::io::ErrorKind::InvalidInput {
                ApiError::Invalid {
                    field: "quiet_hours".into(),
                }
            } else {
                io(error)
            }
        })
    }
    async fn settings(&self) -> ApiResult<Settings> {
        self.settings_impl()
    }
    async fn update_settings(&self, settings: Settings) -> ApiResult<()> {
        self.active_save()?
            .update_settings_impl(settings, world::settings::AvatarChange::Keep)
            .await
    }
    async fn update_user_profile(
        &self,
        settings: Settings,
        image: Option<ImagePart>,
    ) -> ApiResult<Option<MediaFile>> {
        self.active_save()?
            .set_user_avatar_impl(image, Some(settings))
            .await
    }
    async fn saves(&self) -> ApiResult<Vec<SaveInfo>> {
        Ok(self.saves_impl())
    }
    async fn new_save(&self, name: String) -> ApiResult<()> {
        crate::saves::create(&self.home, &name)
    }
    async fn check_new_save(&self, name: String) -> ApiResult<()> {
        crate::saves::check_new(&self.home, &name)
    }
    async fn create_save(
        &self,
        name: String,
        settings: Settings,
        image: Option<ImagePart>,
    ) -> ApiResult<()> {
        let profile = profile_preferences(settings)?;
        let photo = uploads::portrait(image.as_ref())?;
        let avatar = world::settings::AvatarChange::Replace(
            photo
                .as_ref()
                .map(|(mime, bytes)| (*mime, bytes.as_slice())),
        );
        crate::saves::create_with(&self.home, &name, |world| {
            profile
                .save_profile(world, avatar, None)
                .map(drop)
                .map_err(world_err)
        })
    }
    async fn check_save(&self, name: String) -> ApiResult<SaveCheck> {
        self.check_save_impl(&name)
    }
    async fn log_out(&self) -> ApiResult<()> {
        self.log_out_impl()
    }
    async fn choose_corpus(&self) -> ApiResult<Option<String>> {
        let ask = self
            .ports
            .choose_file
            .clone()
            .ok_or(ApiError::NotImplemented)?;
        // Keep the permit in the blocking task even if the invoker goes away.
        let permit = self
            .picker
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::Busy)?;
        if self.is_retired() {
            return Err(ApiError::Busy);
        }
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            ask()
        })
        .await
        .map_err(io)
    }
    async fn home_location(&self) -> ApiResult<HomeLocation> {
        Ok(self.home_location_impl())
    }
    async fn choose_home_folder(&self) -> ApiResult<Option<String>> {
        let ask = self
            .ports
            .choose_folder
            .clone()
            .ok_or(ApiError::NotImplemented)?;
        tokio::task::spawn_blocking(move || ask()).await.map_err(io)
    }
    async fn set_home_location(&self, path: Option<String>, data: HomeData) -> ApiResult<()> {
        self.set_home_location_impl(path, data)
    }
    async fn network(&self) -> ApiResult<NetworkView> {
        Ok(self.network_view())
    }
    async fn set_network(
        &self,
        setting: NetworkSetting,
        password: Option<String>,
    ) -> ApiResult<()> {
        self.set_network_impl(setting, password)
    }
    async fn test_endpoint(&self, profile: String, model: String) -> ApiResult<EndpointTest> {
        let result = self.test_endpoint_impl(&profile, &model).await?;
        if !result.ok {
            use diagnostics::Event;
            let event = match result.failure {
                Some(TestFailure::Key) => Event::InvalidKey,
                Some(TestFailure::Address) => Event::Address,
                Some(TestFailure::Model) => Event::UnknownModel,
                Some(TestFailure::Timeout) => Event::TimedOut,
                _ => Event::Endpoint,
            };
            self.log_failure("test_endpoint", event, result.latency_ms.into());
        }
        Ok(result)
    }
    async fn open_external(&self, url: String) -> ApiResult<()> {
        self.open_external_impl(&url)
    }
    async fn set_corpus(&self, path: String) -> ApiResult<()> {
        self.set_corpus_impl(&path)
    }
    async fn switch_save(&self, name: String) -> ApiResult<()> {
        self.switch_save_impl(&name)
    }
    async fn copy_save(&self, from: String, to: String) -> ApiResult<()> {
        crate::saves::copy(&self.home, &from, &to, self.password_of(&from).as_deref())
    }
    async fn rename_save(&self, from: String, to: String) -> ApiResult<()> {
        self.rename_save_impl(&from, &to)
    }
    async fn delete_save(&self, name: String) -> ApiResult<()> {
        self.delete_save_impl(&name)
    }
    async fn export_save(&self, name: String, path: String) -> ApiResult<()> {
        self.export_save_impl(&name, &path)
    }
    async fn import_save(
        &self,
        path: String,
        name: Option<String>,
        password: Option<String>,
    ) -> ApiResult<String> {
        self.import_save_impl(&path, name.as_deref(), password)
    }
    async fn unlock(&self, name: String, password: String) -> ApiResult<()> {
        self.unlock_impl(&name, password)
    }
    async fn set_password(&self, current: Option<String>, next: Option<String>) -> ApiResult<()> {
        self.set_password_impl(current, next)
    }
    async fn endpoints(&self) -> ApiResult<EndpointsView> {
        self.endpoints_view()
    }
    async fn setup_endpoint(&self, setup: EndpointSetup) -> ApiResult<()> {
        self.setup_endpoint_impl(setup)
    }
    async fn add_profile(&self, profile: Profile) -> ApiResult<()> {
        self.add_profile_impl(profile)
    }
    async fn update_profile(&self, name: String, profile: Profile) -> ApiResult<()> {
        self.update_profile_impl(&name, profile)
    }
    async fn remove_profile(&self, name: String) -> ApiResult<()> {
        self.remove_profile_impl(&name)
    }
    async fn fetch_models(&self, profile: String) -> ApiResult<Vec<String>> {
        self.fetch_models_impl(&profile).await
    }
    async fn set_key(&self, profile: String, key: String) -> ApiResult<()> {
        self.set_key_impl(&profile, &key)
    }
    async fn set_role(&self, kind: RoleKind, role: Option<Role>) -> ApiResult<()> {
        self.set_role_impl(kind, role)
    }
}

#[cfg(test)]
mod tests;
