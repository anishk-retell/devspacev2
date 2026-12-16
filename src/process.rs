//! Process and process-group helpers shared by init, the coordinator, and supervisors.

use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::sys::signal::{self, Signal};
use nix::unistd::{self, Pid};

/// Makes the spawned process the leader of a new session and process group:
/// terminal signals and hangups never reach it, and its whole tree can be
/// signalled at once.
pub fn new_session(command: &mut Command) -> &mut Command {
    // SAFETY: the hook runs between fork and exec and only calls setsid(2),
    // which is async-signal-safe.
    unsafe { command.pre_exec(|| unistd::setsid().map(drop).map_err(io::Error::from)) }
}

/// The exit code, or `-N` when the process was killed by signal `N`.
pub fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or_default())
}

/// Asks a running child to exit with SIGTERM.
pub fn terminate(child: &Child) {
    // The only possible failure is that the child is already gone.
    let _ = signal::kill(pid(child.id()), Signal::SIGTERM);
}

/// Signals every process in the group led by `leader`.
pub fn signal_group(leader: u32, signal: Signal) {
    // The only possible failure is that the group is already gone.
    let _ = signal::killpg(pid(leader), signal);
}

/// Stops `leader`, spawned with [`new_session`], and everything it started:
/// SIGTERM first, then SIGKILL for whatever is left after five seconds.
pub fn stop_tree(leader: &mut Child) {
    signal_group(leader.id(), Signal::SIGTERM);
    // A timeout and a failed wait are handled the same way: by the SIGKILL below.
    let _ = wait_until(leader, Instant::now() + Duration::from_secs(5));
    // Also remove grandchildren left behind after npm itself has exited.
    signal_group(leader.id(), Signal::SIGKILL);
    let _ = leader.wait();
}

/// Gives each thread reading an exited process's output a second to drain its
/// pipe. One that is still blocked (a stray process holding the pipe open) is
/// abandoned.
pub fn wait_for_readers(readers: &[JoinHandle<()>]) {
    for reader in readers {
        let deadline = Instant::now() + Duration::from_secs(1);
        while !reader.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Waits for `child` to exit, giving up at `deadline`.
pub fn wait_until(child: &mut Child, deadline: Instant) -> io::Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn pid(id: u32) -> Pid {
    Pid::from_raw(id.cast_signed())
}
