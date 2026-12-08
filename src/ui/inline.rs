//! Bordered panels printed into the normal terminal scrollback, as opposed to
//! the full-screen dashboard.

use std::io::{self, IsTerminal, Write};

use ratatui::backend::IntoCrossterm;
use ratatui::buffer::{Buffer, Cell};
use ratatui::crossterm::style::ContentStyle;
use ratatui::crossterm::terminal;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph, Widget};
use unicode_width::UnicodeWidthStr;

use super::text;

/// Width used when the terminal's size is unknown, e.g. when output is piped.
const DEFAULT_WIDTH: u16 = 80;
/// Modifiers that are visible on a blank cell.
const VISIBLE_ON_BLANK: Modifier = Modifier::REVERSED
    .union(Modifier::UNDERLINED)
    .union(Modifier::CROSSED_OUT);

pub fn console_width() -> u16 {
    match terminal::size() {
        Ok((width, _)) if width > 0 => width,
        _ => DEFAULT_WIDTH,
    }
}

/// A rounded box around text that is wrapped to fit it.
pub struct Panel {
    title: Option<Line<'static>>,
    border_style: Style,
    padding: Padding,
    body: Vec<Line<'static>>,
}

impl Panel {
    pub fn new() -> Self {
        Self {
            title: None,
            border_style: Style::new(),
            padding: Padding::horizontal(1),
            body: Vec::new(),
        }
    }

    pub fn body(mut self, body: Vec<Line<'static>>) -> Self {
        self.body = body;
        self
    }

    /// Sets the title shown in the top border, positioned by its alignment.
    pub fn title(mut self, title: Line<'static>) -> Self {
        self.title = Some(title);
        self
    }

    pub fn border_style(mut self, style: impl Into<Style>) -> Self {
        self.border_style = style.into();
        self
    }

    pub fn padding(mut self, horizontal: u16, vertical: u16) -> Self {
        self.padding = Padding::symmetric(horizontal, vertical);
        self
    }

    /// Cells available to one row of body text in a panel `width` cells wide.
    pub fn inner_width(&self, width: u16) -> usize {
        usize::from(width.saturating_sub(2 + self.padding.left + self.padding.right))
    }

    fn height(&self, width: u16) -> u16 {
        let rows = u16::try_from(self.rows(width).len()).unwrap_or(u16::MAX);
        rows.saturating_add(2 + self.padding.top + self.padding.bottom)
    }

    fn rows(&self, width: u16) -> Vec<Line<'static>> {
        let inner_width = self.inner_width(width);
        let rows = self
            .body
            .iter()
            .flat_map(|line| text::wrap(&text::glyphs(line), inner_width));
        rows.collect()
    }

    fn render(&self, area: Rect, buffer: &mut Buffer) {
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(self.border_style)
            .padding(self.padding);
        if let Some(title) = &self.title {
            let mut spaced = vec![Span::raw(" ")];
            spaced.extend(title.spans.iter().cloned());
            spaced.push(Span::raw(" "));
            let alignment = title.alignment.unwrap_or_default();
            block = block.title_top(Line::from(spaced).alignment(alignment));
        }
        Paragraph::new(self.rows(area.width))
            .block(block)
            .render(area, buffer);
    }
}

/// A column of content that grows downward and is printed in one go.
pub struct Page {
    buffer: Buffer,
}

impl Page {
    pub fn new(width: u16) -> Self {
        Self {
            buffer: Buffer::empty(Rect::new(0, 0, width, 0)),
        }
    }

    pub fn panel(&mut self, panel: &Panel) {
        let area = self.extend(panel.height(self.buffer.area.width));
        panel.render(area, &mut self.buffer);
    }

    /// Places two panels side by side at equal heights, the right one twice
    /// as wide as the left.
    pub fn columns(&mut self, left: &Panel, right: &Panel) {
        const GAP: u16 = 1;
        let left_width = self.buffer.area.width.saturating_sub(GAP) / 3;
        let right_width = self.buffer.area.width.saturating_sub(GAP + left_width);
        let height = left.height(left_width).max(right.height(right_width));
        let area = self.extend(height);
        let (left_area, right_area) = (
            Rect {
                width: left_width,
                ..area
            },
            Rect {
                x: area.x + left_width + GAP,
                width: right_width,
                ..area
            },
        );
        left.render(left_area, &mut self.buffer);
        right.render(right_area, &mut self.buffer);
    }

    /// Adds unboxed text, wrapped to the page.
    pub fn line(&mut self, line: &Line<'_>) {
        let width = usize::from(self.buffer.area.width);
        let rows = text::wrap(&text::glyphs(line), width);
        let area = self.extend(u16::try_from(rows.len()).unwrap_or(u16::MAX));
        Paragraph::new(rows).render(area, &mut self.buffer);
    }

    /// Writes the page to stdout: styled on a terminal, plain text otherwise.
    pub fn print(&self) -> io::Result<()> {
        let styled = io::stdout().is_terminal();
        let mut output = io::stdout().lock();
        let area = self.buffer.area;
        for y in area.top()..area.bottom() {
            let mut cells: Vec<&Cell> = Vec::new();
            let mut hidden = 0;
            for x in area.left()..area.right() {
                let cell = &self.buffer[(x, y)];
                // A wide character also occupies the cells after it.
                if hidden == 0 {
                    hidden = cell.symbol().width().max(1);
                    cells.push(cell);
                }
                hidden -= 1;
            }
            while cells.last().is_some_and(|cell| is_blank(cell)) {
                cells.pop();
            }
            for run in cells.chunk_by(|left, right| left.style() == right.style()) {
                let symbols: String = run.iter().map(|cell| cell.symbol()).collect();
                if styled {
                    write!(output, "{}", content_style(run[0]).apply(symbols))?;
                } else {
                    write!(output, "{symbols}")?;
                }
            }
            writeln!(output)?;
        }
        output.flush()
    }

    /// Grows the page by `height` rows and returns the new area.
    fn extend(&mut self, height: u16) -> Rect {
        let area = self.buffer.area;
        let added = Rect::new(area.x, area.bottom(), area.width, height);
        self.buffer.resize(area.union(added));
        added
    }
}

fn is_blank(cell: &Cell) -> bool {
    cell.symbol() == " " && cell.bg == Color::Reset && !cell.modifier.intersects(VISIBLE_ON_BLANK)
}

/// The cell's style without default colors, which need no escape sequence.
fn content_style(cell: &Cell) -> ContentStyle {
    let mut style = Style::new().add_modifier(cell.modifier);
    if cell.fg != Color::Reset {
        style = style.fg(cell.fg);
    }
    if cell.bg != Color::Reset {
        style = style.bg(cell.bg);
    }
    style.into_crossterm()
}
