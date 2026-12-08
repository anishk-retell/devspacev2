//! Terminal front end for the lifecycle commands: a full-screen dashboard on
//! an interactive terminal, plain stdout/stderr passthrough otherwise.

mod ansi;
mod dashboard;
pub mod inline;
mod log_buffer;
mod screen;
mod text;
pub mod theme;

use std::env;
use std::io::{self, IsTerminal, Write};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use self::dashboard::Dashboard;
pub use self::dashboard::{Action, WorkerState};
pub use self::text::{glyphs, wrap};
use crate::error::Result;
use crate::uds::Stream;
use crate::workers::Worker;

const REFRESH_INTERVAL: Duration = Duration::from_millis(100);

pub struct TerminalUi {
    dashboard: Arc<Mutex<Dashboard>>,
    /// Present while the full-screen dashboard is up; absent when output is
    /// redirected to a file or pipe.
    live: Option<Live>,
}

impl TerminalUi {
    /// Shows a pane for each of `workers` if stdout is an interactive terminal.
    pub fn start(workers: &[Worker], action: Action) -> io::Result<Self> {
        let dashboard = Arc::new(Mutex::new(Dashboard::new(workers, action)));
        let dumb = env::var("TERM").is_ok_and(|term| {
            let term = term.to_ascii_lowercase();
            term == "dumb" || term == "unknown"
        });
        let live = if io::stdout().is_terminal() && !dumb {
            Some(Live::start(Arc::clone(&dashboard))?)
        } else {
            None
        };
        Ok(Self { dashboard, live })
    }

    /// Updates a worker's state. Its supervisor PID is kept unless a new one
    /// is given.
    pub fn state(&self, worker: Worker, state: WorkerState, pid: Option<u32>) {
        if let Some(pane) = self.lock().pane_mut(worker) {
            pane.state = state;
            pane.pid = pid.or(pane.pid);
        }
    }

    /// Reports progress: as the dashboard's status line, or as a line on stdout.
    pub fn notice(&self, message: &str) -> io::Result<()> {
        self.lock().message = message.trim().to_owned();
        if self.live.is_none() {
            writeln!(io::stdout(), "{message}")?;
        }
        Ok(())
    }

    /// Shows a chunk of a worker's output: in its pane, or passed through to
    /// this process's matching stream. Workers without a pane are ignored.
    pub fn output(&self, worker: Worker, stream: Stream, text: &str) -> io::Result<()> {
        let mut dashboard = self.lock();
        let Some(pane) = dashboard.pane_mut(worker) else {
            return Ok(());
        };
        if self.live.is_some() {
            pane.log.append(text, stream);
            return Ok(());
        }
        drop(dashboard);
        match stream {
            Stream::Stdout => {
                let mut stdout = io::stdout().lock();
                stdout.write_all(text.as_bytes())?;
                stdout.flush()
            }
            Stream::Stderr => io::stderr().write_all(text.as_bytes()),
        }
    }

    /// Closes the dashboard and leaves a summary of `outcome` in its place.
    pub fn finish<T>(mut self, outcome: &Result<T>) {
        let Some(live) = self.live.take() else {
            return;
        };
        // Back to the normal screen before anything is printed to it.
        drop(live);
        // The summary is a courtesy; the caller still reports the outcome.
        let _ = self.lock().summary(outcome).print();
    }

    fn lock(&self) -> MutexGuard<'_, Dashboard> {
        lock(&self.dashboard)
    }
}

fn lock(dashboard: &Mutex<Dashboard>) -> MutexGuard<'_, Dashboard> {
    // The state stays usable for the exit summary even if the painter panicked.
    dashboard.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The full-screen view: a thread that repaints the dashboard until dropped.
struct Live {
    stop: Sender<()>,
    painter: Option<JoinHandle<()>>,
}

impl Live {
    fn start(dashboard: Arc<Mutex<Dashboard>>) -> io::Result<Self> {
        screen::enter()?;
        let mut terminal =
            Terminal::new(CrosstermBackend::new(io::stdout())).inspect_err(|_| screen::leave())?;
        let (stop, stopped) = mpsc::channel();
        let painter = thread::spawn(move || {
            loop {
                // Each frame picks up the current terminal size. A frame that
                // cannot be drawn is skipped; the next one may succeed.
                let _ = terminal.draw(|frame| lock(&dashboard).render(frame));
                match stopped.recv_timeout(REFRESH_INTERVAL) {
                    Err(RecvTimeoutError::Timeout) => {}
                    _ => break,
                }
            }
        });
        Ok(Self {
            stop,
            painter: Some(painter),
        })
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // Both only fail if the painter is already gone.
        let _ = self.stop.send(());
        if let Some(painter) = self.painter.take() {
            let _ = painter.join();
        }
        screen::leave();
    }
}
