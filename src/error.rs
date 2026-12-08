//! How a command ends when it does not succeed.

use std::fmt;

/// Signals are modeled as errors so they unwind the coordinator's loops the
/// same way a failure does, while still being reported differently.
#[derive(Debug)]
pub enum Error {
    /// Ctrl+C (SIGINT): the user detached.
    Interrupted,
    /// SIGTERM: the process was asked to exit.
    Terminated,
    Failed(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Shell convention: 128 plus the signal number for signals, 1 for failures.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Interrupted => 130,
            Self::Terminated => 143,
            Self::Failed(_) => 1,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interrupted => formatter.write_str("interrupted"),
            Self::Terminated => formatter.write_str("terminated"),
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

/// Returns early with [`Error::Failed`], formatted like `format!`.
macro_rules! bail {
    ($($argument:tt)*) => {
        return Err($crate::error::Error::Failed(format!($($argument)*)))
    };
}
pub(crate) use bail;
