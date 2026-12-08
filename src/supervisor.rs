//! Internal detached supervisor for one npm development server.

use std::env;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::sys::signal::Signal;
use regex::Regex;
use signal_hook::consts::{SIGINT, SIGTERM};

use crate::dependencies;
use crate::error::Result;
use crate::output_history::OutputHistory;
use crate::process;
use crate::uds::{Endpoint, Envelope, Message, MessageSocket, Stream};
use crate::workers::Worker;
use crate::workspace::Workspace;

/// Hidden subcommand under which the coordinator launches a supervisor.
pub const SUBCOMMAND: &str = "__supervise";

/// Runs under `bash -c` from the checkout, with `$1` set to this executable
/// and `$2` to its dependency-check subcommand.
const LAUNCH_SCRIPT: &str = r#"set -e
source "$NVM_DIR/nvm.sh" --no-use
nvm use
"$1" "$2"
exec npm run dev
"#;

/// Small enough that a chunk still fits in one datagram after JSON escaping.
const CHUNK_BYTES: usize = 256;
/// How much of an unterminated line is kept while looking for banners.
const MAX_PENDING_CHARS: usize = 4096;
const CRASH_BANNER: &str = "[nodemon] app crashed";
const BACKEND_READY_BANNER: &str = "StripeClientV2: init complete";

static ANSI_ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").expect("valid pattern"));
static NEXT_READY_BANNER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[✓✔]\s*)?Ready in \d+(?:\.\d+)?\s*(?:ms|s)$").expect("valid pattern")
});

/// Runs `worker`'s dev server until it dies, a `stop` message arrives, or this
/// process is signalled. Returns the supervisor's exit code.
pub fn supervise(workspace: &Workspace, worker: Worker) -> Result<i32> {
    let stopped = Arc::new(AtomicBool::new(false));
    for signal in [SIGTERM, SIGINT] {
        signal_hook::flag::register(signal, Arc::clone(&stopped))?;
    }

    let bus = Arc::new(MessageSocket::bind(workspace, worker.into())?);
    // Created only after acquiring the endpoint lock, so a duplicate
    // supervisor can never truncate a running worker's log.
    let history = Arc::new(OutputHistory::create(
        &workspace
            .socket_directory()
            .join(format!("{worker}.journal")),
        &workspace.log_path(worker),
        Box::new({
            let (bus, stopped) = (Arc::clone(&bus), Arc::clone(&stopped));
            move |message| emit(&bus, &stopped, message)
        }),
    )?);

    let mut supervisor = Supervisor {
        worker,
        bus,
        history,
        stopped,
        ready: Arc::default(),
        failed: Arc::default(),
        server: None,
        forwarders: Vec::new(),
        stop_request: None,
    };
    let code = supervisor
        .run(&workspace.checkout(worker))
        .unwrap_or_else(|error| {
            let text = error.to_string().chars().take(200).collect();
            supervisor.emit(&Message::Error { text });
            1
        });
    supervisor.shut_down();
    Ok(code)
}

/// Sends to the coordinator, if one is attached. Stopping the supervisor
/// unblocks a send that is waiting on a stalled coordinator.
fn emit(bus: &MessageSocket, stopped: &AtomicBool, message: &Message) -> bool {
    let cancelled = || stopped.load(Ordering::SeqCst);
    matches!(
        bus.send(Endpoint::Coordinator, message, cancelled),
        Ok(true)
    )
}

struct Supervisor {
    worker: Worker,
    bus: Arc<MessageSocket>,
    history: Arc<OutputHistory>,
    /// Set by SIGTERM/SIGINT, a `stop` message, or shutdown itself.
    stopped: Arc<AtomicBool>,
    /// The dev server printed its readiness banner.
    ready: Arc<AtomicBool>,
    /// The dev server reported a crash, or its output could not be captured.
    failed: Arc<AtomicBool>,
    server: Option<Child>,
    forwarders: Vec<JoinHandle<()>>,
    /// Request ID of the `stop` message being honored.
    stop_request: Option<String>,
}

impl Supervisor {
    fn run(&mut self, checkout: &Path) -> Result<i32> {
        let mut command = Command::new("bash");
        command
            .arg("-c")
            .arg(LAUNCH_SCRIPT)
            .arg(self.worker.name())
            .arg(env::current_exe()?)
            .arg(dependencies::SUBCOMMAND)
            .current_dir(checkout)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Its own process group lets shutdown take npm, Node, and their
        // children down together.
        let server = self
            .server
            .insert(process::new_session(&mut command).spawn()?);
        let (pid, child_pid) = (std::process::id(), server.id());
        let (stdout, stderr) = (server.stdout.take(), server.stderr.take());
        self.emit(&Message::Spawned { pid, child_pid });
        self.forward(stdout.expect("stdout is piped"), Stream::Stdout);
        self.forward(stderr.expect("stderr is piped"), Stream::Stderr);

        let mut reported_ready = false;
        while !self.stopped.load(Ordering::SeqCst) {
            let exit_code = self
                .server
                .as_mut()
                .expect("server was spawned")
                .try_wait()?;
            let exit_code = exit_code.map(process::exit_code);
            if exit_code.is_some() || self.failed.load(Ordering::SeqCst) {
                // Deliver final output before reporting an exit.
                if exit_code.is_some() {
                    self.wait_for_forwarders();
                }
                let code = exit_code.map_or_else(|| "unknown".to_owned(), |code| code.to_string());
                let text = format!("Dev server exited or crashed (exit code {code}).");
                self.emit(&Message::Error { text });
                return Ok(exit_code.filter(|&code| code > 0).unwrap_or(1));
            }
            if self.ready.load(Ordering::SeqCst) && !reported_ready {
                self.emit(&Message::Ready { pid, child_pid });
                reported_ready = true;
            }
            match self.bus.receive()? {
                Some(Envelope {
                    source: Endpoint::Coordinator,
                    message: Message::Reattach { request_id },
                }) => {
                    let ready = self.ready.load(Ordering::SeqCst);
                    self.history.replay(&request_id, pid, child_pid, ready)?;
                }
                Some(Envelope {
                    source: Endpoint::Coordinator,
                    message: Message::Stop { request_id },
                }) => {
                    self.stop_request = Some(request_id);
                    self.stopped.store(true, Ordering::SeqCst);
                }
                _ => {}
            }
        }
        Ok(0)
    }

    fn emit(&self, message: &Message) -> bool {
        emit(&self.bus, &self.stopped, message)
    }

    /// Copies one of the server's pipes into the history on its own thread.
    fn forward(&mut self, pipe: impl Read + Send + 'static, stream: Stream) {
        let worker = self.worker;
        let history = Arc::clone(&self.history);
        let (stopped, ready, failed) = (
            Arc::clone(&self.stopped),
            Arc::clone(&self.ready),
            Arc::clone(&self.failed),
        );
        self.forwarders.push(thread::spawn(move || {
            let forwarded = forward(pipe, stream, worker, &history, &ready, &failed);
            // Losing the pipe is expected once the server is being stopped.
            if forwarded.is_err() && !stopped.load(Ordering::SeqCst) {
                failed.store(true, Ordering::SeqCst);
            }
        }));
    }

    /// Gives each forwarder a second to drain its pipe. One that is still
    /// blocked (a stray process holding the pipe open) is abandoned.
    fn wait_for_forwarders(&self) {
        for forwarder in &self.forwarders {
            let deadline = Instant::now() + Duration::from_secs(1);
            while !forwarder.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    fn shut_down(mut self) {
        // Cancellation unblocks log senders even if the coordinator is stalled.
        self.stopped.store(true, Ordering::SeqCst);
        // Keep the endpoint lock until the entire server tree has stopped.
        if let Some(server) = &mut self.server {
            stop_server(server);
        }
        self.wait_for_forwarders();
        if let (Some(request_id), Some(server)) = (self.stop_request.take(), &self.server) {
            // This acknowledgment is sent only after npm/Node and their process
            // group have been terminated. Then the supervisor exits.
            let exited = Message::Exited {
                request_id,
                pid: std::process::id(),
                child_pid: server.id(),
            };
            // If the coordinator is already gone there is nobody left to tell.
            let _ = self.bus.send(Endpoint::Coordinator, &exited, || false);
        }
        self.bus.close();
    }
}

fn stop_server(server: &mut Child) {
    process::signal_group(server.id(), Signal::SIGTERM);
    // A timeout and a failed wait are handled the same way: by the SIGKILL below.
    let _ = process::wait_until(server, Instant::now() + Duration::from_secs(5));
    // Also remove grandchildren left behind after npm itself has exited.
    process::signal_group(server.id(), Signal::SIGKILL);
    let _ = server.wait();
}

/// Records `pipe` chunk by chunk until it closes, watching complete lines for
/// the readiness and crash banners.
fn forward(
    mut pipe: impl Read,
    stream: Stream,
    worker: Worker,
    history: &OutputHistory,
    ready: &AtomicBool,
    failed: &AtomicBool,
) -> io::Result<()> {
    let mut decoder = Utf8Decoder::default();
    let mut pending = String::new();
    let mut chunk = [0; CHUNK_BYTES];
    loop {
        let length = match pipe.read(&mut chunk) {
            Ok(0) => break,
            Ok(length) => length,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let text = decoder.decode(&chunk[..length]);
        if text.is_empty() {
            continue;
        }
        history.record(stream, &text)?;
        pending.push_str(&text);
        while let Some(newline) = pending.find('\n') {
            let line = &pending[..newline];
            if is_ready(worker, line) {
                ready.store(true, Ordering::SeqCst);
            }
            if ANSI_ESCAPE.replace_all(line, "").contains(CRASH_BANNER) {
                failed.store(true, Ordering::SeqCst);
            }
            pending.drain(..=newline);
        }
        // Readiness banners are short; don't retain unbounded log lines.
        if let Some((kept, _)) = pending.char_indices().rev().nth(MAX_PENDING_CHARS - 1) {
            pending.drain(..kept);
        }
    }
    let tail = decoder.finish();
    if !tail.is_empty() {
        history.record(stream, &tail)?;
    }
    Ok(())
}

fn is_ready(worker: Worker, line: &str) -> bool {
    let line = ANSI_ESCAPE.replace_all(line, "");
    let line = line.trim();
    match worker {
        Worker::Backend => line.contains(BACKEND_READY_BANNER),
        Worker::Frontend => NEXT_READY_BANNER.is_match(line),
    }
}

/// Decodes UTF-8 that arrives in arbitrary chunks, replacing invalid bytes
/// with U+FFFD and holding back a character split across two chunks.
#[derive(Default)]
struct Utf8Decoder {
    incomplete: Vec<u8>,
}

impl Utf8Decoder {
    fn decode(&mut self, chunk: &[u8]) -> String {
        self.incomplete.extend_from_slice(chunk);
        let mut text = String::new();
        let mut remaining = self.incomplete.as_slice();
        loop {
            let error = match std::str::from_utf8(remaining) {
                Ok(valid) => {
                    text.push_str(valid);
                    remaining = &[];
                    break;
                }
                Err(error) => error,
            };
            let (valid, rest) = remaining.split_at(error.valid_up_to());
            text.push_str(&String::from_utf8_lossy(valid));
            // No length means the chunk ends partway through a character.
            let Some(invalid_length) = error.error_len() else {
                remaining = rest;
                break;
            };
            text.push(char::REPLACEMENT_CHARACTER);
            remaining = &rest[invalid_length..];
        }
        self.incomplete = remaining.to_vec();
        text
    }

    /// Flushes a character that was still incomplete when the input ended.
    fn finish(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.incomplete)).into_owned()
    }
}
