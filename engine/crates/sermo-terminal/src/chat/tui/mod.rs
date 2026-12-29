//! A single owner for the alternate screen, keyboard and password prompt.
//! Stream updates arrive through Show while the same session future runs.
mod editor;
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
    while theme.watching() && !event::poll(Duration::from_millis(250))? {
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
                KeyCode::Enter => return (!password.is_empty()).then_some(password),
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
    let mut next = Some(Action::Start(person));
    while !ui.quit {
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
                            while event::poll(Duration::ZERO)? {
                                redraw |= busy_event(&mut ui, event::read()?, composing, &interrupt);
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
        }
        let light = ui.theme.light();
        update(&screen, &mut ui)?;
        // In a collapsed window, only exit and resize are safe. In particular
        // an invisible draft or confirmation must not be submitted.
        let collapsed = ui.collapsed;
        while let Some(event) = read(&ui.theme, light)? {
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
