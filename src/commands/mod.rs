//! The user-facing commands. Each `run` returns the process exit code.

pub mod help;
pub mod init;
pub mod squash;
pub mod start;
pub mod stop;

use std::io::{self, Write};

/// Prints a message to stdout, which may already be a closed pipe.
fn announce(message: &str) {
    let _ = writeln!(io::stdout(), "{message}");
}
