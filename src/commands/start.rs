//! Start missing workers, restart selected workers, or attach with `none`.

use std::convert::Infallible;
use std::env;

use super::announce;
use crate::coordinator;
use crate::error::{Error, Result};
use crate::signals;
use crate::workers::Worker;
use crate::workspace::Workspace;

pub enum Request {
    /// Start whichever workers are not running and attach to the rest.
    StartMissing,
    /// Replace these workers and attach to the others.
    Restart(Vec<Worker>),
    /// Attach to running workers without starting anything.
    AttachOnly,
}

pub fn run(request: Request) -> u8 {
    let (selected, restart) = match request {
        Request::StartMissing => (Worker::ALL.to_vec(), false),
        Request::Restart(workers) => (workers, true),
        Request::AttachOnly => (Vec::new(), false),
    };
    // Only launching servers needs AWS credentials; viewing running ones does not.
    let in_aws_vault = env::vars_os().any(|(name, _)| name.to_string_lossy().contains("AWS"));
    if !selected.is_empty() && !in_aws_vault {
        eprintln!("Not in AWS vault environment");
        return 1;
    }

    let Err(error) = coordinate(&selected, restart);
    match &error {
        Error::Interrupted => announce("\nCoordinator exiting; worker processes remain running."),
        Error::Terminated => {}
        Error::Failed(message) => eprintln!("Start failed: {message}"),
    }
    error.exit_code()
}

fn coordinate(selected: &[Worker], restart: bool) -> Result<Infallible> {
    signals::install()?;
    coordinator::run_servers(&Workspace::discover()?, selected, restart)
}
