//! Worker-lifetime output journal, plain-text log file, and ordered replay
//! over the worker's socket.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::uds::{Message, Stream};

/// Size past which the journal and the plain-text log are each emptied, so that
/// a long-lived worker cannot fill the disk.
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024 * 1024;

/// Delivers a message to the attached coordinator; `false` if none received it.
pub type Emit = Box<dyn Fn(&Message) -> bool + Send + Sync>;

pub struct OutputHistory {
    state: Mutex<State>,
    emit: Emit,
}

struct State {
    /// Every chunk recorded since the journal was last emptied, one JSON entry
    /// per line. Disk-backed so history is not held in memory, emptied when it
    /// passes [`MAX_FILE_BYTES`], and unlinked at creation so it disappears with
    /// the worker.
    journal: File,
    /// Human-readable copy of the output for tailing and grepping. Truncated
    /// when a new worker starts or it passes [`MAX_FILE_BYTES`], and kept after
    /// the worker exits for post-mortems.
    log: File,
    next_sequence: u64,
    /// The `Reattach` request that live output is currently addressed to.
    attachment_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    stream: Stream,
    text: String,
    sequence: u64,
}

impl Entry {
    fn into_message(self, attachment_id: Option<String>) -> Message {
        Message::Output {
            stream: self.stream,
            text: self.text,
            sequence: self.sequence,
            attachment_id,
        }
    }
}

impl OutputHistory {
    pub fn create(journal_path: &Path, log_path: &Path, emit: Emit) -> io::Result<Self> {
        let journal = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(journal_path)?;
        fs::remove_file(journal_path)?;
        Ok(Self {
            state: Mutex::new(State {
                journal,
                log: File::create(log_path)?,
                next_sequence: 0,
                attachment_id: None,
            }),
            emit,
        })
    }

    /// Persists a chunk of output, then forwards it to the attached coordinator.
    pub fn record(&self, stream: Stream, text: &str) -> io::Result<()> {
        let mut state = self.lock();
        let entry = Entry {
            stream,
            text: text.to_owned(),
            sequence: state.next_sequence,
        };
        state.next_sequence += 1;
        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');
        append(&mut state.journal, &line)?;
        append(&mut state.log, text.as_bytes())?;
        (self.emit)(&entry.into_message(state.attachment_id.clone()));
        Ok(())
    }

    /// Sends the journaled history under `attachment_id`, then a `Reattached`
    /// marker. Later output carries the same ID. Gives up quietly if the
    /// coordinator goes away mid-replay.
    pub fn replay(
        &self,
        attachment_id: &str,
        pid: u32,
        child_pid: u32,
        ready: bool,
    ) -> io::Result<()> {
        // Holding the lock serializes replay with both output readers, so live
        // output cannot overtake the replay boundary. Pipe backpressure pauses
        // new output during replay.
        let mut state = self.lock();
        state.attachment_id = Some(attachment_id.to_owned());
        state.journal.seek(SeekFrom::Start(0))?;
        for line in BufReader::new(&state.journal).lines() {
            let entry: Entry = serde_json::from_str(&line?)?;
            if !(self.emit)(&entry.into_message(Some(attachment_id.to_owned()))) {
                return Ok(());
            }
        }
        (self.emit)(&Message::Reattached {
            attachment_id: attachment_id.to_owned(),
            last_sequence: state.next_sequence.checked_sub(1),
            pid,
            child_pid,
            ready,
        });
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A reader that panicked mid-record leaves nothing worth protecting.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Writes `bytes` at the end of `file`, first emptying it if it is over the limit.
fn append(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    if file.seek(SeekFrom::End(0))? > MAX_FILE_BYTES {
        file.set_len(0)?;
        // Truncating leaves the cursor in place; writing there would pad the
        // file back to its old size with zeros.
        file.rewind()?;
    }
    file.write_all(bytes)
}
