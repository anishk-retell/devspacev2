//! Reuse dependencies only when the inputs match a successful `npm ci`.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

/// Hidden subcommand the supervisor's launch script runs from a checkout,
/// after `nvm use` has selected that checkout's Node version.
pub const SUBCOMMAND: &str = "__ensure-dependencies";

/// Deleting this file from a checkout's `node_modules` forces a clean install.
const MARKER_NAME: &str = ".chat-escalation-install.json";
const INPUT_FILES: [&str; 4] = [
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    ".npmrc",
];

/// Record of the last successful install, stored inside `node_modules`.
#[derive(PartialEq, Serialize, Deserialize)]
struct Marker {
    fingerprint: String,
    /// Digest of npm's own record of what it installed.
    installed_lock: Option<String>,
}

struct Failure {
    message: String,
    exit_code: u8,
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self {
            message: error.to_string(),
            exit_code: 1,
        }
    }
}

/// Installs the current directory's dependencies if they are missing or
/// stale. Returns the process exit code.
pub fn run() -> u8 {
    let ensured = env::current_dir()
        .map_err(Failure::from)
        .and_then(|directory| ensure_dependencies(&directory));
    match ensured {
        Ok(()) => 0,
        Err(failure) => {
            eprintln!("Dependency setup failed: {}", failure.message);
            failure.exit_code
        }
    }
}

fn ensure_dependencies(directory: &Path) -> Result<(), Failure> {
    let name = directory.file_name().unwrap_or_default().to_string_lossy();
    let modules = directory.join("node_modules");
    let marker = modules.join(MARKER_NAME);
    let hidden_lock = modules.join(".package-lock.json");
    let mut expected = Marker {
        fingerprint: dependency_fingerprint(directory)?,
        installed_lock: file_digest(&hidden_lock)?,
    };
    let cached = fs::read(&marker)
        .ok()
        .and_then(|contents| serde_json::from_slice::<Marker>(&contents).ok());

    if modules.is_dir() && cached.as_ref() == Some(&expected) {
        println!("[{name}] Dependencies unchanged; skipping npm ci.");
        return Ok(());
    }

    println!("[{name}] Installing dependencies with npm ci.");
    // Invalidate the old success marker before npm can modify node_modules.
    match fs::remove_file(&marker) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let status = Command::new("npm")
        .arg("ci")
        .current_dir(directory)
        .status()?;
    check("npm ci", status)?;
    fs::create_dir_all(&modules)?;
    expected.installed_lock = file_digest(&hidden_lock)?;
    // Written under another name first so a marker is never half-written.
    let temporary = marker.with_extension("tmp");
    fs::write(
        &temporary,
        serde_json::to_string(&expected).map_err(io::Error::from)? + "\n",
    )?;
    fs::rename(&temporary, &marker)?;
    Ok(())
}

/// Hash of everything that decides what `npm ci` would install.
fn dependency_fingerprint(directory: &Path) -> Result<String, Failure> {
    let files = INPUT_FILES
        .iter()
        .map(|name| Ok((*name, file_digest(&directory.join(name))?)))
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    // npm also accepts installation settings through environment variables.
    // Only the final hash is persisted, never configuration values or tokens.
    let npm_config: BTreeMap<String, String> = env::vars_os()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .filter(|(key, _)| key.to_ascii_lowercase().starts_with("npm_config_"))
        .collect();
    let inputs = json!({
        "schema": 1,
        "files": files,
        "node": tool_version("node")?,
        "npm": tool_version("npm")?,
        "node_env": env::var_os("NODE_ENV").map(|value| value.to_string_lossy().into_owned()),
        "npm_config": npm_config,
        "user_npmrc": file_digest(&user_npmrc())?,
    });
    Ok(hex_digest(inputs.to_string().as_bytes()))
}

fn user_npmrc() -> PathBuf {
    ["NPM_CONFIG_USERCONFIG", "npm_config_userconfig"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(".npmrc")))
        .unwrap_or_default()
}

fn tool_version(tool: &str) -> Result<String, Failure> {
    let output = Command::new(tool)
        .arg("--version")
        .stderr(Stdio::inherit())
        .output()?;
    check(&format!("{tool} --version"), output.status)?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Fails with the command's own exit code, or 128 plus its fatal signal.
fn check(command: &str, status: ExitStatus) -> Result<(), Failure> {
    if status.success() {
        return Ok(());
    }
    let exit_code = status.code().or(status.signal().map(|signal| 128 + signal));
    Err(Failure {
        message: format!("`{command}` failed ({status})."),
        exit_code: exit_code
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(1),
    })
}

/// SHA-256 of a file's contents, or `None` if it is not a regular file.
fn file_digest(path: &Path) -> io::Result<Option<String>> {
    if !path.is_file() {
        return Ok(None);
    }
    Ok(Some(hex_digest(&fs::read(path)?)))
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
