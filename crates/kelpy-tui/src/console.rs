//! Minion mode's console, in place of the conversations while Kelpy serves as a minion: how to connect, what new
//! clients start with, the clients and their calls, live, and what waits for a decision. The terminal's own
//! background stays, for legibility; violet marks Minion mode: the band on top, the pill, the clients' names. Two
//! columns where they fit, else one, with how to connect behind `c`.

use chrono::{Local, TimeZone};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Padding, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, ConsoleFocus};
use crate::model::{Action, ActionState, Minion};
use crate::theme::Theme;
use crate::transcript::{Keys, action_lines};
use crate::ui::{access_name, approval_name, span_of};

/// From this many columns, how to connect shows beside the clients and their calls.
pub const TWO_COLUMNS: u16 = 100;
/// The left column's width.
const LEFT: u16 = 44;
/// From this many rows, the console says what Minion mode is under its band, with rows of air.
const TALL: u16 = 16;
/// What Minion mode is, under the band.
const WHAT: &str = " Minion mode uses no AI model and consumes no tokens: each client's own model decides what to do.";
/// The columns of a call: its time, its client, its tool.
/// A call's date (`Dec 10 2026`), its time under it, and a space.
const TIME: usize = 12;
const CLIENT: usize = 12;
const TOOL: usize = 15;
/// Under this many columns, the calls show without their tool.
const WITH_TOOL: usize = 56;

pub fn draw(frame: &mut Frame, app: &App, theme: Theme, area: Rect) {
    let Some(minion) = &app.minion else {
        return;
    };
    let line = |y: u16| Rect {
        y,
        height: 1,
        ..area
    };
    if area.height == 0 {
        return;
    }
    frame.render_widget(
        Paragraph::new(band(app, minion, theme, area.width))
            .style(Style::new().bg(theme.minion_band())),
        line(area.y),
    );
    let tall = area.height >= TALL;
    let mut top = area.y + 1;
    if tall {
        frame.render_widget(
            Paragraph::new(Line::styled(WHAT, Style::new().fg(theme.dim()))),
            line(top),
        );
        top += 2;
    }
    let foot = foot(app, theme, usize::from(area.width));
    let foot_height = u16::try_from(foot.len()).unwrap_or(1).min(area.height);
    let foot_y = area.bottom().saturating_sub(foot_height);
    frame.render_widget(
        Paragraph::new(foot),
        Rect {
            y: foot_y,
            height: foot_height,
            ..area
        },
    );
    let air = u16::from(tall);
    let body = Rect {
        x: area.x + 1,
        y: top,
        width: area.width.saturating_sub(2),
        height: foot_y.saturating_sub(top + air),
    };
    if body.height == 0 || top >= foot_y {
        return;
    }
    if area.width >= TWO_COLUMNS && body.height >= 12 {
        two_columns(frame, app, minion, theme, body);
    } else {
        one_column(frame, app, minion, theme, body);
    }
}

/// The band on top: Kelpy, the pill, this computer, since when.
fn band(app: &App, minion: &Minion, theme: Theme, width: u16) -> Line<'static> {
    let on = Style::new()
        .fg(theme.on_minion_band())
        .bg(theme.minion_band());
    let server = if app.banner.server.is_empty() {
        "This computer".to_owned()
    } else {
        app.banner.server.clone()
    };
    let since = (minion.since > 0)
        .then(|| clock(minion.since, "%H:%M"))
        .map(|at| format!("since {at}"));
    let (what, right) = if width >= TWO_COLUMNS {
        let idle = minion
            .idle_close
            .map(|idle| format!(" · closes after {} without calls", span_of(idle)));
        (
            format!(
                "Clients you allow can work on {} using Kelpy",
                if app.banner.server.is_empty() {
                    "this computer"
                } else {
                    &server
                }
            ),
            [since, idle].into_iter().flatten().collect::<String>(),
        )
    } else {
        (
            format!("{server} · :{}", minion.port),
            since.unwrap_or_default(),
        )
    };
    let mut spans = vec![
        Span::styled(" kelpy", on.bold()),
        Span::styled("_", on.fg(theme.accent()).bold()),
        Span::styled("  ", on),
        Span::styled(
            " MINION ",
            Style::new().fg(theme.on_chip()).bg(theme.minion()).bold(),
        ),
        Span::styled("  ", on),
        Span::styled(what, on),
    ];
    let used: usize = spans.iter().map(|span| span.content.width()).sum();
    let right = format!("{right} ");
    let gap = usize::from(width).saturating_sub(used + right.width());
    if gap > 0 {
        spans.push(Span::styled(" ".repeat(gap), on));
        spans.push(Span::styled(right, on));
    }
    Line::from(spans)
}

/// Wide: how to connect and what new clients start with on the left; the clients and their calls on the right.
fn two_columns(frame: &mut Frame, app: &App, minion: &Minion, theme: Theme, body: Rect) {
    let left = Rect {
        width: LEFT.min(body.width / 2),
        ..body
    };
    let right = Rect {
        x: left.right() + 1,
        width: body.right().saturating_sub(left.right() + 1),
        ..body
    };
    let inner = usize::from(left.width.saturating_sub(4)).max(1);
    let connect = connect_lines(minion, theme);
    let connect_height = (rows(&connect, inner) + 2).min(left.height);
    boxed(
        frame,
        theme,
        (" Connect ", None),
        connect,
        false,
        Rect {
            height: connect_height,
            ..left
        },
    );
    let starts = new_client_lines(app, minion, theme);
    let starts_height = (rows(&starts, inner) + 2).min(left.height - connect_height);
    boxed(
        frame,
        theme,
        (" New clients start with ", None),
        starts,
        app.console_focus == ConsoleFocus::NewClients,
        Rect {
            y: left.y + connect_height,
            height: starts_height,
            ..left
        },
    );

    let width = usize::from(right.width.saturating_sub(4));
    let clients = client_lines(app, theme, width);
    let clients_height = (u16::try_from(clients.len()).unwrap_or(u16::MAX) + 2)
        .min(right.height / 2)
        .max(3.min(right.height));
    let count = app.clients.len();
    let asking = minion_asking(app);
    let mut told = vec![format!("{count} connected")];
    if asking > 0 {
        told.push(format!("{asking} asking"));
    }
    boxed(
        frame,
        theme,
        (" Clients ", Some(format!(" {} ", told.join(" · ")))),
        clients,
        app.console_focus == ConsoleFocus::Clients,
        Rect {
            height: clients_height,
            ..right
        },
    );
    let mut activity = Rect {
        y: right.y + clients_height,
        height: right.height - clients_height,
        ..right
    };
    // A call waiting, above the calls: everything the decision rests on, as in its conversation.
    if let Some((title, lines)) = waiting_lines(app, theme, width) {
        let whole = rows(&lines, width.max(1)) + 2;
        let height = whole
            .min(activity.height * 2 / 3)
            .max(3.min(activity.height));
        let hint = (height < whole).then(|| " the rest in its conversation: F7 ".to_owned());
        boxed(
            frame,
            theme,
            (&title, hint),
            lines,
            true,
            Rect { height, ..activity },
        );
        activity.y += height;
        activity.height -= height;
    }
    let calls = activity_lines(
        app,
        theme,
        width,
        usize::from(activity.height.saturating_sub(2)),
    );
    boxed(
        frame,
        theme,
        (
            " Activity ",
            Some(" every call, live; the Command log has the rest ".to_owned()),
        ),
        calls,
        false,
        activity,
    );
}

/// Narrow, or inline: the clients, then their calls or, with `c`, how to connect.
fn one_column(frame: &mut Frame, app: &App, minion: &Minion, theme: Theme, body: Rect) {
    let width = usize::from(body.width);
    let mut lines = client_lines(app, theme, width);
    lines.push(Line::default());
    if app.connection_details {
        lines.extend(connect_lines(minion, theme));
        lines.push(Line::default());
        lines.extend(new_client_lines(app, minion, theme));
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
        return;
    }
    if let Some((title, waiting)) = waiting_lines(app, theme, width) {
        lines.push(Line::styled(
            title.trim().to_owned(),
            Style::new().fg(theme.warn()).bold(),
        ));
        lines.extend(waiting);
        lines.push(Line::default());
    }
    let room = usize::from(body.height).saturating_sub(lines.len());
    lines.extend(activity_lines(app, theme, width, room));
    frame.render_widget(Paragraph::new(lines), body);
}

/// The call that waits for a decision, if one does: a title naming its client, and the call as its conversation
/// shows it while it waits (why, its command, its risk, its change with the diff and notes), `width` wide. The foot
/// has the keys.
fn waiting_lines(app: &App, theme: Theme, width: usize) -> Option<(String, Vec<Line<'static>>)> {
    let action = app.console_waiting()?;
    let client = app.client_of(action.session_id).map_or("?", short);
    Some((
        format!(" {client} asks for approval "),
        action_lines(action, width, theme, Keys::None),
    ))
}

/// A rounded panel titled `title`, with `hint` at the right of its top edge; violet while its keys are the ones.
fn boxed(
    frame: &mut Frame,
    theme: Theme,
    (title, hint): (&str, Option<String>),
    lines: Vec<Line<'static>>,
    focused: bool,
    area: Rect,
) {
    if area.height < 2 {
        return;
    }
    let edge = if focused { theme.minion() } else { theme.dim() };
    let mut block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(edge))
        .padding(Padding::horizontal(1))
        .title(Span::styled(
            title.to_owned(),
            Style::new().fg(theme.strong()).bold(),
        ));
    if let Some(hint) = hint {
        block = block.title(Line::styled(hint, Style::new().fg(theme.dim())).right_aligned());
    }
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// How many rows `lines` take, wrapped at `width`.
fn rows(lines: &[Line<'_>], width: usize) -> u16 {
    let count: usize = lines
        .iter()
        .map(|line| line.width().max(1).div_ceil(width))
        .sum();
    u16::try_from(count).unwrap_or(u16::MAX)
}

/// Where clients connect, with what, and how they trust the certificate.
fn connect_lines(minion: &Minion, theme: Theme) -> Vec<Line<'static>> {
    let (text, dim) = (Style::new().fg(theme.text()), Style::new().fg(theme.dim()));
    let field = |name: &str, value: String| {
        Line::from(vec![
            Span::styled(format!("{name:<9}"), dim),
            Span::styled(value, text),
        ])
    };
    let mut lines: Vec<Line<'static>> = minion
        .urls
        .iter()
        .enumerate()
        .map(|(index, url)| field(if index == 0 { "Address" } else { "" }, url.clone()))
        .collect();
    lines.push(field("Token", minion.token.clone()));
    if minion.local {
        lines.push(field(
            "Plain",
            "this computer only, over HTTP: through an SSH tunnel".to_owned(),
        ));
    } else if minion.ca_pem.is_some() {
        lines.push(field(
            "CA",
            "data/minion-ca.pem, to trust on the clients".to_owned(),
        ));
        lines.push(field("SHA-256", minion.fingerprint.clone()));
    } else {
        lines.push(field("SHA-256", format!("{} (yours)", minion.fingerprint)));
    }
    lines.push(Line::styled(
        "Clients send the token as Authorization: Bearer <token>. The Web UI's console has the lines for \
         Claude Code and Codex, ready to copy.",
        dim,
    ));
    lines
}

/// What new clients start with, and who connects without asking.
fn new_client_lines(app: &App, minion: &Minion, theme: Theme) -> Vec<Line<'static>> {
    let (text, dim) = (Style::new().fg(theme.text()), Style::new().fg(theme.dim()));
    let (access, approval) = app.starting_modes();
    let mut lines = vec![
        Line::from(vec![
            Span::styled("System access  ", dim),
            Span::styled(format!("{:<11}", access_name(access)), text.bold()),
            Span::styled("a change", dim),
        ]),
        Line::from(vec![
            Span::styled("Approval mode  ", dim),
            Span::styled(format!("{:<11}", approval_name(approval)), text.bold()),
            Span::styled("p change", dim),
        ]),
    ];
    if !minion.allowed.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("No question    ", dim),
            Span::styled(minion.allowed.join(", "), text),
        ]));
    }
    lines.push(Line::styled(
        "At start: --minion-access, --minion-approval",
        dim,
    ));
    lines
}

/// The clients asking to connect, then those connected, each with its conversation's modes and its calls.
fn client_lines(app: &App, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let (strong, dim, warn) = (
        Style::new().fg(theme.strong()).bold(),
        Style::new().fg(theme.dim()),
        Style::new().fg(theme.warn()),
    );
    let mut lines = Vec::new();
    for asking in app
        .connections
        .iter()
        .filter(|connection| connection.kind == "minion")
    {
        lines.push(Line::from(vec![
            Span::styled("◌ ", warn),
            Span::styled(cell(&asking.user, 22), strong),
            Span::styled(cell(&asking.address, 16), dim),
            Span::styled("asks to connect", warn),
        ]));
    }
    let (start_access, start_approval) = app.starting_modes();
    for (index, client) in app.clients.iter().enumerate() {
        let chosen = app.console_focus == ConsoleFocus::Clients && index == app.client_cursor;
        let mut spans = vec![
            if chosen {
                Span::styled("› ", Style::new().fg(theme.minion()).bold())
            } else {
                Span::styled("● ", Style::new().fg(theme.good()))
            },
            Span::styled(cell(&client.user, 22), strong),
            Span::styled(cell(&client.address, 16), dim),
        ];
        match app.client_session(client) {
            Some(session) => {
                let access =
                    Style::new().fg(if session.access == kelpy_core::agent::Access::Full {
                        theme.warn()
                    } else {
                        theme.text()
                    });
                spans.push(Span::styled(access_name(session.access), access));
                spans.push(Span::styled(" · ", dim));
                spans.push(Span::styled(
                    approval_name(session.approval),
                    Style::new().fg(theme.text()),
                ));
                let calls: Vec<&Action> = app
                    .activity
                    .iter()
                    .filter(|action| action.session_id == session.id)
                    .collect();
                let last = calls
                    .first()
                    .map(|action| format!(" · {}", clock(action.created_at, "%H:%M")))
                    .unwrap_or_default();
                let plural = if calls.len() == 1 { "call" } else { "calls" };
                spans.push(Span::styled(
                    format!("  {} {plural}{last}", calls.len()),
                    dim,
                ));
            }
            None => spans.push(Span::styled(
                format!(
                    "{} · {} from its first call",
                    access_name(start_access),
                    approval_name(start_approval)
                ),
                dim,
            )),
        }
        let mut line = Line::from(spans);
        if chosen {
            line = line.style(Style::new().bg(theme.chip()));
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(Line::styled(
            cut(
                "No client yet: connect one with an address and the token.",
                width,
            ),
            dim,
        ));
    }
    lines
}

/// The minion's clients asking to connect.
fn minion_asking(app: &App) -> usize {
    app.connections
        .iter()
        .filter(|connection| connection.kind == "minion")
        .count()
}

/// The clients' calls, newest first, each on two rows (its date, then its time with its reason), in at most `room`
/// rows `width` wide.
fn activity_lines(app: &App, theme: Theme, width: usize, room: usize) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme.dim());
    let mut lines = Vec::new();
    for action in &app.activity {
        if lines.len() >= room {
            break;
        }
        let client = app.client_of(action.session_id).map_or("?", short);
        let (result, style) = outcome(action, theme);
        let tool = if width >= WITH_TOOL { TOOL } else { 0 };
        let room_for_what = width.saturating_sub(TIME + CLIENT + tool + 2 + result.width());
        lines.push(Line::from(vec![
            Span::styled(cell(&clock(action.created_at, "%b %-d %Y"), TIME), dim),
            Span::styled(cell(client, CLIENT), Style::new().fg(theme.minion())),
            Span::styled(cell(&action.tool, tool), Style::new().fg(theme.text())),
            Span::styled(
                cell(&what(action), room_for_what),
                Style::new().fg(theme.strong()),
            ),
            Span::raw("  "),
            Span::styled(result, style),
        ]));
        // The time under the date, as in the Web UI; the reason beside it.
        if lines.len() < room {
            let mut under = vec![Span::styled(
                cell(&clock(action.created_at, "%H:%M:%S"), TIME),
                dim,
            )];
            if !action.reason.is_empty() {
                under.push(Span::styled(
                    cut(&format!("↳ {}", action.reason), width.saturating_sub(TIME)),
                    dim.italic(),
                ));
            }
            lines.push(Line::from(under));
        }
    }
    if lines.is_empty() && room > 0 {
        lines.push(Line::styled(
            cut(
                "No calls yet: each client's calls show here as they come, with why it made them.",
                width,
            ),
            dim,
        ));
    }
    lines
}

/// What a call does: the first line of a command the client wrote, else what it does in one line (an inspection's
/// own commands are Kelpy's, and say less).
fn what(action: &Action) -> String {
    action
        .command
        .as_deref()
        .filter(|_| action.tool == "run_command")
        .and_then(|command| command.lines().next())
        .unwrap_or(&action.summary)
        .to_owned()
}

/// How a call went, and its colour.
fn outcome(action: &Action, theme: Theme) -> (String, Style) {
    let (good, bad, warn) = (
        Style::new().fg(theme.good()),
        Style::new().fg(theme.bad()),
        Style::new().fg(theme.warn()),
    );
    match action.state {
        ActionState::Waiting => ("◌ waiting".to_owned(), warn),
        ActionState::Running => ("… running".to_owned(), Style::new().fg(theme.accent())),
        ActionState::Done => match action.exit_code {
            Some(code) if code != 0 => (format!("✗ exit {code}"), bad),
            _ => {
                let took = action
                    .duration_ms
                    .filter(|&ms| ms >= 100)
                    .map(|ms| format!(" {:.1} s", ms as f64 / 1000.0))
                    .unwrap_or_default();
                (format!("✓{took}"), good)
            }
        },
        ActionState::Failed => ("✗ failed".to_owned(), bad),
        ActionState::Denied => ("✗ denied".to_owned(), bad),
        ActionState::Uncertain => ("? not known".to_owned(), warn),
    }
}

/// The last rows: a client asking, else a call waiting, else what else needs you; then the keys.
fn foot(app: &App, theme: Theme, width: usize) -> Vec<Line<'static>> {
    let chip = Style::new().fg(theme.on_chip()).bg(theme.warn_chip());
    let mut lines = Vec::new();
    if let Some(asking) = app.connections.first() {
        let text = if asking.kind == "minion" {
            let (access, approval) = app.starting_modes();
            format!(
                " ◆ {} at {} asks to use Kelpy's tools; it starts with {} · {}. Allow it only if you started it.",
                asking.user,
                asking.address,
                access_name(access),
                approval_name(approval)
            )
        } else {
            format!(
                " ◆ SSH: {} from {} with {} asks to connect. Allow only if it is you or someone you work with now.",
                asking.user, asking.address, asking.key
            )
        };
        lines.push(chip_line(
            &text,
            " Ctrl+Y allow · Ctrl+N refuse ",
            width,
            chip,
        ));
    } else if let Some(action) = app.console_waiting() {
        let client = app.client_of(action.session_id).map_or("?", short);
        let why = action
            .risk
            .as_deref()
            .map(|risk| format!(" · {risk}"))
            .unwrap_or_default();
        let text = format!(
            " ◆ {client}: {}{why} · asked on the client too",
            what(action)
        );
        lines.push(chip_line(
            &text,
            " Ctrl+Y approve · Ctrl+N deny ",
            width,
            chip,
        ));
    } else if let Some(session) = app
        .waiting_elsewhere()
        .filter(|session| session.minion.is_none())
    {
        lines.push(Line::styled(
            cut(
                &format!(
                    " An action waits for your approval in \"{}\": F7 Kelpy's own conversations",
                    session.title
                ),
                width,
            ),
            chip.bold(),
        ));
    } else if let Some(notice) = &app.notice {
        lines.push(Line::styled(
            cut(&format!(" {notice}"), width),
            Style::new().fg(theme.bad()).bold(),
        ));
    }
    lines.push(keys(app, theme, width));
    lines
}

/// `text` on the chip's colour, cut to leave room for `keys` at the right end.
fn chip_line(text: &str, keys: &str, width: usize, chip: Style) -> Line<'static> {
    let room = width.saturating_sub(keys.width());
    Line::from(vec![
        Span::styled(cell(text, room), chip),
        Span::styled(keys.to_owned(), chip.bold()),
    ])
}

/// The console's keys that fit, and how to quit.
fn keys(app: &App, theme: Theme, width: usize) -> Line<'static> {
    let mut keys = vec![match app.console_focus {
        ConsoleFocus::Clients => "Tab new clients",
        ConsoleFocus::NewClients => "Tab clients",
    }];
    if app.console_focus == ConsoleFocus::Clients && app.clients.len() > 1 {
        keys.push("↑↓ client");
    }
    let disconnect = app.console_focus == ConsoleFocus::Clients && !app.clients.is_empty();
    // Narrow, the keys that matter most first, in fewer words.
    if width < usize::from(TWO_COLUMNS) {
        keys.push("a/p modes");
        keys.push(if app.connection_details {
            "c calls"
        } else {
            "c connect"
        });
        keys.push("F7 conversations");
    } else {
        keys.extend(["a access", "p approval", "F7 Kelpy's own conversations"]);
    }
    if disconnect {
        keys.push("d disconnect");
    }
    keys.extend(["t turn off", "n new token"]);
    let quit = if app.stops_runtime {
        "Ctrl+Q stop Kelpy"
    } else {
        "Ctrl+Q quit"
    };
    let room = width.saturating_sub(2);
    let mut used = quit.width();
    let mut shown: Vec<&str> = keys
        .into_iter()
        .take_while(|key| {
            used += key.width() + 3;
            used <= room
        })
        .collect();
    shown.push(quit);
    Line::styled(
        format!(" {}", shown.join(" · ")),
        Style::new().fg(theme.dim()),
    )
}

/// A client's short name, as `claude-code` for `claude-code/2.1 at 192.0.2.7`.
fn short(client: &str) -> &str {
    let name = client.split(" at ").next().unwrap_or(client);
    name.split('/').next().unwrap_or(name)
}

/// `at` on this computer's clock, as `format`.
fn clock(at: i64, format: &str) -> String {
    Local
        .timestamp_opt(at, 0)
        .single()
        .map_or_else(String::new, |at| at.format(format).to_string())
}

/// `text` in a cell `width` columns wide: cut with `…`, else padded, with a column of air after it.
fn cell(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let fitted = cut(text, width.saturating_sub(1));
    let pad = width.saturating_sub(fitted.width());
    format!("{fitted}{}", " ".repeat(pad))
}

/// `text` cut to `width` columns, ending with `…` when cut.
fn cut(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut cut = String::new();
    for char in text.chars() {
        if cut.width() + char.to_string().width() + 1 > width {
            break;
        }
        cut.push(char);
    }
    if width > 0 {
        cut.push('…');
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_are_cut_or_padded_to_their_width() {
        assert_eq!(cell("claude-code", 12), "claude-code ");
        assert_eq!(cell("a-very-long-client-name", 8), "a-very… ");
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(short("claude-code/2.1.290 at 192.0.2.7"), "claude-code");
        assert_eq!(short("inspector"), "inspector");
    }
}
