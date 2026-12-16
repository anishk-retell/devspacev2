//! Runs a checkout's commands under the Node version its `.nvmrc` selects,
//! with its dependencies installed.

use std::env;
use std::io;
use std::path::{self, Path, PathBuf};
use std::process::Command;

use crate::dependencies;
use crate::error::{Result, bail};
use crate::workers::Worker;

/// Runs under `bash -c` from a checkout, with `$1` set to this executable and
/// `$2` to its dependency-check subcommand.
const PREPARE_SCRIPT: &str = r#"set -e
source "$NVM_DIR/nvm.sh" --no-use
nvm use
"$1" "$2"
"#;

/// Finds the NVM installation, which [`prepared_shell`] expects in `NVM_DIR`.
pub fn locate() -> Result<PathBuf> {
    let configured = env::var_os("NVM_DIR")
        .filter(|directory| !directory.is_empty())
        .map(PathBuf::from);
    let directory = match configured {
        Some(directory) => directory,
        None => env::home_dir().unwrap_or_default().join(".nvm"),
    };
    let directory = directory
        .canonicalize()
        .or_else(|_| path::absolute(&directory))?;
    let script = directory.join("nvm.sh");
    if !script.is_file() {
        bail!(
            "NVM was not found at {}. Install NVM or set NVM_DIR.",
            script.display()
        );
    }
    Ok(directory)
}

/// A shell that selects the checkout's Node version, installs its dependencies
/// if they are stale, and then runs `next`. It exits at the first failed step.
pub fn prepared_shell(worker: Worker, checkout: &Path, next: &str) -> io::Result<Command> {
    let mut command = Command::new("bash");
    command
        .arg("-c")
        .arg(format!("{PREPARE_SCRIPT}{next}"))
        .arg(worker.name())
        .arg(env::current_exe()?)
        .arg(dependencies::SUBCOMMAND)
        .current_dir(checkout);
    Ok(command)
}
