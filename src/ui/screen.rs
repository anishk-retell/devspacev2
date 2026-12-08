//! Switches the terminal into and out of the full-screen dashboard mode.

use std::io;
use std::panic;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use nix::sys::termios::{self, LocalFlags, SetArg};
use ratatui::crossterm::cursor::{Hide, Show};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ECHO_DISABLED: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK: Once = Once::new();

/// Takes over the terminal: alternate screen, no cursor, no keystroke echo.
///
/// The terminal otherwise stays in its normal mode, so Ctrl+C still raises
/// SIGINT instead of having to be read as a key press.
pub fn enter() -> io::Result<()> {
    // A panic message printed on the alternate screen would vanish with it.
    PANIC_HOOK.call_once(|| {
        let report = panic::take_hook();
        panic::set_hook(Box::new(move |panic| {
            leave();
            report(panic);
        }));
    });
    execute!(io::stdout(), EnterAlternateScreen, Hide)?;
    ACTIVE.store(true, Ordering::SeqCst);
    // Echoed keystrokes would be drawn over the dashboard, and only cells that
    // change are ever repainted.
    ECHO_DISABLED.store(set_echo(false), Ordering::SeqCst);
    Ok(())
}

/// Hands the terminal back. Does nothing unless `enter` is in effect.
pub fn leave() {
    if !ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    if ECHO_DISABLED.swap(false, Ordering::SeqCst) {
        set_echo(true);
    }
    // Nothing useful can be done if the terminal has gone away.
    let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
}

/// Turns keystroke echo on or off. Returns whether the setting was changed.
fn set_echo(enabled: bool) -> bool {
    let terminal = io::stdout();
    let Ok(mut attributes) = termios::tcgetattr(&terminal) else {
        return false;
    };
    if attributes.local_flags.contains(LocalFlags::ECHO) == enabled {
        return false;
    }
    attributes.local_flags.set(LocalFlags::ECHO, enabled);
    termios::tcsetattr(&terminal, SetArg::TCSANOW, &attributes).is_ok()
}
