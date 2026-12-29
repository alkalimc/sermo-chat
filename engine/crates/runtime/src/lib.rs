//! Compose the application, background turns and system services for both clients.
//! The application owns the selected save. All event sources share one tracked sink.

use std::path::PathBuf;
use std::sync::Arc;

use agent_bridge::{AgentParams, BridgeParts, Config};
use api::{ApiError, ApiResult, port::Sink};
use application::{
    Engine, Ports,
    home::Home,
    params::Params,
    tracking::{Seen, Tracking},
};
pub use model_service::Services;

pub use agent_bridge::{AgentBridge, Frontend, diag};

/// Apply device policy to notification candidates from either interface.
struct DeviceEvents {
    engine: std::sync::OnceLock<std::sync::Weak<Engine>>,
    inner: Arc<dyn Sink>,
}

impl Sink for DeviceEvents {
    fn emit(&self, event: api::port::Event) {
        if let api::port::Event::Notification(note) = &event
            && !self
                .engine
                .get()
                .and_then(std::sync::Weak::upgrade)
                .is_some_and(|engine| engine.may_notify_channel(&note.channel).unwrap_or(false))
        {
            return;
        }
        self.inner.emit(event);
    }
}

/// Everything a front end holds: the engine it issues commands to, and, when a corpus is
/// open, the bridge that runs the model-driven work behind it.
pub struct Runtime {
    pub engine: Arc<Engine>,
    pub bridge: Option<Arc<AgentBridge>>,
}

/// What differs between front ends and tests: the byte transport, where keys come from and
/// where background failures go.
#[derive(Default)]
pub struct Options {
    /// Supply a complete alternate backend. Settings and sessions must use
    /// the same account store and transport. None selects the system services.
    pub services: Option<Services>,
    /// Collect background failures instead of printing them.
    pub quiet: bool,
    /// Which front end this is; the host explains only that one's operations.
    pub frontend: Frontend,
    /// A foreground corpus switch stages the runtime with no save selected.
    pub prepared: Option<application::corpus::Selection>,
    pub prepare_corpus: Option<application::engine::PrepareCorpus>,
    /// Password for an ordinary reopen of the same save, never a corpus switch.
    pub password: Option<application::engine::ReopenPassword>,
    /// Restart the client when moving home or without a live corpus handoff.
    pub restart: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The system's file dialog for a corpus, where the front end has one.
    pub choose_file: Option<application::engine::ChooseFile>,
    /// The system's folder dialog, where the front end has one.
    pub choose_folder: Option<application::engine::ChooseFile>,
    /// Opens a web address in the system browser, where the front end can.
    pub open_url: Option<application::engine::OpenUrl>,
}

impl Runtime {
    pub fn open(
        home: Home,
        folio: Option<PathBuf>,
        sink: Arc<dyn Sink>,
        options: Options,
    ) -> ApiResult<Self> {
        home.import_settings().map_err(|e| ApiError::Io {
            detail: e.to_string(),
        })?;
        validate_device(&home)?;
        let staging = options.prepared.is_some();
        let (params, agent_params) = configuration(&home, staging || folio.is_some())?;
        let services = match options.services {
            Some(services) => services,
            None => model_service::connect_with_logs(None, &home.network(), Some(home.logs()))?,
        };
        let plugins = Arc::new(plugin::Host::for_home(
            home.root().to_owned(),
            api::VERSION,
            matches!(options.frontend, Frontend::Terminal),
        ));
        let seen = Arc::new(Seen::default());
        let delivery = Arc::new(DeviceEvents {
            engine: Default::default(),
            inner: sink,
        });
        let sink: Arc<dyn Sink> = Arc::new(Tracking {
            inner: delivery.clone(),
            seen: seen.clone(),
        });
        let mut ports = Ports {
            llm: services.llm,
            keys: services.keys,
            net: services.net,
            sink: sink.clone(),
            seen,
            prepare_corpus: options.prepare_corpus,
            restart: options.restart.unwrap_or_else(|| Arc::new(|| {})),
            choose_file: options.choose_file,
            choose_folder: options.choose_folder,
            open_url: options.open_url,
            plugins: plugins.clone(),
            ..Ports::default()
        };
        home.create().map_err(|e| ApiError::Io {
            detail: e.to_string(),
        })?;
        let selection = options.prepared.unwrap_or_else(|| {
            application::corpus::Selection::open(
                folio.as_deref(),
                params.retrieve.clone(),
                &home.prompts(),
            )
        });
        let bridge = selection.agent_source().map(|open_corpus| {
            let (controls, port) = AgentBridge::connect(BridgeParts {
                schedule: Some(Arc::new({
                    let home = home.clone();
                    let default = params.world.seed.quiet_hours.clone();
                    move || home.schedule(&default)
                })),
                open_corpus: Arc::new(open_corpus),
                config: Config {
                    frontend: options.frontend,
                    world: params.world.clone(),
                    find_people: params.find_people.clone(),
                    agent: agent_params,
                    logs: home.logs(),
                },
                models: services.client,
                sink,
                clock: ports.clock.clone(),
                quiet: options.quiet,
                plugins: Some(plugins.clone()),
            });
            ports.agent = port;
            controls
        });
        let engine = Arc::new(Engine::open_configured(
            home,
            selection,
            ports,
            options.password,
            params,
        )?);
        delivery
            .engine
            .set(Arc::downgrade(&engine))
            .expect("new sink");
        plugins.attach(Arc::<Engine>::downgrade(&engine));
        if !staging {
            engine.start_plugins();
        }
        Ok(Self { engine, bridge })
    }
}

/// Validate without opening a save, a model connection or the keychain.
pub fn check_settings(home: &Home) -> ApiResult<()> {
    validate_device(home)?;
    configuration(home, true).map(|_| ())
}

fn validate_device(home: &Home) -> ApiResult<()> {
    application::engine::check_settings(home)?;
    plugin::Host::validate_settings(home.root()).map_err(|e| ApiError::Io {
        detail: e.to_string(),
    })
}
fn configuration(home: &Home, with_agent: bool) -> ApiResult<(Params, AgentParams)> {
    let path = home.params();
    if with_agent {
        Params::load_with(&path)
    } else {
        Params::load(&path).map(|p| (p, AgentParams::default()))
    }
    .map_err(|detail| ApiError::Io { detail })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_with(tag: &str, params: Option<&str>) -> Home {
        let root = std::env::temp_dir().join(format!("sermo-bridge-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Home::new(root);
        home.create().unwrap();
        if let Some(text) = params {
            std::fs::write(home.params(), text).unwrap();
        }
        home
    }

    #[test]
    fn the_agents_parameters_follow_the_file_and_a_bad_one_is_an_error() {
        let absent = home_with("absent", None);
        assert_eq!(configuration(&absent, true).unwrap().1, Default::default());

        // Keys of other crates' groups sit in the same file.
        let mixed = home_with(
            "mixed",
            Some("[roll]\nk = 100.0\n[media]\ncache_gb = 0.5\n[cost]\nw = 3.0\nc = 0.75\n"),
        );
        let (app, agent) = configuration(&mixed, true).unwrap();
        assert_eq!(app.media.cache_gb, 0.5);
        assert_eq!(agent.roll.k, 100.0);
        assert_eq!(agent.cost.w, 3.0);
        assert_eq!(app.world.cost.c, 0.75);

        let bad = home_with("bad", Some("[roll]\nk = \"many\"\n"));
        assert!(matches!(
            configuration(&bad, true),
            Err(ApiError::Io { .. })
        ));
        assert!(configuration(&bad, false).is_ok());
        for h in [absent, mixed, bad] {
            std::fs::remove_dir_all(h.root()).unwrap();
        }
    }
}
