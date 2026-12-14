use super::*;
use crate::Banner;
use crate::app::tests::{message, session, waiting};
use crate::model::{
    Connection, ContextUse, Minion, MinionAccess, MinionPairing, ProviderState, Role,
};
use crate::theme::Colours;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use serde_json::json;

/// Kelpy started on web-01, with three conversations.
pub(crate) fn started() -> App {
    let mut app = App::new(
        Banner {
            version: "0.4.0".into(),
            web_ui: "http://127.0.0.1:4321".into(),
            server: "web-01".into(),
            system: "Ubuntu 24.04".into(),
            notes: Vec::new(),
        },
        true,
    );
    app.provider = ProviderState {
        label: "Ollama (qwen3)".into(),
        problem: None,
        configured: true,
    };
    app.sessions = ["Harden SSH", "Disk space on /var", "Nginx 502 errors"]
        .into_iter()
        .zip(1..)
        .map(|(title, id)| {
            let mut session = session(id, unix_now() - 600 * id);
            session.title = title.into();
            session
        })
        .collect();
    app
}

/// `started`, with "Harden SSH" open: a question, two reads, an answer and a plan waiting.
pub(crate) fn working() -> App {
    let mut app = started();
    app.selected = Some(1);
    app.context = Some(ContextUse {
        used: 23_000,
        window: 128_000,
    });
    app.sessions[0].access = Access::Full;
    app.sessions[0].approval = Approval::Plan;
    let mut answer = message(
        3,
        Role::Assistant,
        "Password login is on: anyone can try passwords.",
    );
    for (id, summary) in [(4, "Read /etc/ssh/sshd_config"), (5, "Ran sshd -T")] {
        let mut read = waiting(id, json!({ "state": "done" }));
        read.summary = summary.into();
        answer.actions.push(read);
    }
    answer.actions.push(waiting(
        6,
        json!({
            "tool": "propose_plan", "summary": "Plan: harden SSH", "command": null, "position": 100,
            "reason": "Password login lets anyone try passwords against web-01.",
            "plan": { "goal": "Harden SSH", "steps": [
                { "tool": "write_file", "input": "{}", "summary": "Update sshd_config",
                  "detail": "-PasswordAuthentication yes\n+PasswordAuthentication no",
                  "floor": "it changes how people log in (/etc/ssh)" },
                { "tool": "run_command", "input": "{}", "summary": "Check the configuration",
                  "detail": "sshd -t", "floor": null },
                { "tool": "run_command", "input": "{}", "summary": "Reload SSH",
                  "detail": "systemctl reload ssh", "floor": null },
            ] },
        }),
    ));
    app.messages = vec![
        message(
            2,
            Role::User,
            "Disable password login for SSH and reload it.",
        ),
        answer,
    ];
    app
}

/// `app` drawn on a terminal `width` × `height` columns and rows.
pub(crate) fn drawn(app: &App, size: (u16, u16), theme: Theme) -> Buffer {
    drawn_on(app, size, theme, false)
}

/// `app` drawn as [`drawn`], on a terminal that shows `links` or not.
fn drawn_on(app: &App, (width, height): (u16, u16), theme: Theme, links: bool) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let terminal_can = Capabilities {
        theme,
        shift_enter: true,
        inline: false,
        links,
    };
    terminal
        .draw(|frame| draw(frame, app, &mut Transcript::default(), terminal_can))
        .unwrap();
    terminal.backend().buffer().clone()
}

/// The footer of `app` drawn inline, `width` columns wide, with `live` above it.
fn drawn_inline(app: &App, width: u16, live: Vec<Line<'static>>) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
    let terminal_can = Capabilities {
        theme: DARK,
        shift_enter: false,
        inline: true,
        links: false,
    };
    terminal
        .draw(|frame| draw_inline(frame, app, terminal_can, live))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn text(buffer: &Buffer) -> String {
    buffer
        .content()
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
        .collect()
}

fn shows(buffer: &Buffer, expected: &[&str]) {
    let screen = text(buffer);
    for expected in expected {
        assert!(screen.contains(expected), "{expected}\n{screen}");
    }
}

/// Whether `buffer` shows a kelpie: its black body, a colour of the mark only.
fn has_kelpie(buffer: &Buffer) -> bool {
    let body = Color::Rgb(0x11, 0x13, 0x12);
    buffer
        .content()
        .iter()
        .any(|cell| cell.fg == body || cell.bg == body)
}

const DARK: Theme = Theme {
    colours: Colours::True,
    dark: true,
    background: crate::theme::TERMINAL,
};
const BASIC: Theme = Theme {
    colours: Colours::Basic,
    ..DARK
};

#[test]
fn the_start_screen_has_the_largest_kelpie_the_terminal_fits_beside_the_text() {
    let size = |width, height, theme| {
        start_mark(theme, Rect::new(0, 0, width, height)).map(|mark| mark.size())
    };
    assert_eq!(size(140, 40, DARK), Some((50, 29)));
    assert_eq!(size(100, 32, DARK), Some((38, 22)));
    assert_eq!(size(80, 24, DARK), Some((16, 11)));
    // Too narrow or too short for any beside the text, or only 16 colours.
    assert_eq!(size(54, 20, DARK), None);
    assert_eq!(size(140, 19, DARK), None);
    assert_eq!(size(140, 40, BASIC), None);
}

#[test]
fn the_start_screen_tells_what_runs_where_and_the_conversations_to_continue() {
    for size in [(140, 40), (100, 32), (80, 24)] {
        let screen = drawn(&started(), size, DARK);
        assert!(has_kelpie(&screen), "{size:?}");
        shows(
            &screen,
            &[
                "v0.4.0  ·  web-01  ·  Ubuntu 24.04",
                "Ollama (qwen3) ●",
                "Web UI  http://127.0.0.1:4321",
                "Continue",
                "1  Harden SSH",
                "3  Nginx 502 errors",
                "Ctrl+R all conversations",
                "› █ Write, or press a number to continue",
                " Read-only   Approval: Ask   Shift+Tab",
                "Ctrl+Q stop Kelpy",
            ],
        );
    }
    shows(
        &drawn(&started(), (140, 40), DARK),
        &["Enter send · Shift+Enter new line"],
    );
    // With 16 colours, the wordmark alone.
    let screen = drawn(&started(), (140, 40), BASIC);
    assert!(!has_kelpie(&screen));
    shows(&screen, &["██    ", "Continue"]);
}

#[test]
fn the_web_ui_link_says_how_it_opens_and_is_a_link_where_the_terminal_shows_links() {
    let click = if cfg!(target_os = "macos") {
        "Cmd+click"
    } else {
        "Ctrl+click"
    };
    let mut app = started();
    // Over SSH: neither a click nor Ctrl+O would reach it.
    let screen = text(&drawn(&app, (140, 40), DARK));
    assert!(
        !screen.contains("opens it") && !screen.contains("Ctrl+O"),
        "{screen}"
    );
    // The classic console: no links, but Ctrl+O, under the link and among the keys.
    app.opens_links = true;
    let screen = drawn(&app, (140, 40), DARK);
    shows(
        &screen,
        &[
            "Web UI  http://127.0.0.1:4321",
            "        Ctrl+O opens it in the browser",
            "Ctrl+O open the Web UI",
        ],
    );
    assert!(!text(&screen).contains("\x1b"));
    // Windows Terminal and most others: a link (OSC 8), followed with a click.
    let screen = text(&drawn_on(&app, (140, 40), DARK, true));
    let link = "\x1b]8;;http://127.0.0.1:4321\x1b\\http://127.0.0.1:4321\x1b]8;;\x1b\\";
    assert!(screen.contains(&format!("Web UI  {link}")), "{screen}");
    assert!(
        screen.contains(&format!("        {click} or Ctrl+O to open it")),
        "{screen}"
    );
}

#[test]
fn the_start_screen_shows_what_the_provider_needs_whole_and_without_backticks() {
    let mut app = started();
    app.provider.problem = Some("choose one in the Web UI or run `kelpy provider`".into());
    for size in [(140, 40), (80, 24)] {
        let screen = text(&drawn(&app, size, DARK));
        assert!(
            !screen.contains('`'),
            "{size:?}
{screen}"
        );
        let words: Vec<&str> = screen.split_whitespace().collect();
        let wanted = [
            "choose", "one", "in", "the", "Web", "UI", "or", "run", "kelpy", "provider",
        ];
        assert!(
            words.windows(wanted.len()).any(|run| run == wanted)
                || screen.contains("run kelpy provider"),
            "{size:?}
{screen}"
        );
    }
}

#[test]
fn a_wide_terminal_has_the_side_panel_beside_the_conversation() {
    let screen = drawn(&working(), (140, 40), DARK);
    assert!(has_kelpie(&screen));
    shows(
        &screen,
        &[
            "# Harden SSH",
            "┃ Disable password login for SSH and reload it.",
            "▸ ✓ Read /etc/ssh/sshd_config",
            "Password login is on: anyone can try passwords.",
            "◆ Plan  Harden SSH · 3 steps, 1 always asks",
            "-PasswordAuthentication yes",
            "! it changes how people log in (/etc/ssh)",
            " Approve (Ctrl+Y)    Deny (Ctrl+N) ",
            " Full access   Approval: Plan   Shift+Tab",
            "A decision waits",
            "Context",
            "18%",
            "23k of 128k tokens",
            "Model     Ollama (qwen3)",
            "Access    Full",
            "Approval  Plan",
            "◆ Harden SSH",
            "kelpy_  v0.4.0",
            "Ctrl+B hides",
            "Ctrl+Y approve · Ctrl+N deny",
        ],
    );
    // Hidden with Ctrl+B, it leaves the conversation the whole width.
    let mut app = working();
    app.panel_hidden = true;
    let screen = drawn(&app, (140, 40), DARK);
    assert!(!text(&screen).contains("Ctrl+B hides"));
}

#[test]
fn a_narrower_terminal_has_a_header_and_the_panel_over_the_conversation_on_ctrl_b() {
    let mut app = working();
    let screen = drawn(&app, (100, 32), DARK);
    assert!(!has_kelpie(&screen));
    shows(
        &screen,
        &[
            "kelpy_  Harden SSH  web-01",
            "ctx █░░░░░░░  18%  Ollama (qwen3)",
            "◆ Plan",
        ],
    );
    app.overlay = true;
    let screen = drawn(&app, (100, 32), DARK);
    assert!(has_kelpie(&screen));
    shows(&screen, &["Access    Full", "Esc closes"]);
    // The conversation under it is dimmed.
    assert!(screen[(2, 2)].modifier.contains(Modifier::DIM));
}

#[test]
fn a_small_pane_still_shows_the_plan_the_modes_and_the_keys() {
    let screen = drawn(&working(), (54, 20), DARK);
    shows(&screen, &[" Approve ", " Full access ", "Ctrl+Y approve"]);
    let screen = drawn(&started(), (54, 20), DARK);
    assert!(!has_kelpie(&screen));
    shows(&screen, &["Continue", "› █"]);
    // A message of many lines leaves the kelpie no room: it is left out.
    let mut app = started();
    app.input = "line\n".repeat(6);
    assert!(!has_kelpie(&drawn(&app, (80, 20), DARK)));
    assert!(has_kelpie(&drawn(&started(), (80, 20), DARK)));
}

#[test]
fn inline_the_footer_has_the_message_box_and_the_status_line() {
    let mut app = started();
    app.selected = Some(2);
    app.messages = vec![message(5, Role::User, "Disk?")];
    app.answering.insert(2);
    let live = vec![Line::raw("  Checking the")];
    let screen = drawn_inline(&app, 80, live);
    let rows: Vec<String> = text(&screen).lines().map(str::to_owned).collect();
    assert_eq!(
        rows[9].trim_end(),
        " web-01 · Read-only · Ask   Ctrl+P AI · Ctrl+R conversations · Ctrl+Q stop Kelpy"
    );
    assert!(rows[4].starts_with("─"), "{rows:#?}");
    assert_eq!(rows[3].trim_end(), "  Checking the");
    shows(&screen, &["› █ Write a message", "Esc stop the answer"]);
}

/// `started`, with the setup window open on its first question.
fn setting_up() -> App {
    let mut app = started();
    app.setup = Some(crate::setup::Setup::new(Some(crate::setup::tests::info(
        json!(null),
        None,
    ))));
    app
}

fn press(app: &mut App, keys: &[KeyCode]) {
    for code in keys {
        app.key(crossterm::event::KeyEvent::new(
            *code,
            crossterm::event::KeyModifiers::NONE,
        ));
    }
}

#[test]
fn the_setup_window_shows_over_the_screen_and_never_the_key_typed() {
    let mut app = setting_up();
    let screen = drawn(&app, (100, 32), DARK);
    shows(
        &screen,
        &[
            " How does Kelpy connect to AI? ",
            "In use: none. Kelpy cannot answer until one is chosen.",
            "› ChatGPT plan",
            "Paid by your plan.",
            " ↑↓ choose · Enter next · Esc close ",
            "Ctrl+P close the setup",
        ],
    );
    // The screen behind is dimmed.
    assert!(screen[(0, 3)].modifier.contains(Modifier::DIM));
    press(&mut app, &[KeyCode::Down, KeyCode::Enter, KeyCode::Enter]);
    app.paste("sk-ant-api03-secret");
    let screen = drawn(&app, (100, 32), DARK);
    shows(
        &screen,
        &[
            " Anthropic (Claude) · Key ",
            "1 Get a key from Anthropic (Claude).",
            "API key, hidden",
            &format!("› {}█", "•".repeat(19)),
        ],
    );
    assert!(!text(&screen).contains("secret"));
}

#[test]
fn the_code_to_approve_shows_with_its_qr_code_where_it_fits() {
    let mut app = setting_up();
    let setup = app.setup.as_mut().unwrap();
    setup.key(crossterm::event::KeyEvent::from(KeyCode::Enter));
    setup.reply(crate::setup::Reply::ChatGpt(
        serde_json::from_value(json!({"signed_in": null, "registered": null, "kept": false}))
            .unwrap(),
    ));
    setup.key(crossterm::event::KeyEvent::from(KeyCode::Enter));
    setup.key(crossterm::event::KeyEvent::from(KeyCode::Enter));
    setup.reply(crate::setup::Reply::Code {
        url: "https://auth.openai.com/codex/device".into(),
        code: "K7QF-2MXD".into(),
    });
    let tall = drawn(&app, (100, 48), DARK);
    shows(
        &tall,
        &[
            "https://auth.openai.com/codex/device",
            "Code  K7QF-2MXD",
            "▀▀▀▀▀▀▀",
        ],
    );
    // White and black on a light terminal too, as scanners read it.
    let light = drawn(&app, (100, 48), Theme::new(Colours::True, false));
    let block = light
        .content()
        .iter()
        .find(|cell| cell.symbol() == "▀")
        .unwrap();
    assert_eq!((block.fg, block.bg), Theme::new(Colours::True, false).qr());
    assert_eq!(block.fg, Color::Rgb(0xFF, 0xFF, 0xFF));
    // Too few rows for the QR code: the address and the code stay.
    let short = drawn(&app, (100, 24), DARK);
    shows(
        &short,
        &["https://auth.openai.com/codex/device", "Code  K7QF-2MXD"],
    );
    assert!(!text(&short).contains("▀▀▀▀▀▀▀"));
}

#[test]
fn inline_the_setup_takes_the_footer() {
    let app = setting_up();
    let screen = drawn_inline(&app, 80, Vec::new());
    let rows: Vec<String> = text(&screen).lines().map(str::to_owned).collect();
    assert!(
        rows[0].starts_with("─ How does Kelpy connect to AI? ─"),
        "{rows:#?}"
    );
    assert!(rows[0].trim_end().ends_with(" Ctrl+P"), "{rows:#?}");
    // The descriptions under the one chosen only.
    shows(
        &screen,
        &["› ChatGPT plan", "Paid by your plan.", "  API key"],
    );
    assert!(!text(&screen).contains("Billed per use."));
    assert_eq!(rows[9].trim_end(), " ↑↓ choose · Enter next · Esc close");
}

#[test]
fn inline_a_decision_takes_the_footer_its_keys_in_one_row_or_one_per_row() {
    let screen = drawn_inline(&working(), 80, Vec::new());
    shows(
        &screen,
        &[
            "Approve the plan?  3 steps · 1 always asks",
            " Ctrl+Y  Approve and run    Ctrl+N  Deny     Esc stop the answer",
            "web-01 · Ollama (qwen3) · ctx 17% · Full · Plan",
            " 1 decision waits ",
        ],
    );
    // Narrow: one key per row, and the model leaves the status line first.
    let screen = drawn_inline(&working(), 54, Vec::new());
    let all = text(&screen);
    shows(
        &screen,
        &[
            " Ctrl+Y  Approve and run",
            " Ctrl+N  Deny",
            " web-01 · ctx 17% · Full",
        ],
    );
    assert!(!all.contains("Ollama"), "{all}");
}

/// Installing themes in Auto with Full: a deletion approved with "Always approve", the next one ran without asking,
/// and a command naming a file that may hold secrets waits.
fn always_approving() -> App {
    let mut app = started();
    app.selected = Some(1);
    app.sessions[0].title = "Install WordPress themes".into();
    app.sessions[0].access = Access::Full;
    app.sessions[0].approval = Approval::Auto;
    app.sessions[0].always_approved = serde_json::from_value(json!([
        { "risk": "deletes", "label": "Deleting files or folders", "approved_at": 1, "ran": 2 },
    ]))
    .unwrap();
    let mut answer = message(3, Role::Assistant, "Removing the old one, then installing.");
    let mut approved = waiting(
        6,
        json!({ "state": "done", "risk_kind": "deletes", "always": "approved" }),
    );
    approved.summary = "Ran rm -rf twentynineteen".into();
    answer.actions.push(approved);
    let mut removed = waiting(
        4,
        json!({ "state": "done", "risk_kind": "deletes", "always": "ran", "position": 50 }),
    );
    removed.summary = "Ran rm -rf twentytwenty".into();
    answer.actions.push(removed);
    answer.actions.push(waiting(
        5,
        json!({
            "command": "grep -q WP_HOME /var/www/shop/wp-config.php", "position": 100,
            "risk": "Naming a file that may hold secrets requires explicit approval, even in Auto mode.",
            "risk_kind": "secret_file",
        }),
    ));
    app.messages = vec![message(2, Role::User, "Install the next theme."), answer];
    app
}

#[test]
fn a_kind_of_risk_can_be_always_approved_from_the_card_and_what_is_shows_everywhere() {
    let app = always_approving();
    assert!(app.waiting_offers_always());
    let screen = drawn(&app, (160, 40), DARK);
    shows(
        &screen,
        &[
            // The card: the note, the keys beside the buttons, and what Always approve covers.
            "! Naming a file that may hold secrets requires explicit approval, even in Auto mode.",
            " Approve (Ctrl+Y)    Deny (Ctrl+N)    Always approve, for this conversation (Alt+Y) ",
            "Always approve: in this conversation, the next commands that ask for the same reason",
            // The command approved with it, and the one that ran because of it, say so.
            "Ran rm -rf twentynineteen",
            "Always approved: commands like this run without asking in this conversation",
            "Ran rm -rf twentytwenty",
            "Ran without asking: always approved in this conversation",
            // The chip, the side panel and the keys.
            " Full access   Approval: Auto   1 always approved ",
            "Always approved",
            "✓ Deleting files or folders",
            "ran 2",
            "F6 revoke",
            "Ctrl+Y · Ctrl+N · Alt+Y",
            "Ctrl+Y approve · Ctrl+N deny · Alt+Y always approve · F6 always approved",
        ],
    );
    assert!(!text(&screen).contains("Asks in Auto too"));

    // In Ask every action asks anyway: no third button, nor its key.
    let mut asking = always_approving();
    asking.sessions[0].approval = Approval::Ask;
    let screen = drawn(&asking, (160, 40), DARK);
    let all = text(&screen);
    assert!(
        !all.contains("Always approve, for this conversation"),
        "{all}"
    );
    assert!(!all.contains("Alt+Y"), "{all}");
    shows(&screen, &[" Approve (Ctrl+Y)    Deny (Ctrl+N) "]);
}

#[test]
fn f6_lists_what_is_always_approved_over_the_screen() {
    let mut app = always_approving();
    app.always_list = Some(0);
    let screen = drawn(&app, (120, 32), DARK);
    shows(
        &screen,
        &[
            " Always approved in this conversation ",
            "Deleting files or folders",
            "ran 2 times without asking",
            " Other reasons still ask. ",
            "↑↓ choose · Enter revoke · Esc close",
        ],
    );
    let screen = drawn_inline(&app, 100, Vec::new());
    shows(
        &screen,
        &[
            "Deleting files or folders",
            "↑↓ choose · Enter revoke · Esc close",
        ],
    );
}

#[test]
fn inline_always_approve_has_a_row_of_its_own_in_the_decision() {
    let screen = drawn_inline(&always_approving(), 100, Vec::new());
    shows(
        &screen,
        &[
            " Ctrl+Y  Approve and run    Ctrl+N  Deny     Esc stop the answer",
            " Alt+Y  Always approve, for this conversation",
        ],
    );
    let screen = drawn_inline(&always_approving(), 60, Vec::new());
    shows(
        &screen,
        &[
            " Ctrl+Y  Approve and run",
            " Ctrl+N  Deny",
            " Alt+Y  Always approve, for this conversation",
        ],
    );
}

#[test]
fn ctrl_r_lists_the_conversations_over_the_screen() {
    let mut app = working();
    app.focus = Focus::Conversations;
    shows(
        &drawn(&app, (100, 32), DARK),
        &[
            " Conversations ",
            "+ New conversation",
            "Disk space on /var",
            "Esc back",
        ],
    );
}

#[test]
fn the_last_message_sent_stays_as_the_first_row_once_it_scrolls_out() {
    let mut app = working();
    let long = (0..60)
        .map(|line| format!("Line {line}."))
        .collect::<Vec<_>>();
    app.messages[1].content = long.join("\n");
    app.messages[1].actions.clear();
    shows(
        &drawn(&app, (100, 30), DARK),
        &["┃ ↑ Disable password login for SSH and reload it."],
    );
    // Scrolled back to it, the message itself shows, once.
    app.scroll = 1_000;
    let screen = text(&drawn(&app, (100, 30), DARK));
    assert!(!screen.contains('↑'), "{screen}");
    assert_eq!(
        screen.matches("Disable password login").count(),
        1,
        "{screen}"
    );
}

#[test]
fn any_size_of_terminal_draws_without_panicking() {
    let mut overlay = working();
    overlay.overlay = true;
    let mut listing = working();
    listing.focus = Focus::Conversations;
    let mut typing = working();
    typing.input = "word ".repeat(80);
    let apps = [started(), working(), overlay, listing, typing, serving()];
    for app in &apps {
        for width in [1, 2, 3, 4, 6, 8, 12, 20, 33, 40, 56, 80, 121] {
            for height in (1..=12).chain([24, 40]) {
                drawn(app, (width, height), DARK);
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let terminal_can = Capabilities {
                    theme: DARK,
                    shift_enter: false,
                    inline: true,
                    links: false,
                };
                terminal
                    .draw(|frame| draw_inline(frame, app, terminal_can, vec![Line::raw("live")]))
                    .unwrap();
            }
        }
    }
}

/// `started` serving as a minion with two accesses, the first asking about each new client: one client connected in
/// Full and Auto with two calls, one of them waiting.
pub(crate) fn serving() -> App {
    let mut app = started();
    app.minion = Some(Minion {
        port: 7439,
        local: false,
        accesses: vec![
            MinionAccess {
                id: "a1".into(),
                name: "Default".into(),
                token: "9f2c".into(),
                created_at: 0,
                confirm: true,
                temporary: false,
            },
            MinionAccess {
                id: "b2".into(),
                name: "laptop codex".into(),
                token: "7d41".repeat(16),
                created_at: 0,
                confirm: false,
                temporary: false,
            },
        ],
        confirm: false,
        fingerprint: "5E:1A:9C:04".into(),
        ca_pem: Some("pem".into()),
        urls: vec![
            "https://web-01.lan:7439/mcp".into(),
            "https://web-01:7439/mcp".into(),
        ],
        address: "https://web-01:7439/mcp".into(),
        since: unix_now() - 600,
        idle_close: Some(3600),
        allowed: vec!["192.0.2.0/24".into()],
        access: Access::ReadOnly,
        approval: Approval::Ask,
        pairing: None,
        trust_new: false,
    });
    let mut client = session(9, unix_now());
    // Renamed on the minion: still the client's.
    client.title = "Web servers".into();
    client.minion = Some("claude-code/2.1.290 at 192.0.2.7".into());
    client.access = Access::Full;
    client.approval = Approval::Auto;
    app.sessions.push(client);
    app.clients = vec![Connection {
        id: 1,
        kind: "minion".into(),
        address: "192.0.2.7".into(),
        user: "claude-code/2.1.290".into(),
        key: String::new(),
        session_id: Some(9),
        trusted: false,
        programs: Vec::new(),
        by_hand: false,
    }];
    let now = unix_now();
    app.activity = vec![
        waiting(
            21,
            json!({ "session_id": 9, "command": "rm -rf /var/www/old-blog", "created_at": now,
                    "reason": "Remove the old blog's files", "risk": "it deletes files" }),
        ),
        waiting(
            20,
            json!({ "session_id": 9, "command": "systemctl reload nginx", "state": "done", "exit_code": 0,
                    "duration_ms": 400, "created_at": now - 5,
                    "reason": "Reload nginx so that the blog's new server block applies" }),
        ),
    ];
    app
}

#[test]
fn a_minion_shows_its_console_in_place_of_the_conversations() {
    let mut app = serving();
    let wide = drawn(&app, (120, 32), DARK);
    shows(
        &wide,
        &[
            " MINION ",
            "Clients you allow can work on web-01 using Kelpy",
            "Minion mode uses no AI model and consumes no tokens: each client's own model decides what to do.",
            "Connect",
            "https://web-01:7439/mcp",
            "New clients start with",
            "Read-only",
            "Clients",
            "claude-code/2.1.290",
            "Full · Auto",
            "Activity",
            "systemctl reload ng",
            "✓ 0.4 s",
            "↳ Reload nginx so that the blog's new server block",
            "◌ waiting",
            "◆ claude-code: rm -rf /var/www/old-blog · it deletes files",
            "Ctrl+Y approve · Ctrl+N deny",
            "F7 Kelpy's own conversations",
            // The call waiting, as its conversation shows it.
            " claude-code asks for approval ",
            "Why: Remove the old blog's files",
            "$ rm -rf /var/www/old-blog",
            "! it deletes files",
        ],
    );
    // Each call shows its date, and its time under it beside the reason.
    let reload = app.activity[1].created_at;
    let at = chrono::DateTime::from_timestamp(reload, 0)
        .unwrap()
        .with_timezone(&chrono::Local);
    let date = at.format("%b %-d %Y").to_string();
    let time = at.format("%H:%M:%S").to_string();
    shows(
        &wide,
        &[
            format!("{date:<12}claude-code").as_str(),
            format!("{time}    ↳ Reload nginx").as_str(),
        ],
    );
    // The address given to clients first; each access with its token, and whether it asks about each new client.
    shows(
        &wide,
        &[
            "Address  https://web-01:7439/mcp",
            "https://web-01.lan:7439/mcp",
            " Accesses ",
            "· Default (asks about each new client)",
            "9f2c",
            "· laptop codex",
            "7d417d417d417d417d417d417d417d417d417d",
            "Ask about      Per access   f change",
            "Tab new clients",
        ],
    );
    assert!(!text(&wide).contains("laptop codex (asks"));
    // Where to make new ones, under them, where the console has room.
    shows(
        &drawn(&app, (120, 40), DARK),
        &["417d41  ", "New accesses: in the Web UI's console."],
    );

    assert_eq!(wide[(0, 0)].bg, DARK.minion_band());
    assert_eq!(wide[(60, 20)].bg, Color::Reset);
    // No message box, no conversations.
    assert!(!text(&wide).contains("Harden SSH"));

    // A change waiting shows its diff and notes before it is approved, narrow too.
    let calls = std::mem::take(&mut app.activity);
    app.activity = vec![waiting(
        22,
        json!({ "session_id": 9, "tool": "write_file", "summary": "Change /etc/nginx/sites-available/blog",
                "command": null, "created_at": unix_now(), "reason": "Serve the blog over HTTPS",
                "change": { "diff": "--- a
+++ b
-listen 80;
+listen 443 ssl;", "notes": ["Checked with `nginx -t`"],
                            "floor": null } }),
    )];
    for size in [(120, 32), (80, 30)] {
        shows(
            &drawn(&app, size, DARK),
            &[
                "Why: Serve the blog over HTTPS",
                "-listen 80;",
                "+listen 443 ssl;",
                "Note: Checked with nginx -t",
            ],
        );
    }
    app.activity = calls;

    // Narrow, the clients and the calls stack; `c` shows how to connect instead.
    let narrow = drawn(&app, (80, 24), DARK);
    shows(
        &narrow,
        &["claude-code/2.1.290", "systemctl reload nginx", "c connect"],
    );
    assert!(!text(&narrow).contains("https://web-01:7439/mcp"));
    app.connection_details = true;
    shows(
        &drawn(&app, (80, 40), DARK),
        &[
            "Address  https://web-01:7439/mcp",
            "https://web-01.lan:7439/mcp",
            "· Default (asks about each new client)",
            "  9f2c",
            "· laptop codex",
            "  7d417d41",
            "New accesses: in the Web UI's console.",
            "Ask about      Per access",
        ],
    );
    app.connection_details = false;

    // Inline, over SSH: the console in the footer.
    shows(
        &drawn_inline(&app, 80, Vec::new()),
        &[" MINION ", "claude-code/2.1.290"],
    );

    // A client asking to connect comes first.
    app.connections = vec![Connection {
        id: 4,
        kind: "minion".into(),
        address: "10.0.0.4".into(),
        user: "codex/0.98.0".into(),
        key: String::new(),
        session_id: None,
        trusted: false,
        programs: Vec::new(),
        by_hand: false,
    }];
    shows(
        &drawn(&app, (120, 32), DARK),
        &[
            "◌ codex/0.98.0",
            "asks to connect",
            "◆ codex/0.98.0 at 10.0.0.4 asks to use Kelpy's tools; it starts with Read-only · Ask.",
            "Ctrl+Y allow · Ctrl+N refuse",
        ],
    );

    // F7: Kelpy's own conversations, as before.
    app.console_hidden = true;
    let own = text(&drawn(&app, (120, 32), DARK));
    assert!(
        own.contains("Harden SSH") && !own.contains(" MINION "),
        "{own}"
    );
}

#[test]
fn the_minion_console_marks_the_access_chosen_and_shows_its_keys() {
    let mut app = serving();
    app.console_focus = crate::app::ConsoleFocus::Accesses;
    app.access_cursor = 1;
    let wide = drawn(&app, (120, 32), DARK);
    shows(
        &wide,
        &[
            "› laptop codex",
            "· Default (asks about each new client)",
            "Tab clients · ↑↓ access · n new token · x remove · f ask about each client",
        ],
    );
    // Not the client's keys while the accesses have them.
    assert!(!text(&wide).contains("d disconnect"));
    shows(
        &drawn(&app, (80, 24), DARK),
        &["n new token · x remove · f ask"],
    );
    // From what new clients start with, `f` asks about every new client.
    app.console_focus = crate::app::ConsoleFocus::NewClients;
    app.minion.as_mut().unwrap().confirm = true;
    shows(
        &drawn(&app, (120, 32), DARK),
        &[
            "Tab accesses",
            "Ask about      Every client f change",
            "f ask about each client",
        ],
    );
}

#[test]
fn minion_modes_window_lists_each_access_with_its_token() {
    let mut app = serving();
    let lines: String = minion_lines(&app, DARK)
        .iter()
        .map(|line| line.to_string() + "\n")
        .collect();
    for expected in [
        "Address      https://web-01:7439/mcp",
        "             https://web-01.lan:7439/mcp",
        "Accesses     Default: 9f2c (asks about each new client)",
        "             laptop codex: 7d417d41",
        "Ask about    the new clients of the accesses that ask",
        "n twice gives the access chosen a new token and drops its clients",
    ] {
        assert!(lines.contains(expected), "{expected}\n{lines}");
    }
    assert!(!lines.contains("Token"));
    app.minion.as_mut().unwrap().confirm = true;
    let lines: String = minion_lines(&app, DARK)
        .iter()
        .map(|line| line.to_string() + "\n")
        .collect();
    assert!(
        lines.contains("every new client, whatever its access"),
        "{lines}"
    );
}

/// Where `needle` starts on the screen, as its column and row.
fn found(buffer: &Buffer, needle: &str) -> (u16, u16) {
    let screen = text(buffer);
    for (y, row) in screen.lines().enumerate() {
        if let Some(at) = row.find(needle) {
            let x = row[..at].chars().count();
            return (u16::try_from(x).unwrap(), u16::try_from(y).unwrap());
        }
    }
    panic!("{needle}\n{screen}");
}

#[test]
fn the_minion_console_shows_the_pairing_code_the_temporary_accesses_and_full_trust() {
    let mut app = serving();
    let expires_at = unix_now() + 600;
    let until = chrono::DateTime::from_timestamp(expires_at, 0)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%H:%M")
        .to_string();
    let minion = app.minion.as_mut().unwrap();
    minion.pairing = Some(MinionPairing {
        code: "ABCD-EFGH".into(),
        expires_at,
    });
    minion.accesses.push(MinionAccess {
        id: "p1".into(),
        name: "Paired client".into(),
        token: "5b0e".into(),
        created_at: 0,
        confirm: false,
        temporary: true,
    });
    app.clients[0].trusted = true;
    app.console_focus = crate::app::ConsoleFocus::Accesses;
    let wide = drawn(&app, (130, 40), DARK);
    let pairing = format!("Pairing code ABCD-EFGH until {until}  O void");
    shows(
        &wide,
        &[
            pairing.as_str(),
            "· Paired client (temporary)",
            "o makes a pairing code for one client.",
            "f ask about each client · o pairing code · O void code",
            "FULL TRUST · Full · Auto",
        ],
    );
    assert!(!text(&wide).contains("Default (temporary)"));
    let (x, y) = found(&wide, "ABCD-EFGH");
    assert_eq!(wide[(x, y)].fg, DARK.accent());
    let (x, y) = found(&wide, "FULL TRUST");
    assert_eq!(wide[(x, y)].fg, DARK.warn());

    // Narrow, behind `c`, in fewer words.
    app.connection_details = true;
    let narrow = drawn(&app, (99, 40), DARK);
    shows(
        &narrow,
        &[
            "Pairing code ABCD-EFGH",
            "· Paired client (temporary)",
            "FULL TRUST",
            "f ask · o pairing · O void",
        ],
    );
    app.connection_details = false;

    // The client chosen: its Full trust taken back in one press, else given in two, with what the second does.
    app.console_focus = crate::app::ConsoleFocus::Clients;
    shows(
        &drawn(&app, (130, 40), DARK),
        &["d disconnect · u end full trust"],
    );
    app.clients[0].trusted = false;
    let wide = drawn(&app, (130, 40), DARK);
    shows(&wide, &["d disconnect · u full trust"]);
    assert!(!text(&wide).contains("FULL TRUST"));
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    let armed = drawn(&app, (130, 40), DARK);
    let warning = " u again: Full trust for claude-code: its calls run without asking, the floor included · any \
                   other key: no";
    shows(&armed, &[warning]);
    let (x, y) = found(&armed, "u again");
    assert_eq!(armed[(x, y)].fg, DARK.warn());
    assert!(armed[(x, y)].modifier.contains(Modifier::BOLD));

    // Without a code, nothing to void.
    app.minion.as_mut().unwrap().pairing = None;
    app.armed = None;
    app.console_focus = crate::app::ConsoleFocus::Accesses;
    let wide = text(&drawn(&app, (130, 40), DARK));
    assert!(
        wide.contains("o pairing code") && !wide.contains("O void"),
        "{wide}"
    );
    assert!(!wide.contains("Pairing code"), "{wide}");
}

#[test]
fn minion_modes_window_shows_the_pairing_code_and_the_temporary_accesses() {
    let mut app = serving();
    let expires_at = unix_now() + 600;
    let minion = app.minion.as_mut().unwrap();
    minion.pairing = Some(MinionPairing {
        code: "ABCD-EFGH".into(),
        expires_at,
    });
    minion.accesses[1].temporary = true;
    let lines: String = minion_lines(&app, DARK)
        .iter()
        .map(|line| line.to_string() + "\n")
        .collect();
    for expected in [
        "Pairing code ABCD-EFGH until ",
        ", for one client",
        "laptop codex (temporary): 7d41",
        "o makes a pairing code that one client exchanges for a temporary access",
    ] {
        assert!(lines.contains(expected), "{expected}\n{lines}");
    }
    assert!(!lines.contains("Default (temporary)"));
}
