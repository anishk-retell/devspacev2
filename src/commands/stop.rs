//! Stop selected development workers (all by default) and their Node/npm subprocesses.

use super::announce;
use crate::coordinator;
use crate::error::{Error, Result};
use crate::signals;
use crate::workers::Worker;
use crate::workspace::Workspace;

pub fn run(selected: &[Worker]) -> u8 {
    let Err(error) = stop(selected) else {
        return 0;
    };
    match &error {
        Error::Interrupted => {
            announce("\nStopped waiting; shutdown requests already sent will still complete.");
        }
        Error::Terminated => {}
        Error::Failed(message) => eprintln!("Stop failed: {message}"),
    }
    error.exit_code()
}

fn stop(selected: &[Worker]) -> Result<()> {
    signals::install()?;
    coordinator::stop_workers(&Workspace::discover()?, selected)
}
