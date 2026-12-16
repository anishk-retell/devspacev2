//! The two development servers and the aliases that select them.

use std::fmt;

use clap::ValueEnum;
use clap::builder::{PossibleValuesParser, TypedValueParser};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, ValueEnum)]
pub enum Worker {
    Backend,
    Frontend,
}

impl Worker {
    pub const ALL: [Self; 2] = [Self::Backend, Self::Frontend];

    /// Name used on the command line, in messages, and for the worker's socket.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Backend => "backend",
            Self::Frontend => "frontend",
        }
    }

    /// GitHub repository, which is also the checkout directory in the workspace.
    pub const fn repository(self) -> &'static str {
        match self {
            Self::Backend => "retell-backend",
            Self::Frontend => "retell-dashboard-v2",
        }
    }
}

impl fmt::Display for Worker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// Worker aliases shared by lifecycle commands.
const TARGETS: [(&str, &[Worker]); 5] = [
    ("be", &[Worker::Backend]),
    ("backend", &[Worker::Backend]),
    ("fe", &[Worker::Frontend]),
    ("frontend", &[Worker::Frontend]),
    ("all", &Worker::ALL),
];

pub fn target_names() -> impl Iterator<Item = &'static str> {
    TARGETS.iter().map(|(name, _)| *name)
}

/// Accepts a repository name on the command line and turns it into its worker.
pub fn repository_parser() -> impl TypedValueParser<Value = Worker> {
    PossibleValuesParser::new(Worker::ALL.map(Worker::repository)).map(|name| {
        Worker::ALL
            .into_iter()
            .find(|worker| worker.repository() == name)
            .expect("only repository names are possible values")
    })
}

/// Expands target aliases into workers, deduplicated in first-mention order.
pub fn select(targets: &[String]) -> Vec<Worker> {
    let mut selected = Vec::new();
    let workers = targets
        .iter()
        .filter_map(|target| TARGETS.iter().find(|(name, _)| name == target))
        .flat_map(|(_, workers)| workers.iter().copied());
    for worker in workers {
        if !selected.contains(&worker) {
            selected.push(worker);
        }
    }
    selected
}

/// Worker names for an error message: sorted and comma-separated.
pub fn names(workers: &[Worker]) -> String {
    let mut names: Vec<_> = workers.iter().map(|worker| worker.name()).collect();
    names.sort_unstable();
    names.join(", ")
}
