// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Linux slot storage and process lifetime management.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use crate::slot::Slot;

/// Result used by the runner CLI.
///
/// # Type Parameters
///
/// - `T`: Successful result type.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Maximum count of leases in one pool.
const MAX_SLOTS: usize = 100;
/// Marker inherited by commands already running in a slot.
const ACTIVE: &str = "CARGO_RUN_ACTIVE";
/// Cargo configuration and credential files copied from the user's default Cargo home.
const CARGO_HOME_CONFIG_FILES: [&str; 4] =
    ["config", "config.toml", "credentials", "credentials.toml"];
/// Command usage and environment settings.
const USAGE: &str = "Usage: cargo-run -- cargo [ARGS...]\n       cargo-run exec -- COMMAND [ARGS...]\n       cargo-run prune --older-than SECONDS\n\nCARGO_RUN_POOL_DIR  Private directory on a local filesystem\nCARGO_RUN_SLOTS     Active slots (1–100, default 24)\nCARGO_RUN_JOBS      Cargo build jobs per slot (default 2)\nCARGO_RUN_WAIT_SECS Maximum queue wait (default 600, 0 tries once)";

/// Parses the CLI and runs the selected operation.
pub(crate) fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [help] if help == "--help" || help == "-h" => println!("{USAGE}"),
        [version] if version == "--version" || version == "-V" => {
            println!("cargo-run {}", env!("CARGO_PKG_VERSION"));
        }
        [prune, option, age] if prune == "prune" && option == "--older-than" => {
            let seconds = age.to_str().ok_or("invalid idle age")?.parse()?;
            Pool::open()?.prune(Duration::from_secs(seconds))?;
        }
        [separator, cargo, rest @ ..]
            if separator == "--" && Path::new(cargo).file_name().is_some_and(|name| name == "cargo") =>
        {
            validate_cargo_args(rest)?;
            launch(cargo, rest)?;
        }
        [exec, separator, program, rest @ ..] if exec == "exec" && separator == "--" => {
            launch(program, rest)?;
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

/// Rejects Cargo arguments that could redirect the slot's build directories.
///
/// # Parameters
///
/// - `args`: Arguments to forward to Cargo.
fn validate_cargo_args(args: &[std::ffi::OsString]) -> Result<()> {
    for arg in args.iter().take_while(|arg| *arg != "--") {
        let arg = arg.to_string_lossy();
        if arg == "--target-dir"
            || arg.starts_with("--target-dir=")
            || arg == "--config"
            || arg.starts_with("--config=")
        {
            return Err(format!("{arg} can override pool directories; use project Cargo configuration").into());
        }
    }
    Ok(())
}

/// Replaces the runner process with a command holding an exclusive slot lease.
///
/// # Parameters
///
/// - `program`: Executable to start.
/// - `args`: Arguments forwarded to the program.
fn launch(program: &OsStr, args: &[std::ffi::OsString]) -> Result<()> {
    if env::var_os(ACTIVE).is_some() {
        return Err(
            "nested cargo-run would request a second slot; invoke Cargo directly inside the current slot".into(),
        );
    }
    let jobs = number("CARGO_RUN_JOBS", 2, 1, usize::MAX)?;
    let wait = Duration::from_secs(number("CARGO_RUN_WAIT_SECS", 600, 0, usize::MAX)? as u64);
    let project = env::current_dir()?.canonicalize()?;
    let start = Instant::now();
    let slot = Pool::open()?.acquire(&project, wait)?;
    let home = slot.path.join("cargo-home");
    let target = slot.path.join("target");
    let build = slot.path.join("build");
    for path in [&home, &target, &build] {
        fs::create_dir_all(path)?;
    }
    let global_cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|path| path.join(".cargo")))
        .ok_or("set CARGO_HOME or HOME")?;
    sync_cargo_home_configuration(&global_cargo_home, &home)?;
    fs::write(slot.path.join("last-project"), project.as_os_str().as_encoded_bytes())?;
    eprintln!(
        "cargo-run: slot {:03}, queued {:.3}s, target {}",
        slot.number,
        start.elapsed().as_secs_f64(),
        target.display()
    );
    let mut command = Command::new(program);
    command
        .args(args)
        .env(ACTIVE, "1")
        .env("CARGO_HOME", home)
        .env("CARGO_TARGET_DIR", target)
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env("CARGO_BUILD_BUILD_DIR", build)
        .env("CARGO_BUILD_JOBS", jobs.to_string());
    slot.inherit_lease()?;
    Err(command.exec().into())
}

/// Synchronizes Cargo's global configuration and credentials into an isolated slot.
///
/// # Parameters
///
/// - `source`: The user's default Cargo home.
/// - `destination`: The leased slot's Cargo home.
fn sync_cargo_home_configuration(source: &Path, destination: &Path) -> Result<()> {
    for name in CARGO_HOME_CONFIG_FILES {
        let source_file = source.join(name);
        let destination_file = destination.join(name);
        match fs::copy(&source_file, &destination_file) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::remove_file(&destination_file) {
                    Ok(()) => {}
                    Err(remove_error) if remove_error.kind() == io::ErrorKind::NotFound => {}
                    Err(remove_error) => {
                        return Err(format!(
                            "remove stale Cargo home file {}: {remove_error}",
                            destination_file.display()
                        )
                        .into());
                    }
                }
            }
            Err(error) => {
                return Err(
                    format!("copy Cargo home file {}: {error}", source_file.display()).into(),
                );
            }
        }
    }
    Ok(())
}

/// On-disk pool of independent build slots.
struct Pool {
    /// Private directory shared by clients of this pool.
    root: PathBuf,
    /// Number of slots available for new builds.
    slots: usize,
}

impl Pool {
    /// Resolves and checks ownership of the configured pool.
    fn open() -> Result<Self> {
        let root = env::var_os("CARGO_RUN_POOL_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("XDG_CACHE_HOME")
                    .map(PathBuf::from)
                    .map(|path| path.join("cargo-run"))
            })
            .or_else(|| env::home_dir().map(|path| path.join(".cache/cargo-run")))
            .ok_or("set CARGO_RUN_POOL_DIR or HOME")?;
        if !root.is_absolute() {
            return Err("CARGO_RUN_POOL_DIR must resolve to an absolute directory".into());
        }
        let slots = number("CARGO_RUN_SLOTS", 24, 1, MAX_SLOTS)?;
        DirBuilder::new().recursive(true).mode(0o700).create(&root)?;
        let root = root.canonicalize()?;
        let metadata = fs::metadata(&root)?;
        // SAFETY: geteuid reads the current process identity without touching memory.
        let uid = unsafe { libc::geteuid() };
        if metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            return Err(format!(
                "{} must be owned by the current user and private (mode 0700)",
                root.display()
            )
            .into());
        }
        Ok(Self { root, slots })
    }

    /// Returns the directory for a numbered slot.
    ///
    /// # Parameters
    ///
    /// - `number`: Slot number starting at one.
    fn path(&self, number: usize) -> PathBuf {
        self.root.join(format!("slot-{number:03}"))
    }

    /// Acquires an available slot before the queue deadline.
    ///
    /// # Parameters
    ///
    /// - `project`: Current workspace directory used for cache affinity.
    /// - `timeout`: Maximum time to wait for an available slot.
    fn acquire(&self, project: &Path, timeout: Duration) -> Result<Slot> {
        let start = Instant::now();
        let mut candidates: Vec<_> = (1..=self.slots).collect();
        candidates.sort_by_cached_key(|&number| {
            fs::read(self.path(number).join("last-project"))
                .map_or(true, |bytes| bytes != project.as_os_str().as_encoded_bytes())
        });
        loop {
            for &number in &candidates {
                let path = self.path(number);
                fs::create_dir_all(&path)?;
                if let Some(slot) = Slot::try_acquire(number, path)? {
                    return Ok(slot);
                }
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err(format!(
                    "timed out waiting for one of {} slots in {}",
                    self.slots,
                    self.root.display()
                )
                .into());
            }
            thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }

    /// Removes old build outputs while holding each affected slot.
    ///
    /// # Parameters
    ///
    /// - `age`: Minimum age of build outputs to remove.
    fn prune(&self, age: Duration) -> Result<()> {
        for number in 1..=MAX_SLOTS {
            let path = self.path(number);
            if !path.is_dir() {
                continue;
            }
            let Some(slot) = Slot::try_acquire(number, path)? else {
                continue;
            };
            let last = match fs::metadata(slot.path.join("last-project")) {
                Ok(metadata) => metadata.modified()?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if last.elapsed().unwrap_or_default() < age {
                continue;
            }
            for directory in ["target", "build"] {
                let path = slot.path.join(directory);
                match fs::remove_dir_all(&path) {
                    Ok(()) => println!("removed {}", path.display()),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }
}

/// Reads a bounded unsigned value from the environment.
///
/// # Parameters
///
/// - `key`: Environment variable to inspect.
/// - `default`: Value used when the variable is absent.
/// - `min`: Inclusive lower bound.
/// - `max`: Inclusive upper bound.
fn number(key: &str, default: usize, min: usize, max: usize) -> Result<usize> {
    let value = match env::var(key) {
        Ok(value) => value.parse::<usize>()?,
        Err(env::VarError::NotPresent) => default,
        Err(error) => return Err(error.into()),
    };
    if !(min..=max).contains(&value) {
        return Err(format!("{key} must be between {min} and {max}").into());
    }
    Ok(value)
}
