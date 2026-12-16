//! Turn the current, empty directory into a workspace: shallow-clone the
//! development repositories, install their dependencies, and write the guide
//! files for coding agents.

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use super::announce;
use crate::error::{Error, Result, bail};
use crate::nvm;
use crate::process;
use crate::signals;
use crate::workers::Worker;
use crate::workspace::Workspace;

/// Commits of default-branch history fetched for each repository.
const CLONE_DEPTH: u32 = 20;
/// Tells coding agents working in the workspace where the code is. Written
/// under both names so that every agent finds it.
const AGENT_GUIDE: &str = include_str!("../../assets/workspace_agents.md");
const AGENT_GUIDE_FILES: [&str; 2] = ["CLAUDE.md", "AGENTS.md"];
/// How often running steps check for cancellation, and init for signals.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub fn run() -> u8 {
    let Err(error) = init_workspace() else {
        return 0;
    };
    match &error {
        Error::Interrupted => announce("\nInit interrupted."),
        Error::Terminated => {}
        Error::Failed(message) => eprintln!("Init failed: {message}"),
    }
    error.exit_code()
}

fn init_workspace() -> Result<()> {
    signals::install()?;
    let root = env::current_dir()?.canonicalize()?;
    if fs::read_dir(&root)?.next().is_some() {
        bail!(
            "{} is not empty. Run ds init in an empty directory.",
            root.display()
        );
    }
    // Found before cloning, so that a missing NVM is reported right away.
    let nvm_directory = nvm::locate()?;
    let workspace = Workspace::at(root);

    let mut created = Vec::new();
    let populated = populate(&workspace, &nvm_directory, &mut created);
    if populated.is_err() {
        // The directory was empty, so everything in `created` is ours. Removing
        // it lets init be rerun once the problem is fixed.
        announce("Removing the incomplete workspace...");
        remove(&created);
    }
    populated?;

    announce(&format!(
        "Development repositories are ready in {}",
        workspace.root().display()
    ));
    Ok(())
}

fn remove(created: &[PathBuf]) {
    for path in created.iter().rev() {
        let removed = if path.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };
        // Paths are recorded before they are made, so some may not exist.
        if let Err(error) = removed
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("Could not remove {}: {error}", path.display());
        }
    }
}

/// Fills the workspace, recording each path in `created` before making it.
fn populate(workspace: &Workspace, nvm_directory: &Path, created: &mut Vec<PathBuf>) -> Result<()> {
    created.extend(Worker::ALL.map(|worker| workspace.checkout(worker)));
    set_up_checkouts(workspace, nvm_directory)?;

    created.push(workspace.socket_directory());
    workspace.create_socket_directory()?;
    for name in AGENT_GUIDE_FILES {
        let path = workspace.root().join(name);
        created.push(path.clone());
        fs::write(path, AGENT_GUIDE)?;
    }
    Ok(())
}

/// Sets up every checkout at once. The first failure, or a signal, stops the
/// others. No setup process is left running when this returns.
fn set_up_checkouts(workspace: &Workspace, nvm_directory: &Path) -> Result<()> {
    let cancelled = AtomicBool::new(false);
    thread::scope(|scope| {
        let (finished, outcomes) = mpsc::channel();
        for worker in Worker::ALL {
            let finished = finished.clone();
            let setup = CheckoutSetup {
                worker,
                checkout: workspace.checkout(worker),
                nvm_directory,
                cancelled: &cancelled,
            };
            scope.spawn(move || {
                // Nobody is listening any more if another setup already failed.
                let _ = finished.send(setup.run());
            });
        }
        drop(finished);
        let outcome = wait_for_all(&outcomes);
        // Leaving the scope waits for the setups that are still running.
        cancelled.store(true, Ordering::SeqCst);
        outcome
    })
}

/// Waits until every sender is done, or for the first failure or signal.
fn wait_for_all(outcomes: &Receiver<Result<()>>) -> Result<()> {
    loop {
        signals::check()?;
        match outcomes.recv_timeout(POLL_INTERVAL) {
            Ok(outcome) => outcome?,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// Clones one repository and installs its dependencies.
struct CheckoutSetup<'a> {
    worker: Worker,
    checkout: PathBuf,
    nvm_directory: &'a Path,
    /// Set once init is giving up, e.g. because the other setup failed.
    cancelled: &'a AtomicBool,
}

impl CheckoutSetup<'_> {
    fn run(&self) -> Result<()> {
        self.clone_repository()?;
        self.install_dependencies()
    }

    fn clone_repository(&self) -> Result<()> {
        let repository = self.worker.repository();
        self.report(&format!(
            "Cloning {repository} into {} (depth {CLONE_DEPTH})",
            self.checkout.display()
        ));
        let mut command = Command::new("git");
        command
            .args(["clone", "--depth", &CLONE_DEPTH.to_string()])
            .arg(format!("https://github.com/RetellAI/{repository}.git"))
            .arg(&self.checkout)
            // Two clones cannot share one terminal prompt; fail instead.
            .env("GIT_TERMINAL_PROMPT", "0");
        let status = self.run_step(&mut command)?;
        if !status.success() {
            bail!("git clone of {repository} failed ({status}).");
        }
        Ok(())
    }

    /// Goes through the same steps as `start`, whose first run then finds the
    /// dependencies up to date.
    fn install_dependencies(&self) -> Result<()> {
        let mut command = nvm::prepared_shell(self.worker, &self.checkout, "")?;
        command.env("NVM_DIR", self.nvm_directory);
        let status = self.run_step(&mut command)?;
        if !status.success() {
            let repository = self.worker.repository();
            bail!("Dependency setup for {repository} failed ({status}).");
        }
        self.report("Dependencies are ready.");
        Ok(())
    }

    /// Runs `command` to completion, relaying its output. If init gives up
    /// first, stops the command and everything it started.
    fn run_step(&self, command: &mut Command) -> Result<ExitStatus> {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Its own process group lets cancellation take the whole tree down.
        let mut child = match process::new_session(command).spawn() {
            Ok(child) => child,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let program = command.get_program().display();
                bail!("`{program}` is required. Install it and rerun init.");
            }
            Err(error) => return Err(error.into()),
        };
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let (stdout_label, stderr_label) = (self.label(), self.label());
        let readers = [
            thread::spawn(move || relay(stdout, io::stdout(), &stdout_label)),
            thread::spawn(move || relay(stderr, io::stderr(), &stderr_label)),
        ];
        let status = loop {
            if self.cancelled.load(Ordering::SeqCst) {
                break None;
            }
            match process::wait_until(&mut child, Instant::now() + POLL_INTERVAL) {
                Ok(None) => {}
                exited => break exited.transpose(),
            }
        };
        if !matches!(status, Some(Ok(_))) {
            process::stop_tree(&mut child);
        }
        process::wait_for_readers(&readers);
        match status {
            Some(status) => Ok(status?),
            // Not reported: init already knows why it is giving up.
            None => Err(Error::Interrupted),
        }
    }

    fn report(&self, message: &str) {
        announce(&format!("{}{message}", self.label()));
    }

    /// Tells the interleaved output of the checkouts apart.
    fn label(&self) -> String {
        format!("{:<8} | ", self.worker.name())
    }
}

/// Copies `pipe` to `output` with `label` before each line. Whole lines are
/// written at once so that concurrent relays cannot split them.
fn relay(pipe: impl Read, mut output: impl Write, label: &str) {
    for line in BufReader::new(pipe).split(b'\n') {
        let Ok(line) = line else { return };
        let labeled = [label.as_bytes(), &line, b"\n"].concat();
        // Keep draining without a reader, so that the command is not blocked.
        let _ = output.write_all(&labeled);
    }
}
