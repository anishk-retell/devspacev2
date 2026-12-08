//! Turn the current, empty directory into a workspace: shallow-clone the
//! development repositories and write the guide files for coding agents.

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Command;

use crate::error::{Result, bail};
use crate::workers::Worker;
use crate::workspace::Workspace;

/// Commits of default-branch history fetched for each repository.
const CLONE_DEPTH: u32 = 20;
const CLONE_ORDER: [Worker; 2] = [Worker::Frontend, Worker::Backend];
/// Tells coding agents working in the workspace where the code is. Written
/// under both names so that every agent finds it.
const AGENT_GUIDE: &str = include_str!("../../assets/workspace_agents.md");
const AGENT_GUIDE_FILES: [&str; 2] = ["CLAUDE.md", "AGENTS.md"];

pub fn run() -> u8 {
    match init_workspace() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("Init failed: {error}");
            1
        }
    }
}

fn init_workspace() -> Result<()> {
    let root = env::current_dir()?.canonicalize()?;
    if fs::read_dir(&root)?.next().is_some() {
        bail!(
            "{} is not empty. Run devspace init in an empty directory.",
            root.display()
        );
    }
    let workspace = Workspace::at(root);

    let mut created = Vec::new();
    let populated = populate(&workspace, &mut created);
    if populated.is_err() {
        // The directory was empty, so everything in `created` is ours. Removing
        // it lets init be rerun once the problem is fixed.
        for path in created.iter().rev() {
            let _ = if path.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
        }
    }
    populated?;

    println!(
        "Development repositories are ready in {}",
        workspace.root().display()
    );
    Ok(())
}

/// Fills the workspace, recording each path in `created` before making it.
fn populate(workspace: &Workspace, created: &mut Vec<PathBuf>) -> Result<()> {
    for worker in CLONE_ORDER {
        let repository = worker.repository();
        let destination = workspace.checkout(worker);
        println!(
            "Cloning {repository} into {} (depth {CLONE_DEPTH})",
            destination.display()
        );
        created.push(destination.clone());
        let status = Command::new("git")
            .args(["clone", "--depth", &CLONE_DEPTH.to_string()])
            .arg(format!("https://github.com/RetellAI/{repository}.git"))
            .arg(&destination)
            .status();
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => bail!("git clone of {repository} failed ({status})."),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                bail!("Git is required. Install Git and rerun init.")
            }
            Err(error) => return Err(error.into()),
        }
    }

    created.push(workspace.socket_directory());
    workspace.create_socket_directory()?;
    for name in AGENT_GUIDE_FILES {
        let path = workspace.root().join(name);
        created.push(path.clone());
        fs::write(path, AGENT_GUIDE)?;
    }
    Ok(())
}
