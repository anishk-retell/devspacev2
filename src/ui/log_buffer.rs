//! Bounded scrollback for one worker's log pane.

use std::collections::VecDeque;

use ratatui::style::{Color, Style};
use ratatui::text::Line;

use super::{ansi, text};
use crate::uds::Stream;

const MAX_LINES: usize = 500;
/// A longer line keeps only its end: at least this many characters of it.
const MIN_KEPT_CHARS: usize = 8192;

struct LogLine {
    /// Position in the worker's output; consecutive within the buffer.
    number: u64,
    stream: Stream,
    raw: String,
    characters: usize,
}

/// Joins arbitrary output chunks into lines, including carriage-return
/// progress updates and escape sequences split across chunks.
///
/// stdout and stderr each build their own current line, so text interleaved
/// mid-line does not get mixed together.
#[derive(Default)]
pub struct LogBuffer {
    lines: VecDeque<LogLine>,
    last_number: u64,
    /// Number of the unfinished line of each stream, indexed by `slot`.
    current: [Option<u64>; 2],
    /// A carriage return was seen: the next character overwrites the line.
    carriage_return: [bool; 2],
}

impl LogBuffer {
    pub fn append(&mut self, text: &str, stream: Stream) {
        let slot = slot(stream);
        for character in text.chars() {
            // Even a bare newline gets a line, so blank lines are kept.
            let index = self.current_line(stream);
            match character {
                '\n' => {
                    self.current[slot] = None;
                    self.carriage_return[slot] = false;
                }
                '\r' => self.carriage_return[slot] = true,
                _ => {
                    let line = &mut self.lines[index];
                    if std::mem::take(&mut self.carriage_return[slot]) {
                        line.raw.clear();
                        line.characters = 0;
                    }
                    line.raw.push(character);
                    line.characters += 1;
                    // Trimmed in batches: removing one leading character at a
                    // time would shift the whole line for every character.
                    if line.characters >= 2 * MIN_KEPT_CHARS
                        && let Some((kept, _)) = line.raw.char_indices().nth(MIN_KEPT_CHARS)
                    {
                        line.raw.drain(..kept);
                        line.characters -= MIN_KEPT_CHARS;
                    }
                }
            }
        }
    }

    /// The newest rows that fit in `height`, wrapped to `width`. Clipping
    /// happens after wrapping, so long lines also scroll off the top correctly.
    pub fn tail(&self, width: usize, height: usize) -> Vec<Line<'static>> {
        let mut visible = VecDeque::new();
        for line in self.lines.iter().rev() {
            if visible.len() >= height {
                break;
            }
            let base = match line.stream {
                Stream::Stdout => Style::new(),
                Stream::Stderr => Style::new().fg(Color::LightRed),
            };
            let rows = text::wrap(&ansi::parse(&line.raw, base), width);
            let room = height - visible.len();
            for row in rows.into_iter().rev().take(room) {
                visible.push_front(row);
            }
        }
        visible.into()
    }

    /// Index of the stream's unfinished line, starting one if needed.
    fn current_line(&mut self, stream: Stream) -> usize {
        let slot = slot(stream);
        let oldest = self.lines.front().map(|line| line.number);
        // An unfinished line may have scrolled out of the buffer meanwhile.
        if let (Some(number), Some(oldest)) = (self.current[slot], oldest)
            && number >= oldest
        {
            return usize::try_from(number - oldest).expect("offset within the buffer");
        }
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
        }
        self.last_number += 1;
        self.lines.push_back(LogLine {
            number: self.last_number,
            stream,
            raw: String::new(),
            characters: 0,
        });
        self.current[slot] = Some(self.last_number);
        self.lines.len() - 1
    }
}

fn slot(stream: Stream) -> usize {
    match stream {
        Stream::Stdout => 0,
        Stream::Stderr => 1,
    }
}
