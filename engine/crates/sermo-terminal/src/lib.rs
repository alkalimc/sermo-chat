//! Maintainer surface for a corpus.
//!
//!   inspect    what does this corpus contain, and what does it require of a reader
//!   search     run the pipeline and show what came back
//!   people     who, by their own units, knows about a topic
//!   evaluate   score retrieval against the structural benchmark, per family and per stratum
//!   calibrate  fit the confidence bands on a slice of that benchmark
//!   bench      measure latency and resident memory on this machine
//!   leaks      run the memory-visibility leak checks on a synthetic world and count failures
//!   chat       talk to the corpus's persons from the terminal
//!
//! `bench` is a measurement wearing a CLI: latency and resident memory are budgets that
//! cannot be settled on paper.

mod chat;
use anyhow::Context;
use anyhow::Result;
use retrieval_cli::Host;
use std::path::Path;
use std::path::PathBuf;

/// Terminal commands exposed by the unified Sermo launcher.
#[derive(clap::Args)]
pub struct Terminal {
    /// Path to the corpus. Defaults to $SERMO_FOLIO.
    #[arg(long, short, global = true)]
    folio: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Open the terminal messenger or browse the corpus offline.
    #[command(long_flag = "tui")]
    Chat(chat::Args),
    /// Locate the application settings without opening a save.
    Config {
        #[arg(long)]
        home: Option<PathBuf>,
        /// Create a documented file if it does not exist.
        #[arg(long)]
        init: bool,
        /// Validate the settings offline.
        #[arg(long)]
        check: bool,
        /// Print the annotated template, never your own data.
        #[arg(long)]
        example: bool,
    },
    /// Run the world crate's memory-visibility leak checks on a synthetic world and count
    /// the failing ones. Exits non-zero when any fails.
    Leaks {
        /// Write the count as JSON here.
        #[arg(long)]
        json: Option<PathBuf>,
    },
    #[command(flatten)]
    Retrieval(retrieval_cli::Command),
}

impl Terminal {
    pub fn is_empty(&self) -> bool {
        self.command.is_none() && self.folio.is_none()
    }

    /// With no subcommand, start the same session as an explicit `chat`.
    pub fn run(self, name: &'static str) -> Result<()> {
        #[cfg(windows)]
        retrieval_cli::console();
        let command = match self.command {
            None => return chat::run(self.folio, chat::Args::default()),
            Some(Command::Chat(args)) => return chat::run(self.folio, args),
            Some(Command::Config {
                home,
                init,
                check,
                example,
            }) => {
                let template = include_str!("settings.example.toml");
                if example {
                    print!("{template}");
                    return Ok(());
                }
                use application::home::Home;
                let home = home.map_or_else(Home::from_env, Home::new);
                let path = home.params();
                println!("{}", path.display());
                if init {
                    home.import_settings()?;
                    match std::fs::File::create_new(&path) {
                        Ok(mut file) => std::io::Write::write_all(&mut file, template.as_bytes())?,
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                        Err(e) => return Err(e.into()),
                    }
                }
                if check {
                    anyhow::ensure!(path.is_file(), "missing settings.toml, run config --init");
                    runtime::check_settings(&home).map_err(|e| anyhow::anyhow!("{e:?}"))?;
                    println!("OK");
                }
                return Ok(());
            }
            Some(Command::Leaks { json }) => return leaks(json.as_deref()),
            Some(Command::Retrieval(command)) => command,
        };
        retrieval_cli::run(
            command,
            self.folio,
            Host {
                name,
                folio_env: "SERMO_FOLIO",
                suite_env: "SERMO_SUITE",
            },
        )
    }
}

fn leaks(json_out: Option<&Path>) -> Result<()> {
    let outcomes = application::leakcheck::run();
    for o in &outcomes {
        match &o.failure {
            None => println!("ok    {}", o.point),
            Some(why) => println!("FAIL  {}: {why}", o.point),
        }
    }
    let failing = application::leakcheck::leaks(&outcomes);
    println!(
        "\nvisibility.leaks {failing} of {} checks failing",
        outcomes.len()
    );
    if let Some(out) = json_out {
        let payload = serde_json::json!({ "keys": { "visibility.leaks": failing } });
        std::fs::write(out, serde_json::to_string_pretty(&payload)? + "\n")
            .with_context(|| format!("writing {}", out.display()))?;
    }
    anyhow::ensure!(failing == 0, "{failing} leak check(s) failing");
    Ok(())
}

pub use retrieval_cli::release_label;
