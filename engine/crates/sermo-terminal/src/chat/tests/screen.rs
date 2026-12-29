//! Drive the same full-screen actions over the scripted engine and a buffer
//! backend. No TTY, real save or API keys are needed.
use super::super::{
    session::panel::{Action, Bubble, Outcome, Panel, Row},
    tui::{
        state::{Mode, State},
        theme::{Choice, Theme},
        view,
    },
};
use super::*;
use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::Buffer,
    crossterm::event::{
        KeyCode as K, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    style::{Color, Modifier},
};

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(K::Char(c), KeyModifiers::CONTROL)
}

fn screen(r: &mut Rig) -> State {
    let (names, completions) = r
        .session
        .screen_setup(Box::new(|_| panic!("unexpected password prompt")));
    State::new(
        "demo".into(),
        names,
        completions,
        Theme::new(Some(r._home.0.join("test-config")), true, false),
    )
}

async fn submit(r: &mut Rig, ui: &mut State, action: Action) {
    let outcome = r.session.perform(&action).await;
    ui.finish(
        r.session.panel().await,
        outcome,
        r.out.take(),
        r.session.take_prefill(),
    );
}

fn render(ui: &mut State, width: u16, height: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| view::draw(f, ui)).unwrap();
    term.backend().buffer().clone()
}

fn frame(ui: &mut State, width: u16, height: u16) -> String {
    let buf = render(ui, width, height);
    buf.content
        .chunks(width.into())
        .map(|line| {
            use unicode_width::UnicodeWidthStr;
            // TestBackend retains the padding cells of wide glyphs.
            let mut text = String::new();
            let mut x = 0;
            while x < line.len() {
                let glyph = line[x].symbol();
                text.push_str(glyph);
                x += glyph.width().max(1);
            }
            text
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn drafts_and_recall_follow_the_channel_but_never_another_save() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    ui.paste("one\r\n二");
    assert_eq!(ui.editor().text, "one\n二");
    assert_eq!(ui.key(K::Enter.into()), None);
    let send = ui.key(ctrl('s')).unwrap();
    assert_eq!(send, Action::Input("one\n二\n".into()));
    submit(&mut r, &mut ui, send).await;
    assert_eq!(ui.panel.history.len(), 1);
    ui.paste("still typing");
    submit(&mut r, &mut ui, Action::Person("ann".into())).await;
    assert!(ui.editor().text.is_empty());
    ui.paste("private");
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    assert_eq!(ui.editor().text, "still typing");
    ui.key(K::Up.into());
    assert_eq!(ui.editor().text, "one\n二\n");
    ui.key(K::Down.into());
    assert_eq!(ui.editor().text, "still typing");
    submit(&mut r, &mut ui, Action::Input("/logout".into())).await;
    assert!(ui.panel.picking && ui.editor().text.is_empty());
    submit(&mut r, &mut ui, Action::Input("new another".into())).await;
    submit(&mut r, &mut ui, Action::Person("ann".into())).await;
    ui.key(K::Up.into());
    assert!(ui.editor().text.is_empty());
    assert!(ui.panel.history.is_empty());
}

#[tokio::test]
async fn search_read_back_and_switch_scope_leave_drafts_alone() {
    let mut r = rig().await;
    r.session.set_no_model(true);
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Start(None)).await;
    ui.paste("jasmine");
    let search = ui.key(K::Enter.into()).unwrap();
    assert!(matches!(
        search,
        Action::Search {
            messages: false,
            ..
        }
    ));
    submit(&mut r, &mut ui, search).await;
    assert!(frame(&mut ui, 80, 24).contains("Tea page"));
    let read = ui.key(K::Enter.into()).unwrap();
    submit(&mut r, &mut ui, read).await;
    assert!(ui.result.contains("cooler water"));
    ui.key(K::Esc.into());
    assert_eq!(ui.menu.as_ref().unwrap().query.text, "jasmine");
    ui.key(K::Esc.into());
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    submit(&mut r, &mut ui, Action::Input("important note".into())).await;
    ui.paste("hold");
    ui.key(ctrl('f'));
    ui.key(K::Tab.into());
    ui.paste("important");
    let search = ui.key(K::Enter.into()).unwrap();
    submit(&mut r, &mut ui, search).await;
    let hit = ui.key(K::Enter.into()).unwrap();
    assert!(matches!(hit, Action::Match(..)));
    submit(&mut r, &mut ui, hit).await;
    let text = frame(&mut ui, 80, 24);
    assert!(text.contains("important note") && ui.highlight.is_some());
    ui.key(K::Esc.into());
    assert_eq!(ui.menu.as_ref().unwrap().query.text, "important");
    ui.key(K::Esc.into());
    assert_eq!(ui.editor().text, "hold");
    assert!(r.script.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn scripted_replies_become_bubbles_and_hidden_messages_stay_unread() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Person("ann".into())).await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("(smiles)\nTea time [#u1]"));
    submit(&mut r, &mut ui, Action::Input("hello".into())).await;
    let reply = ui.panel.history.last().unwrap();
    assert!(!reply.own);
    assert!(reply.lines.contains(&(true, "smiles".into())));
    assert!(reply.lines.contains(&(false, "Tea time".into())));
    assert_eq!(unread_of(&r, "ann").await, 0);
    let ann = ui.panel.current.clone().unwrap();
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    {
        let world = world::World::open(Home::new(&r._home.0).world().unwrap()).unwrap();
        world::message::append(
            &world,
            world::ChannelId(ann.0.parse().unwrap()),
            &world::Actor::Person("ann".into()),
            "Come back soon",
            None,
            None,
            9999,
        )
        .unwrap();
    }
    use api::port::Sink;
    let message = r
        .engine
        .history(ann.clone(), None, 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    r.show
        .emit(api::port::Event::MessageAdded(api::events::MessageAdded {
            message,
        }));
    submit(&mut r, &mut ui, Action::Input("/stats".into())).await;
    assert!(!ui.result.contains("Come back soon"));
    assert_eq!(unread_of(&r, "ann").await, 1);
    submit(&mut r, &mut ui, Action::Open(ann)).await;
    assert_eq!(unread_of(&r, "ann").await, 0);
    assert!(frame(&mut ui, 90, 24).contains("Come back soon"));
}

#[tokio::test]
async fn navigation_and_completion_never_answer_a_confirmation() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    ui.paste("/ta");
    ui.key(K::Tab.into());
    assert_eq!(ui.editor().text, "/talk");
    ui.key(ctrl('c'));
    ui.paste("/");
    ui.key(K::Tab.into());
    assert!(ui.suggestions.is_some());
    ui.key(K::Down.into());
    assert_eq!(ui.key(K::Enter.into()), None);
    assert_eq!(ui.editor().text, "/talk");
    let panel = Panel {
        question: Some("Delete?".into()),
        ..Panel::default()
    };
    ui.finish(panel, Outcome::Done, String::new(), None);
    ui.paste("yes");
    ui.key(ctrl('p'));
    ui.key(K::Up.into());
    assert!(ui.menu.is_none() && ui.editor().text.is_empty());
    assert_eq!(ui.key(K::Esc.into()), Some(Action::Input(String::new())));
    ui.finish(Panel::default(), Outcome::Done, String::new(), None);
    assert_eq!(ui.editor().text, "/talk");
}

#[tokio::test]
async fn responsive_frames_keep_focus_and_mouse_targets_after_filtering() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    ui.paste("漢字👩‍💻\u{1b}[2J");
    assert!(!ui.editor().text.contains('\u{1b}'));
    for (w, h) in [
        (1, 1),
        (26, 8),
        (28, 9),
        (47, 13),
        (79, 24),
        (80, 24),
        (140, 40),
    ] {
        let text = frame(&mut ui, w, h);
        if w >= 28 {
            assert!(text.contains("漢字"));
        }
        assert_eq!(text.contains("Ctrl B"), w >= 80);
    }
    let roster = ui.key(ctrl('p')).unwrap();
    submit(&mut r, &mut ui, roster).await;
    ui.paste("ann");
    assert_eq!(ui.menu.as_ref().unwrap().mode, Mode::People);
    ui.theme.color = false;
    let text = frame(&mut ui, 50, 15);
    assert!(text.contains("ann") && !text.contains("漢字"));
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 10,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert_eq!(ui.mouse(click), Some(Action::Person("ann".into())));
}

#[tokio::test]
async fn history_scroll_uses_the_bottom_and_long_command_results_use_the_top() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    for n in 0..6 {
        submit(&mut r, &mut ui, Action::Input(format!("note {n}"))).await;
    }
    ui.result = "saved".into();
    assert!(frame(&mut ui, 58, 12).contains("note 5"));
    ui.key(K::PageUp.into());
    assert!(ui.offset > 0 && !frame(&mut ui, 58, 12).contains("note 5"));
    ui.result = (0..30).map(|n| format!("row {n}\n")).collect::<String>();
    ui.offset = 0;
    assert!(frame(&mut ui, 58, 12).contains("row 0"));
    ui.key(K::PageDown.into());
    assert!(ui.offset > 0 && !frame(&mut ui, 58, 12).contains("row 0"));
}

#[tokio::test]
async fn recent_messages_use_stable_ids_for_reply_and_favorite() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Person("ann".into())).await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("The kettle is on."));
    submit(&mut r, &mut ui, Action::Input("hello".into())).await;
    ui.paste("thank you");
    ui.key(ctrl('r'));
    ui.paste("kettle");
    let keep = ui.key(ctrl('s')).unwrap();
    assert!(matches!(keep, Action::Keep(_)));
    submit(&mut r, &mut ui, keep).await;
    assert_eq!(ui.editor().text, "thank you");
    let fav = r.engine.favorites_channel().await.unwrap();
    assert!(
        r.engine.history(fav, None, 1).await.unwrap()[0]
            .text
            .contains("kettle")
    );
    ui.key(ctrl('r'));
    ui.key(K::Enter.into());
    assert!(ui.quote().unwrap().contains("kettle"));
    let reply = ui.key(ctrl('s')).unwrap();
    assert!(matches!(reply, Action::Reply(_, _)));
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("You're welcome."));
    submit(&mut r, &mut ui, reply).await;
    assert!(
        ui.panel
            .history
            .iter()
            .any(|b| b.own && b.context.iter().any(|line| line.contains("kettle")))
    );
    assert!(ui.quote().is_none());

    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    let copy = &ui.panel.history[0];
    let original = copy.original.clone().unwrap();
    assert!(
        r.engine
            .forwarded_original(&original.channel, &copy.id, &original)
            .is_err()
    );
    ui.key(ctrl('r'));
    let jump = ui.key(KeyEvent::new(K::Enter, KeyModifiers::ALT)).unwrap();
    submit(&mut r, &mut ui, jump).await;
    assert_eq!(ui.highlight, Some(original.id));
    assert_eq!(ui.panel.current, Some(original.channel));

    ui.paste("old draft");
    submit(&mut r, &mut ui, Action::Input("/fav".into())).await;
    submit(&mut r, &mut ui, Action::Input("tea leaves".into())).await;
    submit(&mut r, &mut ui, Action::Input("/history".into())).await;
    submit(&mut r, &mut ui, Action::Input("/forward 1 ann".into())).await;
    assert!(frame(&mut ui, 28, 9).contains("kettle"));
    assert!(ui.editor().text.is_empty());
    ui.key(K::Esc.into());
    assert_eq!(ui.editor().text, "old draft");
    submit(&mut r, &mut ui, Action::Input("/forward 2,1,2 ann".into())).await;
    assert!(frame(&mut ui, 80, 24).contains("2 forwarded messages"));
    assert!(ui.forward().unwrap()[0].summary.contains("kettle"));
    let send = ui.key(ctrl('s')).unwrap();
    r.script
        .0
        .lock()
        .unwrap()
        .extend([Reply::Say("Noted."), Reply::Say("Thanks.")]);
    submit(&mut r, &mut ui, send).await;
    assert!(ui.forward().is_none());
    assert_eq!(ui.editor().text, "old draft");
    let copies = ui
        .panel
        .history
        .iter()
        .filter(|b| b.original.is_some())
        .count();
    assert_eq!(copies, 2);
}

#[tokio::test]
async fn starting_with_a_person_respects_an_explicit_library_request() {
    let mut r = rig().await;
    r.session.force_library();
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Start(Some("ann".into()))).await;
    assert!(ui.panel.library && ui.panel.current.is_some());
    ui.paste("jasmine");
    assert!(matches!(
        ui.key(K::Enter.into()),
        Some(Action::Search {
            messages: false,
            ..
        })
    ));
}

fn click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[tokio::test]
async fn theme_is_visible_clickable_and_persistent_outside_the_active_save() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    let dir = r._home.0.join("test-config");
    assert!(!dir.exists());
    let text = frame(&mut ui, 104, 28);
    assert!(text.contains("Choose a conversation") && text.contains("^T Theme · System"));
    assert!(frame(&mut ui, 28, 9).contains("^T System"));
    assert!(ui.shortcuts().contains("System → Light → Dark"));
    assert_eq!(ui.key(K::F(1).into()), Some(Action::Input("/help".into())));
    ui.paste("draft");
    assert_eq!(ui.mouse(click(22, 1)), None);
    assert_eq!(ui.theme.choice(), Choice::Light);
    assert!(frame(&mut ui, 90, 24).contains("^T Theme · Light"));
    assert_eq!(screen(&mut r).theme.choice(), Choice::Light);
    ui.key(ctrl('k'));
    ui.paste("quota");
    assert!(frame(&mut ui, 90, 24).contains("Quick actions"));
    assert_eq!(ui.mouse(click(75, 1)), None);
    assert_eq!(ui.menu.as_ref().unwrap().query.text, "quota");
    assert!(frame(&mut ui, 90, 24).contains("^T Theme · Dark"));
    assert_eq!(screen(&mut r).theme.choice(), Choice::Dark);
    ui.key(K::Esc.into());
    assert_eq!(ui.editor().text, "draft");
    assert_eq!(ui.key(ctrl('t')), None);
    assert_eq!(screen(&mut r).theme.choice(), Choice::System);
    assert_eq!(
        std::fs::read_to_string(dir.join("settings.toml")).unwrap(),
        "theme = \"system\"\n"
    );
    submit(&mut r, &mut ui, Action::Input("/logout".into())).await;
    assert!(frame(&mut ui, 90, 24).contains("Enter Open"));
    assert_eq!(ui.key(ctrl('t')), None);
    ui.key(ctrl('b'));
    assert!(frame(&mut ui, 90, 24).contains("Saves"));
    assert_eq!(ui.theme.choice(), Choice::Light);
    assert!(ui.panel.picking);
    std::fs::write(dir.join("settings.toml"), [0xff]).unwrap();
    assert_eq!(screen(&mut r).theme.choice(), Choice::System);
    std::fs::remove_file(dir.join("settings.toml")).unwrap();
    std::fs::create_dir(dir.join("settings.toml")).unwrap();
    ui.key(ctrl('t'));
    assert_eq!(ui.theme.choice(), Choice::Dark);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    let collision = dir.join(format!(".tui_theme.{}", std::process::id()));
    std::fs::write(&collision, "untouched").unwrap();
    ui.key(ctrl('t'));
    assert_eq!(std::fs::read_to_string(&collision).unwrap(), "untouched");
    let read_only = Theme::new(Some(collision), true, false);
    read_only.cycle();
    assert_eq!(read_only.choice(), Choice::Light);
}

fn check_contrast(buf: &Buffer) {
    fn lum(color: Color) -> f64 {
        let Color::Rgb(r, g, b) = color else {
            panic!("terminal-dependent colour {color:?}")
        };
        let linear = |v: u8| {
            let value = f64::from(v) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }
    for cell in &buf.content {
        if !cell.symbol().trim().is_empty() {
            let (a, b) = (lum(cell.fg), lum(cell.bg));
            let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(contrast >= 4.5, "{cell:?} contrast was {contrast}");
        }
    }
}

fn sample_bubble(id: &str, own: bool, service: bool) -> Bubble {
    Bubble {
        id: id.into(),
        original: None,
        own,
        service,
        at: "2026-01-01 12:00".into(),
        author: "Ann".into(),
        context: vec!["Context".into()],
        lines: vec![(true, "smiles".into()), (false, "Hello".into())],
        sources: Some("1 source".into()),
    }
}

#[tokio::test]
async fn both_palettes_cover_all_surfaces_and_no_color_defers_to_the_terminal() {
    let mut r = rig().await;
    for light in [false, true] {
        let mut ui = screen(&mut r);
        ui.theme = Theme::new(None, true, light);
        let bg = if light {
            Color::Rgb(212, 235, 206)
        } else {
            Color::Rgb(24, 25, 29)
        };
        let start = render(&mut ui, 92, 28);
        assert_eq!(start[(50, 2)].bg, bg);
        check_contrast(&start);
        assert_eq!(render(&mut ui, 22, 7)[(0, 0)].bg, bg);
        let mut term = Terminal::new(TestBackend::new(66, 22)).unwrap();
        term.draw(|f| view::password(f, "Password?", &ui.theme))
            .unwrap();
        let password = term.backend().buffer();
        assert_eq!(password[(0, 0)].bg, bg);
        check_contrast(password);
        assert!(view::startup(Some(&ui.theme), "Prompt").contains("Prompt"));
        ui.panel.current = Some("1".into());
        ui.panel.away = true;
        ui.panel.chats = vec![
            Row::new("Ann".into(), "Direct".into(), Action::Open("1".into())),
            Row {
                unread: 12,
                ..Row::new("Host".into(), "Desk".into(), Action::Open("2".into()))
            },
            Row::new("People".into(), "Find".into(), Action::Person("ann".into())),
            Row::new("Tea".into(), "Read".into(), Action::Read(1)),
        ];
        check_contrast(&render(&mut ui, 92, 28));
        ui.panel.history = vec![
            sample_bubble("1", false, true),
            sample_bubble("2", false, false),
            sample_bubble("3", true, false),
        ];
        ui.result = "Something went wrong".into();
        check_contrast(&render(&mut ui, 92, 28));
        ui.result = ui.shortcuts();
        check_contrast(&render(&mut ui, 92, 28));
        ui.result.clear();
        ui.panel.question = Some("Delete this save?".into());
        check_contrast(&render(&mut ui, 92, 28));
        assert!(frame(&mut ui, 92, 28).contains("Enter Confirm"));
        ui.panel.question = None;
        ui.busy = true;
        ui.stream = "a".repeat(130);
        check_contrast(&render(&mut ui, 92, 28));
        ui.busy = false;
        ui.paste("/");
        ui.key(K::Tab.into());
        check_contrast(&render(&mut ui, 92, 28));
        ui.key(K::Esc.into());
        ui.key(K::F(2).into());
        check_contrast(&render(&mut ui, 92, 28));
        ui.theme.color = false;
        let mono = render(&mut ui, 92, 28);
        assert!(
            mono.content
                .iter()
                .all(|c| c.fg == Color::Reset && c.bg == Color::Reset)
        );
        assert!(
            mono.content
                .iter()
                .any(|c| c.modifier.contains(Modifier::REVERSED))
        );
        ui.key(ctrl('t'));
        assert_eq!(ui.theme.choice(), Choice::System);
        assert!(!frame(&mut ui, 92, 28).contains("^T"));
        assert_eq!(view::startup(Some(&ui.theme), "Prompt"), "Prompt");
        assert_eq!(view::startup(None, "Prompt"), "Prompt");
    }
}

#[tokio::test]
async fn keyboard_shortcuts_mouse_scrolling_and_menu_filters_preserve_selection() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    submit(&mut r, &mut ui, Action::Start(None)).await;
    let wheel = |kind| MouseEvent {
        kind,
        ..click(1, 3)
    };
    ui.key(ctrl('k'));
    ui.key(K::PageDown.into());
    assert_eq!(ui.menu.as_ref().unwrap().index, 6);
    ui.key(K::PageUp.into());
    ui.mouse(wheel(MouseEventKind::ScrollDown));
    assert_eq!(ui.menu.as_ref().unwrap().index, 1);
    ui.mouse(wheel(MouseEventKind::ScrollUp));
    ui.key(K::Char('s').into());
    ui.key(K::Char('t').into());
    assert!(
        ui.menu
            .as_ref()
            .unwrap()
            .visible()
            .iter()
            .all(|row| { row.title.to_lowercase().contains("st") || row.detail.contains("st") })
    );
    ui.key(ctrl('c'));
    ui.panel.away = true;
    ui.panel.library = true;
    ui.key(ctrl('k'));
    ui.paste("away");
    assert_eq!(
        ui.key(K::Enter.into()),
        Some(Action::Input("/away off".into()))
    );
    ui.key(K::Esc.into());
    ui.key(ctrl('b'));
    assert!(frame(&mut ui, 100, 26).contains("Chats"));
    ui.mouse(click(17, 1));
    assert!(ui.menu.is_some());
    assert_eq!(ui.key(K::Tab.into()), Some(Action::Roster));
    ui.key(K::BackTab.into());
    assert_eq!(ui.menu.as_ref().unwrap().mode, Mode::Chats);
    frame(&mut ui, 100, 26);
    ui.mouse(click(0, 0));
    assert!(ui.menu.is_none());
    frame(&mut ui, 100, 26);
    assert_eq!(
        ui.mouse(click(4, 3)),
        Some(ui.panel.chats[0].action.clone())
    );
    assert_eq!(ui.mouse(wheel(MouseEventKind::Moved)), None);
    let roster = ui.key(K::F(3).into()).unwrap();
    submit(&mut r, &mut ui, roster).await;
    ui.paste("ann");
    let profile = ui.key(KeyEvent::new(K::Enter, KeyModifiers::ALT));
    assert_eq!(profile, Some(Action::Profile("ann".into())));
    submit(&mut r, &mut ui, profile.unwrap()).await;
    ui.key(ctrl('f'));
    assert!(frame(&mut ui, 90, 24).contains("Enter to search"));
    ui.key(K::Tab.into());
    assert!(frame(&mut ui, 90, 24).contains("Messages"));
    ui.key(K::BackTab.into());
    ui.paste("unknown");
    assert!(matches!(
        ui.key(K::Enter.into()),
        Some(Action::Search {
            messages: false,
            ..
        })
    ));
    let panel = r.session.panel().await;
    ui.finish(panel, Outcome::List(vec![]), String::new(), None);
    assert!(frame(&mut ui, 90, 24).contains("Nothing found."));
    ui.key(K::Esc.into());
    ui.result = format!("/help\n{}", "long message\n".repeat(60));
    frame(&mut ui, 80, 24);
    ui.mouse(wheel(MouseEventKind::ScrollDown));
    assert_eq!(ui.offset, 3);
    ui.mouse(wheel(MouseEventKind::ScrollUp));
    assert_eq!(ui.offset, 0);
    ui.key(ctrl('d'));
    assert!(ui.quit);
}

#[tokio::test]
async fn recent_previews_handle_scene_only_and_attachment_only_messages() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    ui.panel.current = Some("1".into());
    let mut scene = sample_bubble("2", false, false);
    scene.lines.pop();
    let mut file = sample_bubble("3", false, false);
    file.lines.clear();
    ui.panel.history = vec![sample_bubble("1", false, true), scene, file];
    ui.key(ctrl('r'));
    let text = frame(&mut ui, 96, 24);
    assert!(text.contains("smiles") && text.contains("Context"));
    assert!(text.contains("Enter Reply") && text.contains("Save to favorites"));
    ui.panel.library = true;
    assert!(!frame(&mut ui, 96, 24).contains("Enter Reply"));
    assert_eq!(ui.key(K::Enter.into()), None);
    assert!(ui.quote().is_none());
    ui.panel.favorites = true;
    assert!(!frame(&mut ui, 96, 24).contains("Save to favorites"));
    assert_eq!(ui.key(ctrl('s')), None);
    ui.key(K::Enter.into());
    assert!(frame(&mut ui, 96, 24).contains("↳"));
    ui.key(K::Esc.into());
    assert!(ui.quote().is_none());
    ui.key(ctrl('r'));
    ui.key(K::Enter.into());
    ui.finish(
        Panel {
            current: Some("1".into()),
            ..Panel::default()
        },
        Outcome::Done,
        String::new(),
        Some("/talk ann\t".into()),
    );
    assert!(ui.quote().is_none());
    assert_eq!(ui.editor().text, "/talk ann ");
}

#[tokio::test]
async fn completions_and_bounded_input_history_do_not_send_a_draft() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    ui.paste("/no-such-command");
    ui.key(K::Tab.into());
    assert!(ui.suggestions.is_none());
    ui.key(ctrl('c'));
    ui.paste("/");
    ui.key(K::Tab.into());
    ui.key(K::BackTab.into());
    let choices = ui.suggestions.as_ref().unwrap();
    assert_eq!(choices.index, choices.choices.len() - 1);
    ui.key(K::Char('x').into());
    assert!(ui.suggestions.is_none());
    assert_eq!(ui.editor().text, "/x");
    ui.key(ctrl('c'));
    ui.compose(K::Char('b').into());
    ui.compose(K::Enter.into());
    ui.key(ctrl('j'));
    assert_eq!(ui.editor().text, "b\n\n");
    ui.key(ctrl('c'));
    for i in 0..101 {
        let value = format!("line {i}");
        ui.paste(&value);
        assert_eq!(ui.key(ctrl('s')), Some(Action::Input(value)));
    }
    for _ in 0..101 {
        ui.key(K::Up.into());
    }
    assert_eq!(ui.editor().text, "line 1");
    assert!(r.script.1.lock().unwrap().is_empty());
}

#[tokio::test]
async fn empty_search_and_stale_result_rows_never_trigger_an_action() {
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    ui.key(ctrl('f'));
    assert_eq!(ui.key(K::Enter.into()), None);
    ui.paste("query");
    ui.key(K::Left.into());
    ui.finish(
        Panel::default(),
        Outcome::List(Vec::new()),
        "Search failed".into(),
        None,
    );
    assert!(frame(&mut ui, 90, 24).contains("Search failed"));
    ui.key(K::Esc.into());
    assert_eq!(ui.menu.as_ref().unwrap().query.text, "query");
    ui.open(Mode::Recent);
    ui.finish(
        Panel::default(),
        Outcome::List(vec![Row::new(
            "unrelated".into(),
            "".into(),
            Action::Read(1),
        )]),
        String::new(),
        None,
    );
    assert_eq!(ui.key(K::Enter.into()), None);
    assert_eq!(ui.key(ctrl('s')), None);
    ui.key(K::Esc.into());
    assert_eq!(ui.key(ctrl('s')), Some(Action::Input(String::new())));
    ui.panel.picking = true;
    ui.result = "Choose a save".into();
    ui.key(K::Esc.into());
    assert_eq!(ui.result, "Choose a save");
    ui.paste("1");
    assert_eq!(ui.key(K::Enter.into()), Some(Action::Input("1".into())));
}

/// Run a real alternate screen on a private PTY. The child uses the same
/// scripted transport as the other screen tests, including a hung turn.
/// A temporary file changes the simulated desktop appearance during idle
/// input and password entry without changing the test machine's settings.
#[cfg(unix)]
#[tokio::test]
async fn terminal_loop_handles_theme_changes_during_input_password_and_generation() {
    use super::super::tui;
    use std::time::Duration;
    if let Some(case) = std::env::var_os("SERMO_TEST_SCREEN") {
        let r = rig().await;
        let config = application::home::config_dir().unwrap();
        let mut theme = Theme::detect(config.clone());
        if case == "panic" {
            theme.watch(
                move || {
                    assert!(!config.join("panic").exists(), "simulated display failure");
                    Some(false)
                },
                Duration::from_millis(20),
            );
        } else if case == "interactive" {
            let light = config.join("light");
            theme = Theme::new(Some(config), true, false);
            theme.watch(move || Some(light.exists()), Duration::from_millis(20));
        }
        r.script.0.lock().unwrap().push_back(Reply::Hang);
        let output = tui::Output::default();
        let (term, show) = output.terms();
        show.bind(r.names.clone(), r.show.marker().clone());
        let session = Session::new(
            r.engine,
            r.bridge,
            term,
            show,
            r.names,
            r.completions,
            r.interrupt.clone(),
        )
        .await;
        tui::run(
            session,
            output,
            theme,
            "Demo".into(),
            Some("ann".into()),
            r.interrupt,
        )
        .await
        .unwrap();
        tui::restore(); // A second cleanup after the guard must be harmless.
        if case == "interactive" {
            assert!(r.script.0.lock().unwrap().is_empty());
        }
        return;
    }
    let home = TempHome::new();
    let output = std::process::Command::new("python3")
        .args(["-c", r#"
import fcntl, os, pathlib, pty, re, select, signal, struct, subprocess, sys, termios, time
config = pathlib.Path(os.environ["SERMO_CONFIG"])
light = config / "light"
pref = config / "settings.toml"
def play(case):
    master, slave = pty.openpty()
    def resize(width, height):
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))
    resize(20 if case == "collapsed" else 100, 30)
    env = dict(os.environ, SERMO_TEST_SCREEN=case)
    if case == "plain":
        env["NO_COLOR"] = "1"
    proc = subprocess.Popen(sys.argv[1:], stdin=slave, stdout=slave, stderr=slave,
        env=env, start_new_session=True)
    data = bytearray()
    def send(keys):
        os.write(master, keys)
    def expect(marker, raw=False):
        start = len(data)
        until = time.monotonic() + 8
        while time.monotonic() < until:
            if select.select([master], [], [], .1)[0]:
                data.extend(os.read(master, 65536))
                tail = data[start:]
                if not raw:
                    tail = re.sub(rb"\x1b\[[?0-9;:<>]*[A-Za-z]|\s", b"", tail)
                if marker in tail:
                    return
            elif proc.poll() is not None:
                break
        raise AssertionError((marker, bytes(data[-600:])))
    try:
        if case == "collapsed":
            expect(b"28")
            send(b"hidden\r\x04")
        elif case == "plain":
            expect(b"F4Settings")
            send(b"\x14/quit\r")
        elif case == "panic":
            # The theme heading is also drawn while the first session is busy.
            # Wait until the command editor accepts input before interrupting it.
            expect(b"F4Settings")
            (config / "panic").touch()
        else:
            expect(b"Theme")
            time.sleep(.8)  # At least one idle poll without a change.
            light.touch()
            expect(b"48;2;212;235;206", True)
            send(b"\x1b[200~/help\x1b[201~\r")
            expect(b"Chatsandsaves")
            resize(96, 28)
            proc.send_signal(signal.SIGWINCH)
            expect(b"Theme")
            send(b"\x1b[<65;8;5M\x1b[<0;8;5m/password on\r")
            expect(b"Confirm")
            send(b"y\r")
            expect(b"newpassword")
            light.unlink()
            expect(b"48;2;24;25;29", True)
            send(b"\x14\x1b[A\x1b[200~skipped\nline\x1b[201~x\x7f\x1b[200~test-secret\x1b[201~\r")
            expect(b"in:")  # Only the changed cells of "again:" are drawn.
            send(b"\x03")
            expect(b"Theme")
            assert 'theme = "light"' in pref.read_text()
            send(b"/password on\r")
            expect(b"Confirm")
            send(b"y\r")
            expect(b"newpassword")
            send(b"\x1b")
            expect(b"Theme")
            send(b"hello\x13")
            expect(b"Cancel")
            send(b"\x1b[<65;8;5M\x14x\r\x1b[200~unsent\x1b[201~")
            expect(b"unsent")
            assert 'theme = "dark"' in pref.read_text()
            resize(108, 29)
            proc.send_signal(signal.SIGWINCH)
            expect(b"Theme")
            send(b"\x04")
        expect(b"\x1b[?1049l", True)
        if case == "panic":
            send(b"/quit\r")
        assert proc.wait(timeout=8) == 0
        if case == "plain":
            assert b"48;2;" not in data and b"38;2;" not in data
            assert not pref.exists()
        assert b"test-secret" not in data and b"skipped" not in data
        assert b"\x1b]11;" not in data
        assert termios.tcgetattr(slave)[3] & termios.ECHO
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        os.close(master)
        os.close(slave)
play("collapsed")
play("plain")
play("panic")
play("interactive")
"#])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "chat::tests::screen::terminal_loop_handles_theme_changes_during_input_password_and_generation", "--nocapture"])
        .env("TMPDIR", &home.0)
        .env("SERMO_CONFIG", &home.0)
        .env("SERMO_HOME", &home.0)
        .env("TERM", "xterm-256color")
        .env("COLORFGBG", "15;0")
        .env_remove("NO_COLOR")
        .output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn action_guards_reject_stale_targets_while_switching_modes() {
    let mut r = rig_wording(r#"{"locale":"zh-CN"}"#).await;
    let mut ui = screen(&mut r);
    assert_eq!(ui.theme_label(), "跟随系统");
    assert!(ui.shortcuts().contains("跟随系统"));
    assert_eq!(ui.mouse(click(0, 0)), None);
    ui.key(ctrl('b'));
    assert_eq!(ui.key(K::Enter.into()), None);
    ui.key(K::Esc.into());
    ui.panel.current = Some("1".into());
    ui.key(ctrl('r'));
    assert_eq!(ui.key(K::Enter.into()), None);
    ui.key(K::Esc.into());
    ui.panel.history = vec![sample_bubble("recent", false, false)];
    ui.key(ctrl('r'));
    ui.key(K::Char('s').into());
    assert_eq!(ui.menu.as_ref().unwrap().query.text, "s");
    frame(&mut ui, 92, 24);
    ui.key(K::Esc.into());
    assert_eq!(ui.mouse(click(20, 5)), None);
    ui.key(ctrl('r'));
    ui.key(K::Enter.into());
    let make_panel = |library| Panel {
        current: Some("1".into()),
        library,
        history: vec![sample_bubble("recent", false, false)],
        ..Panel::default()
    };
    ui.finish(make_panel(false), Outcome::Done, String::new(), None);
    assert!(ui.quote().is_some());
    ui.finish(make_panel(true), Outcome::Done, String::new(), None);
    assert!(ui.quote().is_none());
    ui.panel.question = Some("Confirm?".into());
    assert_eq!(ui.key(ctrl('c')), Some(Action::Input(String::new())));
}

#[tokio::test]
async fn busy_commands_route_only_visible_edits_and_global_controls() {
    use super::super::tui::busy_event;
    use ratatui::crossterm::event::Event;
    let mut r = rig().await;
    let mut ui = screen(&mut r);
    let key = |c| Event::Key(K::Char(c).into());
    assert!(!busy_event(&mut ui, key('x'), false, &r.interrupt));
    assert!(!busy_event(
        &mut ui,
        Event::Paste("hidden".into()),
        false,
        &r.interrupt
    ));
    assert!(busy_event(
        &mut ui,
        Event::Key(ctrl('t')),
        false,
        &r.interrupt
    ));
    assert_eq!(ui.theme.choice(), Choice::Light);
    assert!(ui.editor().text.is_empty());
    assert!(busy_event(&mut ui, key('x'), true, &r.interrupt));
    assert!(busy_event(
        &mut ui,
        Event::Resize(48, 20),
        false,
        &r.interrupt
    ));
    assert_eq!(ui.editor().text, "x");
    assert!(!busy_event(
        &mut ui,
        Event::Key(ctrl('c')),
        false,
        &r.interrupt
    ));
    assert!(!ui.quit);
}

#[tokio::test(flavor = "multi_thread")]
async fn disabled_people_leave_chat_lists_search_and_completions_until_reenabled() {
    let mut r = rig().await;
    r.run("/talk ann").await;
    r.script
        .0
        .lock()
        .unwrap()
        .push_back(Reply::Say("Tea time."));
    r.run("hello").await;
    let query = Action::Search {
        query: "hello".into(),
        messages: true,
    };
    assert!(matches!(r.session.perform(&query).await, Outcome::List(rows) if !rows.is_empty()));
    r.run("/mode cy enabled").await;
    r.run("/mode ann frozen").await;
    assert_eq!(r.completions.complete("/talk ", 6).1[0].display, "cy");
    r.run("/group ann cy").await;
    assert!(r.run("/members").await.contains("Doc, cy, ann"));
    r.run("/mode ann disabled").await;
    assert!(r.run("/list disabled").await.contains("ann"));
    assert!(!r.run("/members").await.contains("ann"));
    assert!(!r.session.prompt().contains("ann"));
    assert!(!r.run("/chats").await.contains("ann"));
    assert!(r.completions.complete("/talk ann", 9).1.is_empty());
    assert!(
        r.session
            .panel()
            .await
            .chats
            .iter()
            .all(|row| !row.title.contains("ann"))
    );
    assert!(matches!(r.session.perform(&query).await, Outcome::List(rows) if rows.is_empty()));
    r.run("/mode ann enabled").await;
    assert!(!r.completions.complete("/talk ann", 9).1.is_empty());
    assert!(r.run("/chats").await.contains("ann"));
    assert!(matches!(r.session.perform(&query).await, Outcome::List(rows) if !rows.is_empty()));
}
