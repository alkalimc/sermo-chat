//! A machine-local appearance preference, independent of the active save.
//! System detection never reads stdin or sends a query to the terminal. Its
//! only input from the terminal is the background hint inherited at launch.
mod colors;
use application::{Engine, home::Home};
use serde_json::Value;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, Sender},
};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Choice {
    #[default]
    System,
    Light,
    Dark,
}

impl Choice {
    fn save(self, dir: &Path) -> io::Result<()> {
        let value = match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        };
        application::home::Home::new(dir).set_theme(value)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Tones {
    pub ink: u32,
    pub bg: u32,
    pub panel: u32,
    pub field: u32,
    pub muted: u32,
    pub accent: u32,
    pub accent_fill: u32,
    pub accent_ink: u32,
    pub own: u32,
    pub other: u32,
    pub stamp_own: u32,
    pub danger: u32,
    pub warn: u32,
    pub band: u32,
}

impl Tones {
    fn from_settings(prefs: &Value, light: bool) -> Self {
        let (mut tones, key) = if light {
            match prefs["lightPreset"].as_str() {
                Some("day") => (colors::DAY, "dayAccent"),
                _ => (colors::CLASSIC, "classicAccent"),
            }
        } else {
            match prefs["darkPreset"].as_str() {
                Some("tinted") => (colors::TINTED, "tintedAccent"),
                _ => (colors::NIGHT, "nightAccent"),
            }
        };
        let accent = prefs[key].as_str().or_else(|| prefs["accent"].as_str());
        if let Some(&(_, dark, day, fill)) = colors::ACCENTS
            .iter()
            .find(|(name, ..)| Some(*name) == accent)
        {
            tones.accent = if light { day } else { dark };
            tones.accent_fill = fill;
        }
        tones
    }
}

/// Shared by setup, the main screen and the non-echoing password reader.
#[derive(Clone)]
pub struct Theme {
    pub color: bool,
    pub compact: bool,
    light_tones: Tones,
    dark_tones: Tones,
    config: Option<PathBuf>,
    choice: Arc<Mutex<Choice>>,
    system_light: Arc<AtomicBool>,
    watcher: Option<Sender<Choice>>,
}

impl Theme {
    pub fn detect(root: PathBuf) -> Self {
        let hint = std::env::var("COLORFGBG").ok().and_then(|s| background(&s));
        let mut theme = Self::new(
            Some(root),
            super::Style::detect().color,
            hint.unwrap_or(false),
        );
        if theme.color {
            theme.watch(system_light, Duration::from_secs(5));
        }
        theme
    }

    pub fn new(config: Option<PathBuf>, color: bool, light: bool) -> Self {
        let device = config
            .as_deref()
            .and_then(|dir| Engine::presentation(&Home::new(dir)).ok())
            .unwrap_or_default();
        let choice = match device["theme"].as_str() {
            Some("dark") => Choice::Dark,
            Some("light") => Choice::Light,
            _ => Choice::System,
        };
        let prefs = &device["appearance"];
        Self {
            config,
            color,
            compact: prefs["compact"] == true,
            light_tones: Tones::from_settings(prefs, true),
            dark_tones: Tones::from_settings(prefs, false),
            choice: Arc::new(Mutex::new(choice)),
            system_light: Arc::new(AtomicBool::new(light)),
            watcher: None,
        }
    }

    pub(super) fn tones(&self) -> Tones {
        if self.light() {
            self.light_tones
        } else {
            self.dark_tones
        }
    }

    pub fn toggle_compact(&mut self) -> bool {
        if let Some(dir) = &self.config
            && Engine::patch_appearance(
                &Home::new(dir),
                &serde_json::json!({ "compact": !self.compact }),
            )
            .is_err()
        {
            return false;
        }
        self.compact = !self.compact;
        true
    }

    pub fn choice(&self) -> Choice {
        *self
            .choice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn light(&self) -> bool {
        match self.choice() {
            Choice::System => self.system_light.load(Ordering::Relaxed),
            Choice::Light => true,
            Choice::Dark => false,
        }
    }

    pub fn cycle(&self) {
        if !self.color {
            return;
        }
        let next = match self.choice() {
            Choice::System => Choice::Light,
            Choice::Light => Choice::Dark,
            Choice::Dark => Choice::System,
        };
        self.set(next);
    }

    pub fn set(&self, next: Choice) {
        if !self.color || self.choice() == next {
            return;
        }
        *self
            .choice
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
        if let Some(watcher) = &self.watcher {
            let _ = watcher.send(next);
        }
        if let Some(dir) = &self.config {
            // A read-only config directory still allows a session override.
            let _ = next.save(dir);
        }
    }

    pub fn watching(&self) -> bool {
        self.watcher.is_some() && self.choice() == Choice::System
    }

    pub(in crate::chat) fn watch(
        &mut self,
        detect: impl Fn() -> Option<bool> + Send + 'static,
        interval: Duration,
    ) {
        let (tx, rx) = mpsc::channel();
        let light = self.system_light.clone();
        let choice = self.choice();
        self.watcher = thread::Builder::new()
            .name("sermo-theme".into())
            .spawn(move || {
                monitor(rx, choice, &light, &detect, interval);
            })
            .ok()
            .map(|_| tx);
    }
}

// Dropping the last screen wakes the watcher. Manual modes suspend probes.
fn monitor(
    updates: Receiver<Choice>,
    mut choice: Choice,
    light: &AtomicBool,
    detect: &dyn Fn() -> Option<bool>,
    interval: Duration,
) {
    loop {
        if choice == Choice::System {
            if let Some(value) = detect() {
                light.store(value, Ordering::Relaxed);
            }
            match updates.recv_timeout(interval) {
                Ok(next) => choice = next,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else if let Ok(next) = updates.recv() {
            choice = next;
        } else {
            return;
        }
    }
}

// COLORFGBG may include a middle "default" field. Ignore unknown palettes.
fn background(hint: &str) -> Option<bool> {
    let (_, bg) = hint.rsplit_once(';')?;
    match bg.trim().parse::<u8>().ok()? {
        0..=6 | 8 | 232..=243 => Some(false),
        7 | 9..=15 | 244..=255 => Some(true),
        // The xterm colour cube has six levels per channel.
        n => {
            let n = n - 16;
            Some(
                299 * u16::from(n / 36) + 587 * u16::from(n / 6 % 6) + 114 * u16::from(n % 6)
                    >= 2500,
            )
        }
    }
}

fn system_light() -> Option<bool> {
    let platform = std::env::consts::OS;
    let root = std::env::var_os("SystemRoot").map(PathBuf::from);
    let mut cmd = command(platform, root.as_deref())?;
    let out = run(&mut cmd, Duration::from_millis(500))?;
    parse(
        platform,
        out.status.success(),
        &String::from_utf8_lossy(&out.stdout),
        &String::from_utf8_lossy(&out.stderr),
    )
}

fn command(platform: &str, system_root: Option<&Path>) -> Option<Command> {
    Some(match platform {
        "macos" => {
            let mut cmd = Command::new("/usr/bin/defaults");
            cmd.args(["read", "-g", "AppleInterfaceStyle"]);
            cmd
        }
        "windows" => {
            let mut cmd = Command::new(system_root?.join("System32/reg.exe"));
            cmd.args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                "/v",
                "AppsUseLightTheme",
            ]);
            cmd
        }
        "linux" => {
            let mut cmd = Command::new("/usr/bin/gsettings");
            cmd.args(["get", "org.gnome.desktop.interface", "color-scheme"]);
            cmd
        }
        _ => return None,
    })
}

fn run(cmd: &mut Command, timeout: Duration) -> Option<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn parse(os: &str, success: bool, stdout: &str, stderr: &str) -> Option<bool> {
    // macOS removes AppleInterfaceStyle when switching back to Light.
    if !success {
        return (os == "macos"
            && stderr.contains("AppleInterfaceStyle")
            && stderr.contains("does not exist"))
        .then_some(true);
    }
    match (os, stdout.trim()) {
        ("macos", "Dark") | ("linux", "'prefer-dark'") => Some(false),
        ("macos", "Light") | ("linux", "'prefer-light'") => Some(true),
        ("windows", text) => match text.split_whitespace().last()? {
            "0x0" => Some(false),
            "0x1" => Some(true),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_hint_handles_ansi_indices_and_ignores_invalid_values() {
        for bg in ["15;0", "0;default;8", "15;16", "15;235"] {
            assert_eq!(background(bg), Some(false), "{bg}");
        }
        for bg in ["0;7", "0;default;15", "0;231", "0;250"] {
            assert_eq!(background(bg), Some(true), "{bg}");
        }
        for bg in ["", "15", "15;", "0;default", "0;999", "0;-1"] {
            assert_eq!(background(bg), None, "{bg}");
        }
    }

    #[test]
    fn desktop_queries_and_answers_are_platform_specific() {
        for (os, key, dark, light) in [
            ("macos", "AppleInterfaceStyle", "Dark\n", "Light\n"),
            (
                "windows",
                "AppsUseLightTheme",
                "REG_DWORD 0x0\r\n",
                "REG_DWORD 0x1\r\n",
            ),
            ("linux", "color-scheme", "'prefer-dark'", "'prefer-light'"),
        ] {
            let cmd = command(os, Some(Path::new("Windows"))).unwrap();
            assert_eq!(cmd.get_args().last().unwrap(), key);
            assert_eq!(parse(os, true, dark, ""), Some(false));
            assert_eq!(parse(os, true, light, ""), Some(true));
            assert_eq!(parse(os, true, "unknown", ""), None);
            assert_eq!(parse(os, false, light, "failed"), None);
        }
        assert!(command("unknown", None).is_none());
        assert!(command("windows", None).is_none());
        assert_eq!(parse("windows", true, "", ""), None);
        assert_eq!(
            parse(
                "macos",
                false,
                "",
                "(kCFPreferencesAnyApplication, AppleInterfaceStyle) does not exist"
            ),
            Some(true)
        );
    }

    #[cfg(unix)]
    #[test]
    fn probes_have_no_terminal_input_and_a_hung_process_is_reaped() {
        let mut cat = Command::new("/bin/cat");
        assert!(
            run(&mut cat, Duration::from_secs(2))
                .unwrap()
                .stdout
                .is_empty()
        );
        let mut sleep = Command::new("/bin/sleep");
        assert!(run(sleep.arg("10"), Duration::ZERO).is_none());
        assert!(run(&mut Command::new("/nonexistent/sermo"), Duration::ZERO).is_none());
    }

    #[test]
    fn live_appearance_overrides_the_initial_hint_only_in_system_mode() {
        let mut theme = Theme::new(None, true, false);
        let (send, recv) = mpsc::channel();
        theme.watch(move || recv.recv().ok(), Duration::from_millis(10));
        let wait = |light| {
            let start = Instant::now();
            while theme.light() != light {
                assert!(start.elapsed() < Duration::from_secs(2));
                thread::sleep(Duration::from_millis(2));
            }
        };
        assert!(theme.watching());
        send.send(true).unwrap();
        wait(true);
        send.send(false).unwrap();
        wait(false);
        theme.cycle();
        assert!(!theme.watching() && theme.light());
        theme.cycle();
        assert!(!theme.light());
        theme.cycle();
        send.send(true).unwrap();
        wait(true);
        drop(send);
    }

    #[test]
    fn the_last_display_disconnects_a_suspended_or_idle_watcher() {
        for choice in [Choice::Light, Choice::System] {
            let (tx, rx) = mpsc::channel();
            drop(tx);
            monitor(
                rx,
                choice,
                &AtomicBool::default(),
                &|| None,
                Duration::from_secs(60),
            );
        }
    }
}
