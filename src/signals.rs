//! SIGINT and SIGTERM as flags the coordinator polls between socket reads.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use signal_hook::consts::{SIGINT, SIGTERM};

use crate::error::{Error, Result};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static TERMINATED: AtomicBool = AtomicBool::new(false);

/// Replaces the default "die immediately" dispositions so a command can
/// restore the terminal and decide which workers to leave running.
pub fn install() -> io::Result<()> {
    signal_hook::flag::register(SIGINT, &INTERRUPTED)?;
    signal_hook::flag::register(SIGTERM, &TERMINATED)?;
    Ok(())
}

pub fn pending() -> bool {
    INTERRUPTED.load(Ordering::SeqCst) || TERMINATED.load(Ordering::SeqCst)
}

/// Fails with the matching error once a signal has arrived.
pub fn check() -> Result<()> {
    if INTERRUPTED.load(Ordering::SeqCst) {
        return Err(Error::Interrupted);
    }
    if TERMINATED.load(Ordering::SeqCst) {
        return Err(Error::Terminated);
    }
    Ok(())
}

/// Sleeps for `duration`, returning early if a signal arrives.
pub fn sleep(duration: Duration) -> Result<()> {
    let deadline = Instant::now() + duration;
    loop {
        check()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}
