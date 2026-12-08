//! Colors shared by the dashboard and the command guide.

use std::env;
use std::sync::LazyLock;

use ratatui::style::Color;

use crate::workers::Worker;

/// Whether the terminal advertises 24-bit color. Without it, the nearest
/// entries of the 256-color palette are used instead.
static TRUECOLOR: LazyLock<bool> = LazyLock::new(|| {
    env::var("COLORTERM").is_ok_and(|value| {
        let value = value.trim().to_ascii_lowercase();
        value == "truecolor" || value == "24bit"
    })
});

pub fn purple() -> Color {
    if *TRUECOLOR {
        Color::Rgb(0xa7, 0x8b, 0xfa)
    } else {
        Color::Indexed(141)
    }
}

pub fn blue() -> Color {
    if *TRUECOLOR {
        Color::Rgb(0x60, 0xa5, 0xfa)
    } else {
        Color::Indexed(75)
    }
}

/// The color that identifies a worker's pane and status.
pub fn accent(worker: Worker) -> Color {
    match worker {
        Worker::Backend => purple(),
        Worker::Frontend => blue(),
    }
}
