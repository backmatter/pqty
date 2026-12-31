use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::de::DeserializeOwned;
use tempfile::TempDir;

use crate::{Result, message};

pub(crate) struct Binaries {
    pub(crate) pqty: PathBuf,
    pub(crate) pqty_fls: PathBuf,
}

impl Binaries {
    pub(crate) fn build(repo: &Path) -> Result<Self> {
        let mut build = cargo();
        build
            .current_dir(repo)
            .args(["build", "--quiet", "--locked", "--package", "pqty"])
            .args(["--package", "pqty-fls"]);
        run(&mut build)?;

        // The build above and `cargo xtask` share one profile directory.
        let xtask = std::env::current_exe()?;
        Ok(Self {
            pqty: xtask.with_file_name(binary_name("pqty")),
            pqty_fls: xtask.with_file_name(binary_name("pqty-fls")),
        })
    }
}

pub(crate) fn scratch_dir(label: &str) -> Result<TempDir> {
    let prefix = format!("pqty-{label}-");
    Ok(tempfile::Builder::new().prefix(&prefix).tempdir()?)
}

pub(crate) fn repo_root() -> Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| message("xtask manifest has no repository parent"))
}

pub(crate) fn require_tools(tools: &[&str]) -> Result<()> {
    for tool in tools {
        if !on_path(tool) {
            return Err(message(format!("required tool is missing: {tool}")));
        }
    }
    Ok(())
}

pub(crate) fn run(command: &mut Command) -> Result<()> {
    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(message(format!("{command:?} exited with {status}")))
    }
}

pub(crate) fn run_to_file(command: &mut Command, output: &Path) -> Result<()> {
    let file = File::create(output)?;
    command.stdout(Stdio::from(file));
    run(command)
}

pub(crate) fn run_to_files_allow_failure(
    command: &mut Command,
    output: &Path,
    error: &Path,
) -> Result<ExitStatus> {
    let rendered = format!("{command:?}");
    let status = command
        .stdout(Stdio::from(File::create(output)?))
        .stderr(Stdio::from(File::create(error)?))
        .status()?;
    if status.code().is_none() {
        return Err(message(format!(
            "{rendered} terminated without an exit code"
        )));
    }
    Ok(status)
}

pub(crate) fn capture(command: &mut Command) -> Result<String> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(message(format!(
            "{command:?} exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout).map_err(Into::into)
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(crate) fn read_toml<T: DeserializeOwned>(path: &Path) -> Result<T> {
    toml::from_str(&fs::read_to_string(path)?)
        .map_err(|error| message(format!("{}: {error}", path.display())))
}

pub(crate) fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut text = serde_json::to_vec_pretty(value)?;
    text.push(b'\n');
    Ok(fs::write(path, text)?)
}

pub(crate) fn nonempty_file(path: &Path) -> Result<()> {
    let size = fs::metadata(path)?.len();
    if size == 0 {
        return Err(message(format!(
            "expected a nonempty file: {}",
            path.display()
        )));
    }
    Ok(())
}

pub(crate) fn directory_bytes(path: &Path) -> Result<u64> {
    let mut total = 0_u64;
    let mut pending = vec![path.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(next)? {
            let entry = entry?;
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    Ok(total)
}

/// Handles every item in one of at most `workers` threads, which are numbered,
/// and returns the results in the order of the items.
pub(crate) fn in_parallel<I: Sync, T: Send>(
    items: &[I],
    workers: usize,
    handle: impl Fn(usize, &I) -> T + Sync,
) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for worker in 0..workers.min(items.len()) {
            let (next, results, handle) = (&next, &results, &handle);
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break;
                    };
                    let result = handle(worker, item);
                    results
                        .lock()
                        .expect("no worker panics while it holds the lock")
                        .push((index, result));
                }
            });
        }
    });
    let mut results = results.into_inner().expect("all workers finished");
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

pub(crate) fn cargo() -> Command {
    let mut command =
        Command::new(std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo")));
    // `cargo xtask` describes the xtask package in these. Build scripts such as
    // that of ring watch them, and would compile everything again each time.
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if text.starts_with("CARGO_PKG_") || text.starts_with("CARGO_MANIFEST_") {
            command.env_remove(&name);
        }
    }
    command
}

fn binary_name(name: &str) -> OsString {
    let mut binary = OsString::from(name);
    binary.push(std::env::consts::EXE_SUFFIX);
    binary
}

fn on_path(tool: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let extensions = executable_extensions();
    std::env::split_paths(&path).any(|directory| {
        extensions
            .iter()
            .any(|extension| directory.join(format!("{tool}{extension}")).is_file())
    })
}

fn executable_extensions() -> Vec<String> {
    if cfg!(windows) {
        std::env::var_os("PATHEXT").map_or_else(
            || vec![".exe".to_string(), ".cmd".to_string(), ".bat".to_string()],
            |value| {
                value
                    .to_string_lossy()
                    .split(';')
                    .map(str::to_ascii_lowercase)
                    .collect()
            },
        )
    } else {
        vec![String::new()]
    }
}
