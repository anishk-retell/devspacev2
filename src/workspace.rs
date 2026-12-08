//! Locates the workspace created by `devspace init` and the files inside it.

use std::env;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::error::{Result, bail};
use crate::workers::Worker;

/// Runtime directory for sockets, endpoint locks, and output journals. Its
/// presence is also what marks a directory as a workspace.
const SOCKET_DIRECTORY: &str = ".devspace_uds";

pub struct Workspace {
    root: PathBuf,
}

impl Workspace {
    /// Treats `root` as a workspace without checking that it is one.
    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    /// Finds the workspace containing the current directory, so commands also
    /// work from inside a checkout.
    pub fn discover() -> Result<Self> {
        let current = env::current_dir()?.canonicalize()?;
        let root = current
            .ancestors()
            .find(|directory| directory.join(SOCKET_DIRECTORY).is_dir());
        match root {
            Some(root) => Ok(Self::at(root.to_path_buf())),
            None => bail!(
                "No devspace workspace (a directory containing {SOCKET_DIRECTORY}/) found at or \
                 above {}. Run devspace init in an empty directory first.",
                current.display()
            ),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn socket_directory(&self) -> PathBuf {
        self.root.join(SOCKET_DIRECTORY)
    }

    pub fn create_socket_directory(&self) -> io::Result<PathBuf> {
        let directory = self.socket_directory();
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)?;
        Ok(directory)
    }

    pub fn checkout(&self, worker: Worker) -> PathBuf {
        self.root.join(worker.repository())
    }

    /// Plain-text copy of the worker's output, kept in the workspace root.
    pub fn log_path(&self, worker: Worker) -> PathBuf {
        self.root.join(format!("{}.log", worker.repository()))
    }
}
