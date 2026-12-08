//! Linux slot storage and process lifetime management.

use std::env;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const MAX_SLOTS: usize = 100;
const ACTIVE: &str = "CARGO_RUN_ACTIVE";
const USAGE: &str = "Usage: cargo-run -- cargo [ARGS...]\n       cargo-run prune --older-than SECONDS\n\nCARGO_RUN_POOL_DIR  Private directory on a local filesystem\nCARGO_RUN_SLOTS     Active slots (1–100, default 24)\nCARGO_RUN_JOBS      Cargo build jobs per slot (default 2)\nCARGO_RUN_WAIT_SECS Maximum queue wait (default 600, 0 tries once)";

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
            if separator == "--"
                && Path::new(cargo)
                    .file_name()
                    .is_some_and(|name| name == "cargo") =>
        {
            launch(cargo, rest)?;
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn launch(cargo: &OsString, args: &[OsString]) -> Result<()> {
    if env::var_os(ACTIVE).is_some() {
        return Err("nested cargo-run would request a second slot; invoke Cargo directly inside the current slot".into());
    }
    for arg in args.iter().take_while(|arg| *arg != "--") {
        let arg = arg.to_string_lossy();
        if arg == "--target-dir"
            || arg.starts_with("--target-dir=")
            || arg == "--config"
            || arg.starts_with("--config=")
        {
            return Err(format!(
                "{arg} can override pool directories; use project Cargo configuration"
            )
            .into());
        }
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
    fs::write(
        slot.path.join("last-project"),
        project.as_os_str().as_encoded_bytes(),
    )?;
    eprintln!(
        "cargo-run: slot {:03}, queued {:.3}s, target {}",
        slot.number,
        start.elapsed().as_secs_f64(),
        target.display()
    );
    let mut command = Command::new(cargo);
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

struct Pool {
    root: PathBuf,
    slots: usize,
}

impl Pool {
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
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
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

    fn path(&self, number: usize) -> PathBuf {
        self.root.join(format!("slot-{number:03}"))
    }

    fn acquire(&self, project: &Path, timeout: Duration) -> Result<Slot> {
        let start = Instant::now();
        let mut candidates: Vec<_> = (1..=self.slots).collect();
        candidates.sort_by_cached_key(|&number| {
            fs::read(self.path(number).join("last-project")).map_or(true, |bytes| {
                bytes != project.as_os_str().as_encoded_bytes()
            })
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

struct Slot {
    number: usize,
    path: PathBuf,
    lease: File,
}

impl Slot {
    fn try_acquire(number: usize, path: PathBuf) -> io::Result<Option<Self>> {
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.join("lease.lock"))?;
        match lease.try_lock() {
            Ok(()) => Ok(Some(Self {
                number,
                path,
                lease,
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    fn inherit_lease(&self) -> io::Result<()> {
        // SAFETY: self owns the valid descriptor through exec. Clearing close-on-exec
        // transfers the open file description and its flock to the Cargo process.
        let result = unsafe { libc::fcntl(self.lease.as_raw_fd(), libc::F_SETFD, 0) };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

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
