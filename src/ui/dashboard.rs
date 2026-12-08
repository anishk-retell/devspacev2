//! What the terminal UI shows: a header, one bottom-aligned log pane per
//! worker, and the summary left behind when the dashboard closes.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};

use super::inline::{self, Page, Panel};
use super::log_buffer::LogBuffer;
use super::{text, theme};
use crate::error::{Error, Result};
use crate::workers::Worker;

/// Narrowest pane whose title still has room for the repository name.
const REPOSITORY_TITLE_WIDTH: u16 = 48;
/// Rows of each worker's output kept on screen after a failure.
const DIAGNOSTIC_ROWS: usize = 6;
/// Summary column widths: the longest worker name and state, plus a gap.
const NAME_COLUMN: usize = 10;
const STATE_COLUMN: usize = 11;

/// The command the dashboard is running for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Start,
    Restart,
    Attach,
    Stop,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Start => "START",
            Self::Restart => "RESTART",
            Self::Attach => "ATTACH",
            Self::Stop => "STOP",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    Waiting,
    Attaching,
    Starting,
    Ready,
    Stopping,
    Stopped,
    Failed,
}

impl WorkerState {
    fn label(self) -> &'static str {
        match self {
            Self::Waiting => "WAITING",
            Self::Attaching => "ATTACHING",
            Self::Starting => "STARTING",
            Self::Ready => "READY",
            Self::Stopping => "STOPPING",
            Self::Stopped => "STOPPED",
            Self::Failed => "FAILED",
        }
    }

    fn style(self) -> Style {
        match self {
            Self::Waiting | Self::Stopped => Style::new().dim(),
            Self::Attaching => Style::new().fg(Color::Cyan),
            Self::Starting | Self::Stopping => Style::new().fg(Color::Yellow),
            Self::Ready => Style::new().fg(Color::Green),
            Self::Failed => Style::new().fg(Color::Red),
        }
    }
}

pub struct Pane {
    worker: Worker,
    pub state: WorkerState,
    /// PID of the worker's supervisor, once known.
    pub pid: Option<u32>,
    pub log: LogBuffer,
}

impl Pane {
    fn render(&self, frame: &mut Frame, area: Rect) {
        let accent = theme::accent(self.worker);
        let mut title = vec![Span::raw(" "), self.name()];
        if area.width >= REPOSITORY_TITLE_WIDTH {
            title.push(format!("  ·  {}", self.worker.repository()).dim());
        }
        title.push(Span::raw(" "));
        let mut status = vec![Span::raw(" "), self.status()];
        if let Some(pid) = self.pid {
            status.push(format!("  ·  PID {pid}").dim());
        }
        status.push(Span::raw(" "));
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(accent)
            .padding(Padding::horizontal(1))
            .title_top(title)
            .title_bottom(Line::from(status).right_aligned());
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let mut rows = self
            .log
            .tail(usize::from(inner.width), usize::from(inner.height));
        if rows.is_empty() {
            let placeholder = match self.state {
                WorkerState::Stopped => "Not running",
                _ => "Waiting for output…",
            };
            rows.push(Line::from(placeholder).dim());
        }
        // New output appears at the bottom; older rows scroll off the top.
        let height = u16::try_from(rows.len())
            .unwrap_or(u16::MAX)
            .min(inner.height);
        let bottom = Rect {
            y: inner.bottom() - height,
            height,
            ..inner
        };
        frame.render_widget(Paragraph::new(rows), bottom);
    }

    fn name(&self) -> Span<'static> {
        self.worker
            .name()
            .to_uppercase()
            .fg(theme::accent(self.worker))
            .bold()
    }

    fn status(&self) -> Span<'static> {
        Span::styled(format!("● {}", self.state.label()), self.state.style())
    }
}

pub struct Dashboard {
    action: Action,
    panes: Vec<Pane>,
    started: Instant,
    /// The latest notice, shown under the title.
    pub message: String,
}

impl Dashboard {
    pub fn new(workers: &[Worker], action: Action) -> Self {
        let panes = workers.iter().map(|&worker| Pane {
            worker,
            state: WorkerState::Waiting,
            pid: None,
            log: LogBuffer::default(),
        });
        Self {
            action,
            panes: panes.collect(),
            started: Instant::now(),
            message: "Connecting to workers…".to_owned(),
        }
    }

    /// The pane showing `worker`, if this dashboard has one.
    pub fn pane_mut(&mut self, worker: Worker) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|pane| pane.worker == worker)
    }

    pub fn render(&self, frame: &mut Frame) {
        let [header, logs, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        let [title_row, message_row] = Layout::vertical([Constraint::Length(1); 2]).areas(header);
        let elapsed = format!("{:.0}s ", self.started.elapsed().as_secs_f64());
        let [title, clock] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(u16::try_from(elapsed.len()).unwrap_or(u16::MAX)),
        ])
        .areas(title_row);
        let heading = Line::from(vec![
            " DEVSPACE".white().bold(),
            format!("  /  {}", self.action.label()).dim(),
        ]);
        frame.render_widget(heading, title);
        frame.render_widget(Line::from(elapsed).dim(), clock);
        frame.render_widget(status_row(&self.message, message_row.width), message_row);

        let columns = Layout::horizontal(self.panes.iter().map(|_| Constraint::Fill(1)));
        for (pane, area) in self.panes.iter().zip(columns.split(logs).iter()) {
            pane.render(frame, *area);
        }

        let hint = match self.action {
            Action::Stop => "Ctrl+C stop waiting",
            _ => "Ctrl+C detach · workers keep running",
        };
        frame.render_widget(status_row(hint, footer.width), footer);
    }

    /// What stays in the scrollback after the dashboard closes: each worker's
    /// final state and, after a failure, the last of its output.
    pub fn summary<T>(&self, outcome: &Result<T>) -> Page {
        let interrupted = matches!(outcome, Err(Error::Interrupted));
        let failed = outcome.is_err() && !interrupted;
        let footer = match outcome {
            Err(Error::Interrupted) if self.action != Action::Stop => {
                "Coordinator detached; workers left running."
            }
            Err(Error::Terminated) => "Coordinator terminated.",
            _ => &self.message,
        };

        let mut body: Vec<Line> = self.panes.iter().map(Pane::summary_row).collect();
        body.push(Line::from(footer.to_owned()).dim());
        let title = format!("DEVSPACE · {}", self.action.label()).bold();
        let border = if failed {
            Style::new().fg(Color::Red)
        } else {
            Style::new().dim()
        };
        let width = inline::console_width();
        let mut page = Page::new(width);
        let states = Panel::new()
            .title(Line::from(title).centered())
            .border_style(border);
        page.panel(&states.body(body));
        if failed {
            // Keep useful diagnostics after the alternate screen is restored.
            for pane in &self.panes {
                let output = Panel::new()
                    .title(Line::from(pane.worker.name()).centered())
                    .border_style(theme::accent(pane.worker));
                let rows = pane.log.tail(output.inner_width(width), DIAGNOSTIC_ROWS);
                if !rows.is_empty() {
                    page.panel(&output.body(rows));
                }
            }
        }
        page
    }
}

impl Pane {
    fn summary_row(&self) -> Line<'static> {
        let name = self.name();
        let state = self.state.label();
        let mut row = vec![
            Span::styled(format!("{:<NAME_COLUMN$}", name.content), name.style),
            Span::styled(format!("{state:<STATE_COLUMN$}"), self.state.style()),
        ];
        if let Some(pid) = self.pid {
            row.push(format!("PID {pid}").dim());
        }
        Line::from(row)
    }
}

/// A dim, single-row line that is cut with an ellipsis instead of wrapping.
fn status_row(text: &str, width: u16) -> Line<'static> {
    Line::from(text::ellipsize(&format!(" {text}"), usize::from(width))).dim()
}
