//! Turns raw terminal output into styled characters: SGR color sequences are
//! applied, and every other escape sequence or control character is dropped.

use std::iter::Peekable;
use std::str::Chars;

use ratatui::style::{Color, Modifier, Style};

use super::text::Glyph;

const ESCAPE: char = '\x1b';
const BELL: char = '\x07';
const TAB_STOP: usize = 8;

/// Parses one line of output. `base` is the style of unstyled text, and what
/// an SGR reset returns to.
pub fn parse(raw: &str, base: Style) -> Vec<Glyph> {
    let mut glyphs = Vec::with_capacity(raw.len());
    let mut style = base;
    let mut column = 0;
    let mut characters = raw.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            ESCAPE => match characters.next() {
                Some('[') => {
                    if let Some(parameters) = read_sgr(&mut characters) {
                        style = apply_sgr(style, base, &parameters);
                    }
                }
                Some(']') => skip_operating_system_command(&mut characters),
                // A two-character escape, or one still split across chunks.
                _ => {}
            },
            '\t' => {
                let spaces = TAB_STOP - column % TAB_STOP;
                let space = Glyph {
                    character: ' ',
                    style,
                };
                glyphs.extend(std::iter::repeat_n(space, spaces));
                column += spaces;
            }
            character if character.is_control() => {}
            character => {
                let glyph = Glyph { character, style };
                column += glyph.width();
                glyphs.push(glyph);
            }
        }
    }
    glyphs
}

/// Consumes a control sequence after its `ESC [` introducer. Returns its
/// parameters if it is a complete SGR ("select graphic rendition") sequence.
fn read_sgr(characters: &mut Peekable<Chars<'_>>) -> Option<String> {
    let mut parameters = String::new();
    // Private-use and intermediate bytes mark sequences that do not style
    // text, even when they also end in `m`.
    let mut styles_text = true;
    loop {
        match characters.next()? {
            parameter @ ('0'..='9' | ';' | ':') => parameters.push(parameter),
            '\x20'..='\x3f' => styles_text = false,
            'm' => return styles_text.then_some(parameters),
            _ => return None,
        }
    }
}

/// Consumes an `ESC ]` sequence (window titles, hyperlinks) through its
/// terminator: BEL or `ESC \`.
fn skip_operating_system_command(characters: &mut Peekable<Chars<'_>>) {
    while let Some(character) = characters.next() {
        if character == BELL {
            return;
        }
        if character == ESCAPE && characters.next_if_eq(&'\\').is_some() {
            return;
        }
    }
}

fn apply_sgr(mut style: Style, base: Style, parameters: &str) -> Style {
    // An omitted parameter means zero, so a bare `ESC [ m` is a reset.
    let mut codes = parameters
        .split([';', ':'])
        .map(|code| code.parse::<u8>().unwrap_or(0));
    while let Some(code) = codes.next() {
        style = match code {
            0 => base,
            1 => style.add_modifier(Modifier::BOLD),
            2 => style.add_modifier(Modifier::DIM),
            3 => style.add_modifier(Modifier::ITALIC),
            4 => style.add_modifier(Modifier::UNDERLINED),
            5 | 6 => style.add_modifier(Modifier::SLOW_BLINK),
            7 => style.add_modifier(Modifier::REVERSED),
            8 => style.add_modifier(Modifier::HIDDEN),
            9 => style.add_modifier(Modifier::CROSSED_OUT),
            22 => style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style.remove_modifier(Modifier::ITALIC),
            24 => style.remove_modifier(Modifier::UNDERLINED),
            25 => style.remove_modifier(Modifier::SLOW_BLINK),
            27 => style.remove_modifier(Modifier::REVERSED),
            28 => style.remove_modifier(Modifier::HIDDEN),
            29 => style.remove_modifier(Modifier::CROSSED_OUT),
            30..=37 => style.fg(Color::Indexed(code - 30)),
            38 => extended_color(&mut codes).map_or(style, |color| style.fg(color)),
            39 => Style {
                fg: base.fg,
                ..style
            },
            40..=47 => style.bg(Color::Indexed(code - 40)),
            48 => extended_color(&mut codes).map_or(style, |color| style.bg(color)),
            49 => Style {
                bg: base.bg,
                ..style
            },
            90..=97 => style.fg(Color::Indexed(code - 90 + 8)),
            100..=107 => style.bg(Color::Indexed(code - 100 + 8)),
            _ => style,
        };
    }
    style
}

/// Reads the color that follows SGR 38 or 48: `5;n` (256-color palette) or
/// `2;r;g;b` (24-bit).
fn extended_color(codes: &mut impl Iterator<Item = u8>) -> Option<Color> {
    match codes.next()? {
        5 => Some(Color::Indexed(codes.next()?)),
        2 => Some(Color::Rgb(codes.next()?, codes.next()?, codes.next()?)),
        _ => None,
    }
}
