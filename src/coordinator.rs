//! Shared lifecycle coordination for detached development servers.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::env;
use std::io::{self, Write};
use std::path::{self, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nix::sys::signal::Signal;
use uuid::Uuid;

use crate::error::{Error, Result, bail};
use crate::process;
use crate::signals;
use crate::supervisor;
use crate::uds::{Endpoint, Message, MessageSocket};
use crate::ui::{Action, TerminalUi, WorkerState};
use crate::workers::{self, Worker};
use crate::workspace::Workspace;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(600);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a failed startup waits for its supervisors to clean up after SIGTERM.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(8);
const RESTART_PAUSE: Duration = Duration::from_secs(1);

/// `Reattach` request IDs of the running workers this coordinator attached to.
type Attachments = HashMap<Worker, String>;

/// Starts or restarts `selected` workers, attaches to the other running ones,
/// and streams everyone's output until interrupted. With `restart`, selected
/// workers that are running are replaced; without it they are attached to.
///
/// Only ever returns the reason it stopped.
pub fn run_servers(
    workspace: &Workspace,
    selected: &[Worker],
    restart: bool,
) -> Result<Infallible> {
    let action = match (restart, selected.is_empty()) {
        (true, _) => Action::Restart,
        (false, false) => Action::Start,
        (false, true) => Action::Attach,
    };
    let bus = MessageSocket::bind(workspace, Endpoint::Coordinator)?;
    let ui = TerminalUi::start(&Worker::ALL, action)?;
    let mut launch = Launch::default();
    let outcome = launch.run(&bus, workspace, selected, restart, &ui);
    // Closing first lets supervisors see that nobody is listening any more,
    // instead of blocking on a coordinator that has stopped reading.
    bus.close();
    // Ctrl+C detaches the terminal without stopping the supervised servers.
    let keep_workers = launch.startup_complete || matches!(outcome, Err(Error::Interrupted));
    if !keep_workers {
        launch.stop_supervisors();
        for (worker, _) in &launch.supervisors {
            ui.state(*worker, WorkerState::Stopped, None);
        }
    }
    ui.finish(&outcome);
    outcome
}

/// Stops the `selected` workers that are running and waits until they are gone.
pub fn stop_workers(workspace: &Workspace, selected: &[Worker]) -> Result<()> {
    let bus = MessageSocket::bind(workspace, Endpoint::Coordinator)?;
    let running = active(workspace, &Worker::ALL)?
        .into_iter()
        .filter(|worker| selected.contains(worker))
        .collect::<Vec<_>>();
    if running.is_empty() {
        let scope = if Worker::ALL.iter().all(|worker| selected.contains(worker)) {
            "workers"
        } else {
            "selected workers"
        };
        writeln!(io::stdout(), "No {scope} are running.")?;
        return Ok(());
    }

    let ui = TerminalUi::start(&running, Action::Stop)?;
    let outcome = (|| {
        request_shutdown(&bus, &running, SHUTDOWN_TIMEOUT, &ui)?;
        // The acknowledgment precedes the worker releasing its endpoint lock.
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        loop {
            let lingering = active(workspace, &running)?;
            if lingering.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                bail!(
                    "Workers acknowledged shutdown but are still running: {}.",
                    workers::names(&lingering)
                );
            }
            signals::sleep(Duration::from_millis(50))?;
        }
        ui.notice("All selected worker processes stopped.")?;
        Ok(())
    })();
    ui.finish(&outcome);
    outcome
}

/// What one `run_servers` call has launched, so a failed startup can undo it.
#[derive(Default)]
struct Launch {
    /// Supervisors started by this coordinator, in launch order.
    supervisors: Vec<(Worker, Child)>,
    /// Process group of each launched supervisor's dev server.
    server_groups: HashMap<Worker, u32>,
    /// Every launched server reported ready; from here on workers outlive us.
    startup_complete: bool,
}

impl Launch {
    fn run(
        &mut self,
        bus: &MessageSocket,
        workspace: &Workspace,
        selected: &[Worker],
        restart: bool,
        ui: &TerminalUi,
    ) -> Result<Infallible> {
        // Without `restart`, selected workers that are running are left alone.
        let targets = if restart {
            selected.to_vec()
        } else {
            let running = active(workspace, selected)?;
            selected
                .iter()
                .copied()
                .filter(|worker| !running.contains(worker))
                .collect()
        };
        // Validate what a launch needs before stopping any existing worker.
        let nvm_directory = if targets.is_empty() {
            None
        } else {
            Some(launch_requirements(workspace, &targets)?)
        };
        if restart {
            stop_for_restart(bus, workspace, &targets, ui)?;
        }
        let attachments = reattach_workers(bus, workspace, &targets, ui, STARTUP_TIMEOUT)?;
        for &worker in &targets {
            ui.state(worker, WorkerState::Starting, None);
            let repository = worker.repository();
            ui.notice(&format!("Starting {repository} in a detached process..."))?;
            let nvm_directory = nvm_directory.as_deref().expect("located for any target");
            let supervisor = spawn_supervisor(workspace, worker, nvm_directory)?;
            self.supervisors.push((worker, supervisor));
        }

        let mut ready = HashSet::new();
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            if let Some((worker, message)) = poll(bus)? {
                if let Some(attachment_id) = attachments.get(&worker) {
                    watch_attached(ui, worker, attachment_id, message)?;
                } else if targets.contains(&worker) {
                    self.watch_launched(bus, ui, worker, message, &mut ready)?;
                }
            }
            for (worker, supervisor) in &mut self.supervisors {
                if let Some(status) = supervisor.try_wait()? {
                    let code = process::exit_code(status);
                    bail!("{worker} supervisor exited with code {code}.");
                }
            }
            if !self.startup_complete && ready.len() == targets.len() {
                self.startup_complete = true;
                let status = if !targets.is_empty() {
                    "Selected servers are ready."
                } else if !attachments.is_empty() {
                    "Attached to running workers."
                } else {
                    "No workers are running."
                };
                ui.notice(&format!(
                    "{status} Streaming output; press Ctrl+C to detach."
                ))?;
            }
            if !self.startup_complete && Instant::now() >= deadline {
                let waiting: Vec<_> = targets
                    .iter()
                    .copied()
                    .filter(|worker| !ready.contains(worker))
                    .collect();
                bail!(
                    "Timed out after {}s waiting for: {}.",
                    STARTUP_TIMEOUT.as_secs(),
                    workers::names(&waiting)
                );
            }
        }
    }

    /// Handles a message from a supervisor this coordinator launched.
    fn watch_launched(
        &mut self,
        bus: &MessageSocket,
        ui: &TerminalUi,
        worker: Worker,
        message: Message,
        ready: &mut HashSet<Worker>,
    ) -> Result<()> {
        match message {
            Message::Spawned { pid, child_pid } => {
                self.server_groups.insert(worker, child_pid);
                ui.state(worker, WorkerState::Starting, Some(pid));
            }
            Message::Output { stream, text, .. } => ui.output(worker, stream, &text)?,
            Message::Error { text } => {
                ui.state(worker, WorkerState::Failed, None);
                bail!("{worker}: {text}");
            }
            Message::Ready { pid, child_pid } if !ready.contains(&worker) => {
                ready.insert(worker);
                self.server_groups.insert(worker, child_pid);
                ui.state(worker, WorkerState::Ready, Some(pid));
                let repository = worker.repository();
                ui.notice(&format!("\n{repository} ready (supervisor PID {pid})."))?;
                send(bus, worker, &Message::ReadyAck)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Stops the supervisors of a startup that did not complete.
    fn stop_supervisors(&mut self) {
        for (_, supervisor) in &mut self.supervisors {
            if matches!(supervisor.try_wait(), Ok(None)) {
                process::terminate(supervisor);
            }
        }
        let deadline = Instant::now() + CLEANUP_TIMEOUT;
        for (_, supervisor) in &mut self.supervisors {
            if !matches!(process::wait_until(supervisor, deadline), Ok(Some(_))) {
                // Nothing more can be done for a supervisor that survives SIGKILL.
                let _ = supervisor.kill();
                let _ = supervisor.wait();
            }
        }
        // A supervisor that was killed unexpectedly may not have cleaned up npm.
        for &group in self.server_groups.values() {
            process::signal_group(group, Signal::SIGKILL);
        }
    }
}

/// Handles a message from a running worker this coordinator attached to.
fn watch_attached(
    ui: &TerminalUi,
    worker: Worker,
    attachment_id: &str,
    message: Message,
) -> Result<()> {
    match message {
        Message::Output {
            stream,
            text,
            attachment_id: Some(addressed_to),
            ..
        } if addressed_to == attachment_id => ui.output(worker, stream, &text)?,
        Message::Ready { pid, .. } => ui.state(worker, WorkerState::Ready, Some(pid)),
        Message::Error { text } => {
            ui.state(worker, WorkerState::Failed, None);
            ui.notice(&format!("{worker}: {text}"))?;
        }
        _ => {}
    }
    Ok(())
}

/// Checks every target's checkout and locates NVM, returning its directory.
fn launch_requirements(workspace: &Workspace, targets: &[Worker]) -> Result<PathBuf> {
    for &worker in targets {
        let checkout = workspace.checkout(worker);
        if !checkout.is_dir() {
            bail!(
                "Missing checkout: {}. Run devspace init first.",
                checkout.display()
            );
        }
    }
    let configured = env::var_os("NVM_DIR")
        .filter(|directory| !directory.is_empty())
        .map(PathBuf::from);
    let nvm_directory = match configured {
        Some(directory) => directory,
        None => env::home_dir().unwrap_or_default().join(".nvm"),
    };
    let nvm_directory = nvm_directory
        .canonicalize()
        .or_else(|_| path::absolute(&nvm_directory))?;
    let script = nvm_directory.join("nvm.sh");
    if !script.is_file() {
        bail!(
            "NVM was not found at {}. Install NVM or set NVM_DIR.",
            script.display()
        );
    }
    Ok(nvm_directory)
}

fn spawn_supervisor(workspace: &Workspace, worker: Worker, nvm_directory: &Path) -> Result<Child> {
    let mut command = Command::new(env::current_exe()?);
    command
        .arg(supervisor::SUBCOMMAND)
        .arg(workspace.root())
        .arg(worker.name())
        .current_dir(workspace.root())
        .env("NVM_DIR", nvm_directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Detached from this terminal, so the worker survives Ctrl+C and hangups.
    Ok(process::new_session(&mut command).spawn()?)
}

fn stop_for_restart(
    bus: &MessageSocket,
    workspace: &Workspace,
    targets: &[Worker],
    ui: &TerminalUi,
) -> Result<()> {
    // A stopped target only needs to be started; send stop requests to live targets.
    let running = active(workspace, targets)?;
    if running.is_empty() {
        return Ok(());
    }

    request_shutdown(bus, &running, SHUTDOWN_TIMEOUT, ui)?;

    ui.notice("All selected workers reported exited; waiting 1 second before restarting...")?;
    signals::sleep(RESTART_PAUSE)?;
    // An acknowledgment precedes the worker's own exit. Never replace it until
    // it has also released the endpoint lock.
    if let Some(worker) = active(workspace, &running)?.first() {
        bail!("{worker} reported exited but its supervisor is still running.");
    }
    Ok(())
}

/// Sends `Stop` to each worker and waits for all of them to acknowledge.
fn request_shutdown(
    bus: &MessageSocket,
    workers: &[Worker],
    timeout: Duration,
    ui: &TerminalUi,
) -> Result<()> {
    let request_id = new_request_id();
    for &worker in workers {
        ui.state(worker, WorkerState::Stopping, None);
        ui.notice(&format!("Stopping {}...", worker.repository()))?;
        let stop = Message::Stop {
            request_id: request_id.clone(),
        };
        if !send(bus, worker, &stop)? {
            bail!("Could not contact {worker}; shutdown was not acknowledged.");
        }
    }

    let mut pending = workers.to_vec();
    let deadline = Instant::now() + timeout;
    while !pending.is_empty() {
        if let Some((worker, message)) = poll(bus)?
            && workers.contains(&worker)
        {
            match message {
                Message::Output { stream, text, .. } => ui.output(worker, stream, &text)?,
                Message::Error { text } => bail!("{worker}: {text}"),
                Message::Exited {
                    request_id: acknowledged,
                    pid,
                    ..
                } if acknowledged == request_id && pending.contains(&worker) => {
                    pending.retain(|&waiting| waiting != worker);
                    ui.state(worker, WorkerState::Stopped, Some(pid));
                    let repository = worker.repository();
                    ui.notice(&format!("{repository} exited (supervisor PID {pid})."))?;
                }
                _ => {}
            }
        }
        if !pending.is_empty() && Instant::now() >= deadline {
            bail!(
                "Timed out waiting for exited messages from: {}.",
                workers::names(&pending)
            );
        }
    }
    Ok(())
}

/// Asks every running worker outside `targets` to replay its output history,
/// and shows it until each has caught up to live output.
fn reattach_workers(
    bus: &MessageSocket,
    workspace: &Workspace,
    targets: &[Worker],
    ui: &TerminalUi,
    timeout: Duration,
) -> Result<Attachments> {
    let mut attachments = Attachments::new();
    for worker in Worker::ALL {
        if targets.contains(&worker) {
            continue;
        }
        let repository = worker.repository();
        if !MessageSocket::is_active(workspace, worker.into())? {
            ui.state(worker, WorkerState::Stopped, None);
            ui.notice(&format!("{repository} not running."))?;
            continue;
        }
        let request_id = new_request_id();
        ui.state(worker, WorkerState::Attaching, None);
        ui.notice(&format!(
            "Reattaching to {repository}; replaying output history..."
        ))?;
        let reattach = Message::Reattach {
            request_id: request_id.clone(),
        };
        if !send(bus, worker, &reattach)? {
            bail!("Could not reattach to {worker}.");
        }
        attachments.insert(worker, request_id);
    }

    let mut pending: Vec<_> = attachments.keys().copied().collect();
    let deadline = Instant::now() + timeout;
    while !pending.is_empty() {
        if let Some((worker, message)) = poll(bus)?
            && let Some(request_id) = attachments.get(&worker)
        {
            match message {
                Message::Error { text } => {
                    ui.state(worker, WorkerState::Failed, None);
                    bail!("{worker}: {text}");
                }
                // Ignore in-flight messages from the previous attachment. Replay
                // includes those chunks exactly once under the new attachment ID.
                Message::Output {
                    stream,
                    text,
                    attachment_id: Some(addressed_to),
                    ..
                } if addressed_to == *request_id => ui.output(worker, stream, &text)?,
                Message::Reattached {
                    attachment_id,
                    pid,
                    ready,
                    ..
                } if attachment_id == *request_id && pending.contains(&worker) => {
                    pending.retain(|&waiting| waiting != worker);
                    let state = if ready {
                        WorkerState::Ready
                    } else {
                        WorkerState::Starting
                    };
                    ui.state(worker, state, Some(pid));
                    let repository = worker.repository();
                    ui.notice(&format!("{repository} reattached (supervisor PID {pid})."))?;
                }
                _ => {}
            }
        }
        if !pending.is_empty() && Instant::now() >= deadline {
            bail!("Timed out reattaching to: {}.", workers::names(&pending));
        }
    }
    Ok(attachments)
}

/// The subset of `workers` whose supervisors are running, in the same order.
fn active(workspace: &Workspace, workers: &[Worker]) -> Result<Vec<Worker>> {
    let mut active = Vec::new();
    for &worker in workers {
        if MessageSocket::is_active(workspace, worker.into())? {
            active.push(worker);
        }
    }
    Ok(active)
}

/// Waits briefly for a message from a worker. A pending signal ends the wait
/// as an error, which is how Ctrl+C gets out of every coordinator loop.
fn poll(bus: &MessageSocket) -> Result<Option<(Worker, Message)>> {
    signals::check()?;
    let received = bus.receive()?;
    Ok(received.and_then(|envelope| Some((envelope.source.worker()?, envelope.message))))
}

/// Sends to a worker. Returns `false` if its supervisor is not running.
fn send(bus: &MessageSocket, worker: Worker, message: &Message) -> Result<bool> {
    let delivered = bus.send(worker.into(), message, signals::pending)?;
    signals::check()?;
    Ok(delivered)
}

fn new_request_id() -> String {
    Uuid::new_v4().simple().to_string()
}
