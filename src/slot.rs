// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Exclusive Linux file leases for build slots.

use std::fs::File;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

/// One exclusive lease on a build slot.
pub(crate) struct Slot {
    /// User-visible slot number.
    pub(crate) number: usize,
    /// Root of the leased directories.
    pub(crate) path: PathBuf,
    /// File descriptor holding the exclusive slot lock.
    lease: File,
}

impl Slot {
    /// Opens and tries to lock the slot without blocking.
    ///
    /// # Parameters
    ///
    /// - `number`: Slot number starting at one.
    /// - `path`: Root directory for the requested slot.
    pub(crate) fn try_acquire(number: usize, path: PathBuf) -> io::Result<Option<Self>> {
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.join("lease.lock"))?;
        match lease.try_lock() {
            Ok(()) => Ok(Some(Self { number, path, lease })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Keeps the lease open when replacing the runner with its command.
    pub(crate) fn inherit_lease(&self) -> io::Result<()> {
        // SAFETY: self owns the valid descriptor through exec. Clearing
        // close-on-exec transfers the open file description and its flock to
        // the Cargo process.
        let result = unsafe { libc::fcntl(self.lease.as_raw_fd(), libc::F_SETFD, 0) };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
