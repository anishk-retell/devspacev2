//! `ds`, the devspace command: scaffolding for running the Retell backend and
//! dashboard locally.

mod commands;
mod coordinator;
mod dependencies;
mod error;
mod nvm;
mod output_history;
mod process;
mod signals;
mod supervisor;
mod uds;
mod ui;
mod workers;
mod workspace;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::builder::PossibleValuesParser;
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand};

use crate::commands::start::Request;
use crate::workers::Worker;
use crate::workspace::Workspace;

/// `start` target that attaches to running workers without starting any.
const ATTACH_ONLY: &str = "none";

#[derive(Parser)]
#[command(
    name = "ds",
    version,
    about = "Local Retell development workspace: backend + dashboard",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Show the command guide
    Help,
    /// Set up the current, empty directory: clone both repositories, install their dependencies, and write CLAUDE.md and AGENTS.md
    Init,
    /// Start missing workers, restart selected workers, or attach with none
    Start {
        /// Restart these workers; omit to start missing workers; none only attaches to existing workers
        #[arg(
            value_name = "WORKER",
            value_parser = PossibleValuesParser::new(workers::target_names().chain([ATTACH_ONLY]))
        )]
        workers: Vec<String>,
    },
    /// Stop selected development workers (all by default) and their Node/npm subprocesses
    Stop {
        /// Stop these workers; omit to stop all workers
        #[arg(
            value_name = "WORKER",
            value_parser = PossibleValuesParser::new(workers::target_names())
        )]
        workers: Vec<String>,
    },
    /// Delete all temporary copies created by ds squash, including local edits
    Clean,
    /// Leave local branch or GitHub PR changes unstaged in a temporary copy and print its path
    Squash {
        #[arg(value_name = "REPOSITORY_OR_PR_URL")]
        source: commands::squash::Source,
    },
    /// Supervise one development server; launched by `start`
    #[command(name = supervisor::SUBCOMMAND, hide = true)]
    Supervise { root: PathBuf, worker: Worker },
    /// Install a checkout's dependencies if they are stale; launched by `init` and the supervisor
    #[command(name = dependencies::SUBCOMMAND, hide = true)]
    EnsureDependencies,
}

fn main() -> ExitCode {
    let code = match Cli::parse().command.unwrap_or(Command::Help) {
        Command::Help => commands::help::run(),
        Command::Init => commands::init::run(),
        Command::Start { workers } => commands::start::run(start_request(&workers)),
        Command::Stop { workers } if workers.is_empty() => commands::stop::run(&Worker::ALL),
        Command::Stop { workers } => commands::stop::run(&workers::select(&workers)),
        Command::Clean => commands::squash::clean(),
        Command::Squash { source } => commands::squash::run(source),
        Command::Supervise { root, worker } => supervise(root, worker),
        Command::EnsureDependencies => dependencies::run(),
    };
    ExitCode::from(code)
}

fn start_request(targets: &[String]) -> Request {
    let attach_only = targets.iter().any(|target| target == ATTACH_ONLY);
    if attach_only && targets.len() != 1 {
        Cli::command()
            .error(ErrorKind::ArgumentConflict, "none must be used alone")
            .exit();
    }
    if attach_only {
        Request::AttachOnly
    } else if targets.is_empty() {
        Request::StartMissing
    } else {
        Request::Restart(workers::select(targets))
    }
}

fn supervise(root: PathBuf, worker: Worker) -> u8 {
    match supervisor::supervise(&Workspace::at(root), worker) {
        // The server's own exit code when it has one that fits.
        Ok(code) => u8::try_from(code).unwrap_or(1),
        Err(error) => {
            // Usually unseen: supervisors run detached with stderr discarded.
            eprintln!("{worker} supervisor failed: {error}");
            1
        }
    }
}
