//! A single owner for the alternate screen, keyboard and password prompt.
//! Stream updates arrive through Show while the same session future runs.
mod editor;
mod settings;
pub(super) mod state;
pub(super) mod theme;
pub(super) mod view;

use std::io::{self, Write};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use ratatui::crossterm::{
    cursor::Show as ShowCursor,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
    },
    execute,
};
use ratatui::{DefaultTerminal, Terminal, backend::Backend};

use super::{
    Interrupt, Session, Show, Style, Term,
    session::panel::{Action, Outcome},
};
use api::screen::GuardRequest as Request;
use application::screen::ScreenGuard;
use state::State;
use theme::Theme;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn take(&self) -> String {
        let bytes = std::mem::take(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn term(&self) -> Arc<Term> {
        Arc::new(Term::new(Box::new(self.clone()), Style { color: false }))
    }
}

/// Streamed replies are replaced with stored bubbles when the turn ends.
/// Command results, errors and questions remain separate from the transcript.
#[derive(Default)]
pub struct Output {
    command: Capture,
    live: Capture,
}

impl Output {
    pub fn terms(&self) -> (Arc<Term>, Arc<Show>) {
        let show = Arc::new(Show::new(self.live.term()));
        show.follow(None);
        (self.command.term(), show)
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn restore() {
    if ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            DisableMouseCapture,
            ShowCursor
        );
        let _ = ratatui::try_restore();
    }
}

struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        restore();
    }
}

/// A system appearance change is a redraw, never a synthetic keystroke.
/// In manual or monochrome mode there is no polling while idle.
fn read(theme: &Theme, light: bool) -> io::Result<Option<Event>> {
    read_until(theme, light, None)
}

fn read_until(
    theme: &Theme,
    light: bool,
    guard: Option<&ScreenGuard>,
) -> io::Result<Option<Event>> {
    loop {
        let interval = match (theme.watching(), guard.and_then(ScreenGuard::remaining)) {
            (_, Some(d)) if d.is_zero() => return Ok(None),
            (true, deadline) => deadline
                .unwrap_or(Duration::MAX)
                .min(Duration::from_millis(250)),
            (false, Some(d)) => d.min(Duration::from_secs(1)),
            (false, None) => break,
        };
        if event::poll(interval)? {
            break;
        }

        if light != theme.light() {
            return Ok(None);
        }
    }
    event::read().map(Some)
}

/// Keep input in raw mode with the same reader, even if a password is
/// requested in the middle of switching saves. Never echo or record it.
fn secret(screen: &Mutex<Terminal<impl Backend>>, prompt: &str, theme: &Theme) -> Option<String> {
    let mut password = String::new();
    let mut screen = screen.lock().ok()?;
    loop {
        let light = theme.light();
        screen
            .draw(|frame| view::password(frame, prompt, theme))
            .ok()?;
        let Some(event) = read(theme, light).ok()? else {
            continue;
        };
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc => return None,
                KeyCode::Enter if !password.is_empty() => return Some(password),
                KeyCode::Backspace => {
                    password.pop();
                }
                KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return None;
                }
                KeyCode::Char('t') if control(key, 't') => theme.cycle(),
                KeyCode::Char(c) if !c.is_control() => password.push(c),
                _ => {}
            },
            Event::Paste(s) if !s.contains(['\n', '\r']) => password.push_str(&s),
            _ => {}
        }
    }
}

fn control(key: KeyEvent, c: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(c)
}

/// A turn may accept edits to the next draft. Other operations, including
/// opening a save, accept only cancellation and appearance changes.
pub(super) fn busy_event(
    ui: &mut State,
    event: Event,
    composing: bool,
    interrupt: &Interrupt,
) -> bool {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            if control(key, 'c') || control(key, 'd') {
                interrupt.hit();
                ui.quit |= control(key, 'd');
                return false;
            }
            if control(key, 't') {
                ui.theme.cycle();
            } else if composing {
                ui.compose(key);
            } else {
                return false;
            }
        }
        Event::Paste(text) if composing => ui.paste(&text),
        Event::Resize(..) => {}
        _ => return false,
    }
    true
}

fn update(screen: &Mutex<DefaultTerminal>, ui: &mut State) -> io::Result<()> {
    screen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .draw(|f| view::draw(f, ui))?;
    Ok(())
}

fn interaction(event: &Event) -> bool {
    matches!(event, Event::Key(k) if k.kind!=KeyEventKind::Release)
        || matches!(
            event,
            Event::Paste(_)
                | Event::Mouse(event::MouseEvent {
                    kind: MouseEventKind::Down(_)
                        | MouseEventKind::ScrollUp
                        | MouseEventKind::ScrollDown,
                    ..
                })
        )
}

fn unlock(
    session: &Session,
    screen: &Mutex<DefaultTerminal>,
    guard: &mut ScreenGuard,
    ui: &State,
) -> bool {
    let title = ui.label("unlock.title", "Enter your password", "请输入密码");
    let exit = ui.label("tui.exit", "Exit", "退出");
    let title = format!("{title}   ·   Esc {exit}");
    let mut prompt = title.clone();
    loop {
        let Some(password) = secret(screen, &prompt, &ui.theme) else {
            return false;
        };
        let error = match session.verify_screen(guard, password) {
            Ok(()) => return true,
            Err(e) if e == "wrong" => {
                ui.label("error.wrong_password", "Wrong password.", "密码不对。")
            }
            Err(e) if e == "wait" => ui.label("lock.wait", "Try again later.", "请稍后重试。"),
            _ => ui.label(
                "lock.failed",
                "Cannot verify the save.",
                "暂时无法验证存档。",
            ),
        };
        prompt = format!("{error}\n{title}");
    }
}

pub async fn run(
    mut session: Session,
    output: Output,
    theme: Theme,
    corpus: String,
    person: Option<String>,
    interrupt: Arc<Interrupt>,
) -> anyhow::Result<()> {
    let _guard = Guard;
    ACTIVE.store(true, Ordering::SeqCst);
    let screen = Arc::new(Mutex::new(ratatui::try_init()?));
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        previous(info);
    }));
    execute!(io::stdout(), EnableBracketedPaste, EnableMouseCapture)?;
    // Lock only while drawing or reading a password. No frame lock spans
    // an await, and the secret reader runs synchronously on this same task.
    let prompts = screen.clone();
    let prompt_theme = theme.clone();
    let (names, completions) = session.screen_setup(Box::new(move |prompt| {
        secret(&prompts, prompt, &prompt_theme)
    }));
    let mut ui = State::new(corpus, names, completions, theme);
    let mut guard = session.screen_guard();
    session.bind_screen(&mut guard)?;
    let mut next = Some(Action::Start(person));
    while !ui.quit {
        if let Some(minutes) = ui.interval.take() {
            let saved = guard.run(Request::Idle { minutes }, None).is_ok();
            ui.saved_interval(minutes, saved);
        }
        guard
            .run(
                if std::mem::take(&mut ui.lock_now) {
                    Request::Lock
                } else {
                    Request::Status
                },
                None,
            )
            .expect("status cannot fail");
        if guard.is_locked() && !unlock(&session, &screen, &mut guard, &ui) {
            break;
        }
        if let Some(action) = next.take() {
            ui.busy = true;
            ui.offset = 0;
            ui.suggestions = None;
            interrupt.clear();
            let composing = match &action {
                Action::Input(line) | Action::Reply(_, line)
                    if !line.starts_with('/')
                        && ui.panel.current.is_some()
                        && ui.panel.question.is_none()
                        && !ui.panel.picking =>
                {
                    ui.stream = format!("{}   {}\n\n", ui.panel.user, line);
                    true
                }
                _ => false,
            };
            let outcome = {
                let mut redraw = true;
                let mut light = ui.theme.light();
                let work = session.perform(&action);
                tokio::pin!(work);
                loop {
                    tokio::select! {
                        outcome = &mut work => break outcome,
                        _ = tokio::time::sleep(Duration::from_millis(40)) => {
                            let delta = output.live.take();
                            redraw |= !delta.is_empty() || light != ui.theme.light();
                            ui.stream.push_str(&editor::clean(&delta));
                            let was_locked = guard.is_locked();
                            let _=guard.run(Request::Status,None);
                            while event::poll(Duration::ZERO)? {
                                let input=event::read()?;
                                if matches!(input,Event::Key(k) if control(k,'l')) {
                                    let _=guard.run(Request::Lock,None);
                                }
                                if interaction(&input) { let _=guard.run(Request::Activity,None); }
                                if guard.is_locked() {
                                    if matches!(input,Event::Key(k) if control(k,'c') || control(k,'d')) {interrupt.hit();}
                                    redraw |= matches!(input,Event::Resize(..));
                                    continue;
                                }
                                redraw |= busy_event(&mut ui, input, composing, &interrupt);
                            }
                            if guard.is_locked() {
                                if !was_locked || redraw {
                                    screen.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .draw(|f| view::password(f,&ui.label("tui.locked","Locked  ·  Ctrl C to cancel the active task","已锁定  ·  Ctrl C 取消当前任务"), &ui.theme))?;
                                    redraw=false;
                                }
                                continue;
                            }
                            if redraw {
                                light = ui.theme.light();
                                update(&screen,&mut ui)?;
                                redraw = false;
                            }
                        }
                    }
                }
            };
            if matches!(outcome, Outcome::Quit) || ui.quit {
                break;
            }
            session.bind_screen(&mut guard)?;
            let panel = session.panel().await;
            output.live.take();
            let mut text = output.command.take();
            if matches!(&action, Action::Input(line) if line == "/help")
                && !ui.panel.picking
                && ui.panel.question.is_none()
            {
                text = format!("{}\n\n{}", ui.shortcuts(), text);
            }
            ui.finish(panel, outcome, text, session.take_prefill());
            // A source can disappear or be disabled while another draft is
            // open. Recheck on a session change, never on each keystroke.
            if let Some(source) = ui.forward()
                && session.check_forward(source) == Err(api::ApiError::NotFound)
            {
                ui.expire_forward();
            }
            continue;
        }
        let status = guard.status();
        ui.protected = status.enabled;
        ui.minutes = status.minutes;
        let light = ui.theme.light();
        update(&screen, &mut ui)?;
        // In a collapsed window, only exit and resize are safe. In particular
        // an invisible draft or confirmation must not be submitted.
        let collapsed = ui.collapsed;
        let in_settings = ui.settings.is_some();
        while let Some(event) = read_until(&ui.theme, light, Some(&guard))? {
            if interaction(&event) {
                let _ = guard.run(Request::Activity, None);
                if guard.is_locked() {
                    break;
                }
            }
            match event {
                Event::Resize(..) => break,
                Event::Key(key) if collapsed && control(key, 'd') => return Ok(()),
                _ if collapsed => continue,
                Event::Key(key) if key.kind != KeyEventKind::Release => next = ui.key(key),
                Event::Paste(text) => ui.paste(&text),
                Event::Mouse(m)
                    if matches!(
                        m.kind,
                        MouseEventKind::Down(_)
                            | MouseEventKind::ScrollDown
                            | MouseEventKind::ScrollUp
                    ) =>
                {
                    next = ui.mouse(m)
                }
                _ => continue,
            }
            break;
        }
        if !in_settings && ui.settings.is_some() {
            ui.preferences = session.preferences().await;
            ui.open_settings();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect};

    #[test]
    fn password_reader_aborts_before_input_when_the_display_cannot_draw() {
        let backend = CrosstermBackend::new(io::Cursor::new(&mut [][..]));
        let screen = Terminal::with_options(
            backend,
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 36, 12)),
            },
        )
        .unwrap();
        let theme = Theme::new(None, true, false);
        assert_eq!(secret(&Mutex::new(screen), "Password", &theme), None);
    }
}
