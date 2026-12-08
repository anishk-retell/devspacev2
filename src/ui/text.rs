//! Styled text measured in terminal cells: wrapping and truncation.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// One character and the style it is drawn with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    pub character: char,
    pub style: Style,
}

impl Glyph {
    pub fn width(self) -> usize {
        self.character.width().unwrap_or(0)
    }
}

/// Flattens a line's spans into individually styled characters.
pub fn glyphs(line: &Line<'_>) -> Vec<Glyph> {
    let styled = line.spans.iter().flat_map(|span| {
        let style = line.style.patch(span.style);
        span.content
            .chars()
            .map(move |character| Glyph { character, style })
    });
    styled.collect()
}

/// Wraps at whitespace to at most `width` cells per row, folding words that
/// are longer than a row. Always returns at least one row.
pub fn wrap(glyphs: &[Glyph], width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let is_space = |glyph: &Glyph| glyph.character.is_whitespace();
    let run = |from: usize, matching: bool| {
        let length = glyphs[from..]
            .iter()
            .take_while(|glyph| is_space(glyph) == matching)
            .count();
        from + length
    };

    let mut rows = Vec::new();
    let mut row_start = 0;
    let mut column = 0;
    let mut word_start = 0;
    while word_start < glyphs.len() {
        // A word carries the whitespace after it, so a break never starts a
        // row with spaces. Only the first word can have whitespace before it.
        let indent_end = run(word_start, true);
        let word_end = run(indent_end, false);
        if word_end == indent_end {
            // Nothing but whitespace: it stays on one row and is cut to fit.
            break;
        }
        let next_word = run(word_end, true);
        let word_width = cells(&glyphs[word_start..word_end]);
        if column + word_width <= width {
            column += cells(&glyphs[word_start..next_word]);
        } else if word_width <= width {
            rows.push(&glyphs[row_start..word_start]);
            row_start = word_start;
            column = cells(&glyphs[word_start..next_word]);
        } else {
            // Too long for any row: start it on a fresh row and fold it.
            if word_start > row_start {
                rows.push(&glyphs[row_start..word_start]);
                row_start = word_start;
            }
            column = 0;
            for position in word_start..next_word {
                let glyph_width = glyphs[position].width();
                if column + glyph_width > width && position > row_start {
                    rows.push(&glyphs[row_start..position]);
                    row_start = position;
                    column = 0;
                }
                column += glyph_width;
            }
        }
        word_start = next_word;
    }
    rows.push(&glyphs[row_start..]);
    rows.into_iter().map(|row| line(fit(row, width))).collect()
}

/// Shortens `text` to `width` cells, marking the cut with an ellipsis.
pub fn ellipsize(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut used = 1; // The ellipsis itself.
    let kept = text.chars().take_while(|character| {
        used += character.width().unwrap_or(0);
        used <= width
    });
    let mut shortened: String = kept.collect();
    if width > 0 {
        shortened.push('…');
    }
    shortened
}

fn cells(glyphs: &[Glyph]) -> usize {
    glyphs.iter().map(|glyph| glyph.width()).sum()
}

/// Cuts a row at `width` cells. After wrapping, only whitespace is ever past
/// that point.
fn fit(row: &[Glyph], width: usize) -> &[Glyph] {
    let mut used = 0;
    let end = row.iter().position(|glyph| {
        used += glyph.width();
        used > width
    });
    &row[..end.unwrap_or(row.len())]
}

fn line(row: &[Glyph]) -> Line<'static> {
    let spans = row.chunk_by(|left, right| left.style == right.style);
    let spans = spans.map(|run| {
        let content: String = run.iter().map(|glyph| glyph.character).collect();
        Span::styled(content, run[0].style)
    });
    Line::from(spans.collect::<Vec<_>>())
}
