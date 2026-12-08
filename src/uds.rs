//! Named, bidirectional JSON mailboxes under the workspace's `.devspace_uds/`.

use std::fmt;
use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use nix::errno::Errno;
use serde::{Deserialize, Serialize};

use crate::error::{Result, bail};
use crate::workers::Worker;
use crate::workspace::Workspace;

/// macOS Unix datagrams have a small default size limit. Output is sent in chunks.
pub const MAX_MESSAGE_BYTES: usize = 2048;
/// Longest path that fits in a Unix socket address on macOS.
const MAX_SOCKET_PATH_BYTES: usize = 103;
/// How long `receive` waits for a message and one send attempt may block.
const POLL_INTERVAL: Duration = Duration::from_millis(200);
const SEND_RETRY_INTERVAL: Duration = Duration::from_millis(10);

/// The owner of a mailbox. At most one process per workspace owns each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Endpoint {
    Coordinator,
    Backend,
    Frontend,
}

impl Endpoint {
    const fn name(self) -> &'static str {
        match self {
            Self::Coordinator => "coordinator",
            Self::Backend => Worker::Backend.name(),
            Self::Frontend => Worker::Frontend.name(),
        }
    }

    pub const fn worker(self) -> Option<Worker> {
        match self {
            Self::Coordinator => None,
            Self::Backend => Some(Worker::Backend),
            Self::Frontend => Some(Worker::Frontend),
        }
    }
}

impl From<Worker> for Endpoint {
    fn from(worker: Worker) -> Self {
        match worker {
            Worker::Backend => Self::Backend,
            Worker::Frontend => Self::Frontend,
        }
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Everything a coordinator and a worker's supervisor say to each other.
///
/// `pid` is always the supervisor's PID and `child_pid` its dev server's,
/// which is also that server's process group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// Supervisor: the dev server process was launched.
    Spawned { pid: u32, child_pid: u32 },
    /// Supervisor: a chunk of the dev server's output. `sequence` counts
    /// chunks from zero for the worker's lifetime; `attachment_id` names the
    /// `Reattach` request this chunk is addressed to, if any.
    Output {
        stream: Stream,
        text: String,
        sequence: u64,
        attachment_id: Option<String>,
    },
    /// Supervisor: the dev server printed its readiness banner.
    Ready { pid: u32, child_pid: u32 },
    /// Coordinator: `Ready` was received.
    ReadyAck,
    /// Supervisor: startup failed or the dev server died.
    Error { text: String },
    /// Coordinator: shut the dev server down, then exit.
    Stop { request_id: String },
    /// Supervisor: answers `Stop` once the dev server's process group is gone.
    Exited {
        request_id: String,
        pid: u32,
        child_pid: u32,
    },
    /// Coordinator: replay all output so far, then keep streaming under this ID.
    Reattach { request_id: String },
    /// Supervisor: the replay requested by `Reattach` is complete.
    /// `last_sequence` is the final replayed chunk, if there was any output.
    Reattached {
        attachment_id: String,
        last_sequence: Option<u64>,
        pid: u32,
        child_pid: u32,
        ready: bool,
    },
    /// A message type this build does not know, e.g. from a newer devspace.
    #[serde(other)]
    Unknown,
}

/// A received message and the endpoint that sent it.
#[derive(Debug, Deserialize)]
pub struct Envelope {
    pub source: Endpoint,
    #[serde(flatten)]
    pub message: Message,
}

#[derive(Serialize)]
struct Outgoing<'a> {
    source: Endpoint,
    #[serde(flatten)]
    message: &'a Message,
}

/// One mailbox per process; send to any other named mailbox and receive replies.
///
/// File locks protect live endpoints and allow stale sockets to be reclaimed.
/// Missing recipients are reported, not fatal, so a detached sender can outlive
/// a receiver. A slow live recipient applies backpressure instead of silently
/// losing logs.
pub struct MessageSocket {
    endpoint: Endpoint,
    directory: PathBuf,
    path: PathBuf,
    socket: UnixDatagram,
    /// Holds the endpoint's exclusive lock, and this process's PID for humans.
    lock: File,
    closed: AtomicBool,
}

impl MessageSocket {
    /// Claims `endpoint` for this process, failing if another process owns it.
    pub fn bind(workspace: &Workspace, endpoint: Endpoint) -> Result<Self> {
        let directory = workspace.socket_directory();
        let path = socket_path(&directory, endpoint)?;
        let lock = open_lock(&path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                bail!("{endpoint} is already running in this workspace.")
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        // Holding the lock proves that a socket left at this path is stale.
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let bound = Self {
            endpoint,
            directory,
            socket: UnixDatagram::bind(&path)?,
            path,
            lock,
            closed: AtomicBool::new(false),
        };
        fs::set_permissions(&bound.path, Permissions::from_mode(0o600))?;
        bound.socket.set_read_timeout(Some(POLL_INTERVAL))?;
        bound.socket.set_write_timeout(Some(POLL_INTERVAL))?;
        bound.lock.set_len(0)?;
        writeln!(&bound.lock, "{}", std::process::id())?;
        Ok(bound)
    }

    /// Whether some process currently owns `endpoint` in this workspace.
    pub fn is_active(workspace: &Workspace, endpoint: Endpoint) -> Result<bool> {
        let lock = open_lock(&socket_path(&workspace.socket_directory(), endpoint)?)?;
        match lock.try_lock() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// Delivers `message`, retrying while the recipient's queue is full.
    ///
    /// Returns `false` when the recipient is not running, or when `cancelled`
    /// reports true or this socket is closed before the message is accepted.
    pub fn send(
        &self,
        recipient: Endpoint,
        message: &Message,
        cancelled: impl Fn() -> bool,
    ) -> Result<bool> {
        let payload = serde_json::to_vec(&Outgoing {
            source: self.endpoint,
            message,
        })?;
        if payload.len() > MAX_MESSAGE_BYTES {
            bail!("Message exceeds {MAX_MESSAGE_BYTES} bytes; split its payload.");
        }
        let destination = socket_path(&self.directory, recipient)?;
        while !self.closed.load(Ordering::SeqCst) && !cancelled() {
            let Err(error) = self.socket.send_to(&payload, &destination) else {
                return Ok(true);
            };
            match error.raw_os_error().map(Errno::from_raw) {
                Some(Errno::ENOENT | Errno::ECONNREFUSED) => return Ok(false),
                // macOS reports ENOBUFS instead of waiting when a replay fills
                // the receiver's datagram queue, and an expired send timeout
                // surfaces as EAGAIN. Retry the same frame.
                Some(Errno::ENOBUFS | Errno::EAGAIN) => thread::sleep(SEND_RETRY_INTERVAL),
                Some(Errno::EINTR) => {}
                _ => return Err(error.into()),
            }
        }
        Ok(false)
    }

    /// Returns one message, or `None` after 200 ms without one.
    pub fn receive(&self) -> Result<Option<Envelope>> {
        let mut buffer = [0; MAX_MESSAGE_BYTES + 1];
        let (length, sender) = match self.socket.recv_from(&mut buffer) {
            Ok(received) => received,
            Err(error) => {
                return match error.kind() {
                    // A signal also ends the wait, so callers can notice it promptly.
                    io::ErrorKind::WouldBlock
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::Interrupted => Ok(None),
                    _ => Err(error.into()),
                };
            }
        };
        if length > MAX_MESSAGE_BYTES {
            bail!("Received an oversized message.");
        }
        let envelope: Envelope = serde_json::from_slice(&buffer[..length])?;
        let claimed = socket_path(&self.directory, envelope.source)?;
        if sender.as_pathname() != Some(claimed.as_path()) {
            bail!("Message source does not match its socket.");
        }
        Ok(Some(envelope))
    }

    /// Releases the endpoint: removes the socket and unlocks it for a successor.
    /// Sends still in progress on other threads stop retrying.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            // Best effort: a successor reclaims a leftover socket, and the lock
            // is released by the kernel when this process exits regardless.
            let _ = fs::remove_file(&self.path);
            let _ = self.lock.unlock();
        }
    }
}

impl Drop for MessageSocket {
    fn drop(&mut self) {
        self.close();
    }
}

fn socket_path(directory: &Path, endpoint: Endpoint) -> Result<PathBuf> {
    let path = directory.join(format!("{}.sock", endpoint.name()));
    if path.as_os_str().as_bytes().len() > MAX_SOCKET_PATH_BYTES {
        bail!("Workspace path is too long for a Unix socket; move it to a shorter path.");
    }
    Ok(path)
}

/// Opens the lock file that sits next to an endpoint's socket. It is never
/// deleted, so that every process contends for the same file.
fn open_lock(socket_path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(socket_path.with_extension("lock"))
}
