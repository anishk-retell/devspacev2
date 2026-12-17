//! Display the command guide without starting or changing workers.

use std::io;

use ratatui::style::{Color, Stylize};
use ratatui::text::{Line, Span};

use crate::ui::inline::{self, Page, Panel};
use crate::ui::{self, theme};

/// The guide is not stretched across very wide terminals.
const MAX_WIDTH: u16 = 108;
/// Narrowest guide that shows commands and descriptions in two columns.
const COMMAND_COLUMNS_WIDTH: u16 = 76;
/// Narrowest guide that shows the alias and control panels side by side.
const SIDE_BY_SIDE_WIDTH: u16 = 96;
/// Width of the command column, including the gap after it.
const COMMAND_COLUMN: usize = 20;

struct Entry {
    command: &'static str,
    label: &'static str,
    description: &'static str,
    color: Color,
}

fn entries() -> [Entry; 11] {
    let entry = |command, label, description, color| Entry {
        command,
        label,
        description,
        color,
    };
    [
        entry(
            "ds init",
            "Set up",
            "Run in an empty directory. Clone both repos with 20 commits of history and run npm \
             ci in each, in parallel. Write CLAUDE.md and AGENTS.md, and create .devspace_uds/.",
            Color::Cyan,
        ),
        entry(
            "ds start",
            "Start / attach",
            "Start missing workers. Reattach to running workers and replay their logs without \
             restarting them.",
            Color::Green,
        ),
        entry(
            "ds start none",
            "View logs",
            "Replay and stream existing workers only. Never start servers; stopped workers show \
             Not running.",
            Color::Cyan,
        ),
        entry(
            "ds start be",
            "Restart backend",
            "Restart only the backend; keep the frontend running and show both log panes.",
            theme::purple(),
        ),
        entry(
            "ds start fe",
            "Restart frontend",
            "Restart only the frontend; keep the backend running and show both log panes.",
            theme::blue(),
        ),
        entry(
            "ds start all",
            "Restart both",
            "Restart both workers. Stopped targets are simply started.",
            Color::Yellow,
        ),
        entry(
            "ds stop",
            "Shut down",
            "Stop all running workers and their Node/npm processes. Safe to repeat when none are \
             running.",
            Color::Red,
        ),
        entry(
            "ds stop be",
            "Stop selected",
            "Stop only backend. Use fe / frontend for frontend, all for both, or combine targets: \
             stop be fe.",
            theme::purple(),
        ),
        entry(
            "ds squash <repo|PR-URL>",
            "Squash a copy",
            "Copy retell-backend or retell-dashboard-v2 without node_modules, or fetch a GitHub PR. \
             Leave the changes unstaged in a temporary directory with no remotes and print its path.",
            Color::Green,
        ),
        entry(
            "ds clean",
            "Delete squashed copies",
            "Delete all local and PR copies created by ds squash in the temporary directory, including any edits.",
            Color::Green,
        ),
        entry(
            "ds help",
            "Command guide",
            "Show this guide. No AWS environment or running workers required.",
            Color::Cyan,
        ),
    ]
}

pub fn run() -> u8 {
    match guide().print() {
        Ok(()) => 0,
        // The reader, e.g. a pager, stopped reading early.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            eprintln!("Could not print the guide: {error}");
            1
        }
    }
}

fn guide() -> Page {
    let width = inline::console_width().min(MAX_WIDTH);
    let mut page = Page::new(width);
    page.panel(&intro());
    page.panel(&commands(width));
    if width >= SIDE_BY_SIDE_WIDTH {
        page.columns(&aliases(), &controls());
    } else {
        page.panel(&aliases());
        page.panel(&controls());
    }
    page.panel(&first_run());
    let pointers = "Read more: README.md  ·  Argument reference: ds start --help";
    page.line(&Line::from(pointers).dim());
    page
}

fn intro() -> Panel {
    let title = vec![
        "DEV".fg(theme::purple()).bold(),
        "SPACE".fg(theme::blue()).bold(),
    ];
    let body = vec![
        Line::from(title),
        Line::from("Your local Retell development workspace").bold(),
        Line::from("Backend + dashboard · setup, run, restart, and stop").dim(),
    ];
    panel().border_style(theme::purple()).body(body)
}

fn commands(width: u16) -> Panel {
    let panel = panel()
        .title(Line::from("COMMANDS".bold()))
        .border_style(Color::DarkGray);
    let mut body = Vec::new();
    if width < COMMAND_COLUMNS_WIDTH {
        for entry in entries() {
            body.push(Line::from(entry.command.fg(entry.color).bold()));
            body.push(Line::from(entry.description));
            body.push(Line::default());
        }
        body.pop();
        return panel.body(body);
    }

    let description_width = panel.inner_width(width).saturating_sub(COMMAND_COLUMN);
    for entry in entries() {
        let command = format!("{:<COMMAND_COLUMN$}", entry.command);
        body.push(Line::from(vec![
            command.fg(entry.color).bold(),
            entry.label.bold(),
        ]));
        let description = ui::glyphs(&Line::from(entry.description));
        for row in ui::wrap(&description, description_width) {
            let mut indented = vec![Span::raw(" ".repeat(COMMAND_COLUMN))];
            indented.extend(row.spans);
            body.push(Line::from(indented));
        }
        body.push(Line::default());
    }
    body.pop();
    panel.body(body)
}

fn aliases() -> Panel {
    let body = vec![
        described("be / backend".fg(theme::purple()).bold(), "  Backend"),
        described("fe / frontend".fg(theme::blue()).bold(), "  Frontend"),
        described("all".fg(Color::Yellow).bold(), "  Both workers"),
        Line::default(),
        described(
            "ds start be fe".bold(),
            " and ds stop be fe accept multiple targets.",
        ),
        described(
            "none".fg(Color::Cyan).bold(),
            "  start only; use alone. No AWS or NVM required.",
        ),
    ];
    panel()
        .title(Line::from("WORKER ALIASES".fg(theme::blue())))
        .border_style(theme::blue())
        .body(body)
}

fn controls() -> Panel {
    let body = vec![
        described(
            "Ctrl+C".fg(Color::Yellow).bold(),
            "  Detach the dashboard; workers keep running.",
        ),
        described(
            "ds start none".fg(Color::Green).bold(),
            "  View existing workers in both log panes.",
        ),
        described(
            "ds stop".fg(Color::Red).bold(),
            "  Stop all workers and servers.",
        ),
        Line::default(),
        described(
            "Detach before start / stop".bold(),
            ": only one coordinator can be attached at a time.",
        ),
    ];
    panel()
        .title(Line::from("TERMINAL CONTROLS".fg(theme::purple())))
        .border_style(theme::purple())
        .body(body)
}

fn first_run() -> Panel {
    let step = |name: &'static str| name.fg(Color::Cyan).bold();
    let body = vec![
        described(
            step("1  Prepare"),
            "  Set up Git access to the private RetellAI repos; install NVM and each repo's .nvmrc \
             Node version.",
        ),
        described(
            step("2  Initialize"),
            "  Run ds init in an empty directory.",
        ),
        described(
            step("3  Start"),
            "  Run ds start in your AWS vault environment. Dependencies reinstall only when \
             needed; both servers use npm run dev.",
        ),
    ];
    panel()
        .title(Line::from("FIRST RUN".fg(Color::DarkGray)))
        .border_style(Color::DarkGray)
        .body(body)
}

/// The guide's panels are more generously padded than the default.
fn panel() -> Panel {
    Panel::new().padding(2, 1)
}

/// A highlighted term followed by its plain-text explanation.
fn described(term: Span<'static>, explanation: &'static str) -> Line<'static> {
    Line::from(vec![term, Span::raw(explanation)])
}
