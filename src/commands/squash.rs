//! Squash a local checkout or GitHub pull request in a private temporary directory.

use std::env;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use uuid::Uuid;

use super::announce;
use crate::error::{Error, Result, bail};
use crate::signals;
use crate::workers::Worker;
use crate::workspace::Workspace;

/// The default branch as of the checkout's last fetch. Commits that are not on
/// it are the ones to squash.
const BASE_BRANCH: &str = "origin/HEAD";
/// Left out of the copy at every level.
const EXCLUDED_NAME: &str = "node_modules";
/// Inherited variables, e.g. from a git hook, that would make git read or write
/// files outside the copy.
const REDIRECTING_VARIABLES: [&str; 5] = [
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
];

#[derive(Clone, Debug)]
pub enum Source {
    Local(Worker),
    PullRequest { repository: String, number: String },
}

impl std::str::FromStr for Source {
    type Err = &'static str;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        if let Some(worker) = Worker::ALL.into_iter().find(|w| w.repository() == value) {
            return Ok(Self::Local(worker));
        }
        let url = regex::Regex::new(
            r"^https://github\.com/([a-zA-Z0-9-]+/[a-zA-Z0-9_.-]+)/pull/([1-9][0-9]*)(?:[/?#]|$)",
        )
        .unwrap();
        let parts = url
            .captures(value)
            .ok_or("expected retell-backend, retell-dashboard-v2, or a GitHub pull request URL")?;
        Ok(Self::PullRequest {
            repository: parts[1].to_owned(),
            number: parts[2].to_owned(),
        })
    }
}

/// Prints only the copy's path to stdout, so that it can be used in scripts.
pub fn run(source: Source) -> u8 {
    let error = match squash(source) {
        Ok(copy) => {
            announce(&copy.display().to_string());
            return 0;
        }
        Err(error) => error,
    };
    match &error {
        Error::Interrupted => eprintln!("\nSquash interrupted."),
        Error::Terminated => {}
        Error::Failed(message) => eprintln!("Squash failed: {message}"),
    }
    error.exit_code()
}

/// Returns the path of the squashed copy.
fn squash(source: Source) -> Result<PathBuf> {
    signals::install()?;
    let prefix = match &source {
        Source::Local(worker) => worker.repository(),
        Source::PullRequest { .. } => "ds",
    };
    let name = format!("{prefix}-squash-{}", Uuid::new_v4());
    let copy = env::temp_dir().join(name);
    // Private, because checkouts contain untracked files such as .env.
    DirBuilder::new().mode(0o700).create(&copy)?;
    let squashed = match source {
        Source::Local(worker) => squash_local(worker, &copy),
        Source::PullRequest { repository, number } => squash_pr(&copy, &repository, &number),
    };
    if squashed.is_err()
        && let Err(error) = fs::remove_dir_all(&copy)
    {
        eprintln!("Could not remove {}: {error}", copy.display());
    }
    squashed.map(|()| copy)
}

fn squash_local(worker: Worker, copy: &Path) -> Result<()> {
    let checkout = Workspace::discover()?.checkout(worker);
    if !checkout.is_dir() {
        bail!(
            "Missing checkout: {}. Run ds init first.",
            checkout.display()
        );
    }
    // In a linked worktree, .git is a file that names the original repository.
    // A copy of it would still name that repository, and git would change it.
    if !fs::symlink_metadata(checkout.join(".git")).is_ok_and(|git| git.is_dir()) {
        bail!(
            "{} has no .git directory of its own, so it cannot be copied safely.",
            checkout.display()
        );
    }

    eprintln!("Copying {} (without {EXCLUDED_NAME})", checkout.display());
    copy_directory(&checkout, copy)?;
    squash_branch(copy, BASE_BRANCH)
}

fn squash_pr(copy: &Path, repository: &str, number: &str) -> Result<()> {
    let url = format!("https://github.com/{repository}");
    let output = Command::new("gh")
        .current_dir(copy)
        .args([
            "pr",
            "view",
            number,
            "--repo",
            &format!("github.com/{repository}"),
            "--json",
            "baseRefName",
            "--jq",
            ".baseRefName",
        ])
        .output()
        .map_err(|error| Error::Failed(format!("Could not run GitHub CLI (gh): {error}")))?;
    signals::check()?;
    if !output.status.success() {
        bail!(
            "Could not read PR #{number}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let target = String::from_utf8_lossy(&output.stdout);
    let base = format!("refs/heads/{}", target.trim());
    git(copy, &["init"])?;
    git(copy, &["check-ref-format", &base])?;
    git(copy, &["remote", "add", "origin", &format!("{url}.git")])?;
    // GitHub exposes this ref on the base repository even for fork PRs.
    let head = format!("refs/pull/{number}/head:refs/ds/head");
    eprintln!("Fetching {repository}#{number}");
    git(
        copy,
        &[
            "fetch",
            "--no-tags",
            "origin",
            &head,
            &format!("{base}:refs/ds/base"),
        ],
    )?;
    git(
        copy,
        &["checkout", "-b", &format!("pr-{number}"), "refs/ds/head"],
    )?;
    squash_branch(copy, "refs/ds/base")
}

/// Copies the contents of `source` into the existing directory `destination`.
fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    let Some(entries) = unless_gone(source, fs::read_dir(source))? else {
        return Ok(());
    };
    for entry in entries {
        signals::check()?;
        let entry = entry?;
        if entry.file_name() == EXCLUDED_NAME {
            continue;
        }
        let (from, to) = (entry.path(), destination.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            fs::create_dir(&to)?;
            copy_directory(&from, &to)?;
        } else if kind.is_symlink() {
            let copied = fs::read_link(&from).and_then(|target| symlink(target, &to));
            unless_gone(&from, copied)?;
        } else if kind.is_file() {
            unless_gone(&from, fs::copy(&from, &to))?;
        }
        // Anything else is a socket or pipe of a running process.
    }
    Ok(())
}

/// `None` if `path` no longer exists: running dev servers keep replacing their
/// build output while it is being copied.
fn unless_gone<T>(path: &Path, result: io::Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => bail!("Could not copy {}: {error}", path.display()),
    }
}

/// Replaces the commits that the current branch of `copy` adds to the specified
/// branch with a single one. The index and the files are left alone, so
/// uncommitted changes stay uncommitted.
fn squash_branch(copy: &Path, base_branch: &str) -> Result<()> {
    let branch = git(copy, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let head = git(copy, &["rev-parse", "HEAD"])?;
    // After merges from the base branch, this is the latest merged commit,
    // which keeps the merged changes out of the squashed commit.
    let base = match git(copy, &["merge-base", base_branch, "HEAD"]) {
        Err(Error::Failed(reason)) => bail!(
            "Could not find where {branch} left {base_branch}: {reason} If the checkout's shallow \
             history does not reach that far, run git fetch --deepen=100 in it and try again."
        ),
        base => base?,
    };
    if base == head {
        bail!("{branch} has no commits that are not on {base_branch}.");
    }

    let range = format!("{base}..{head}");
    let commits = git(
        copy,
        &["log", "--reverse", "--no-merges", "--format=* %s", &range],
    )?;
    let subject = format!("Squash {branch}");
    let tree = format!("{head}^{{tree}}");
    let squashed = git(
        copy,
        &[
            "commit-tree",
            "-p",
            &base,
            "-m",
            &subject,
            "-m",
            &commits,
            &tree,
        ],
    )?;
    git(
        copy,
        &["update-ref", "-m", "ds squash", "HEAD", &squashed, &head],
    )?;

    eprintln!("Squashed {branch} into one commit:\n{commits}");
    if !git(copy, &["status", "--porcelain"])?.is_empty() {
        eprintln!("Uncommitted changes were copied too, but are not part of that commit.");
    }
    Ok(())
}

/// Runs git on the repository in `copy`, and on no other, and returns what it
/// printed.
fn git(copy: &Path, arguments: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command
        // Hooks and file system monitors are the checkout's own programs, which
        // could do anything.
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "core.fsmonitor=false"])
        .args(arguments)
        .current_dir(copy)
        // Explicit, so that git neither searches for a repository nor follows a
        // core.worktree setting back to the checkout.
        .env("GIT_DIR", copy.join(".git"))
        .env("GIT_WORK_TREE", copy)
        .stdin(Stdio::null());
    for variable in REDIRECTING_VARIABLES {
        command.env_remove(variable);
    }
    let output = match command.output() {
        Ok(output) => output,
        Err(error) => bail!("Could not run git: {error}"),
    };
    // Ctrl+C also reaches git; report it as an interruption, not a failure.
    signals::check()?;
    if !output.status.success() {
        bail!(
            "git {} failed ({}). {}",
            arguments[0],
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
