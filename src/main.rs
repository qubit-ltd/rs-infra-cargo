// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Launch Cargo with an exclusive lease on a reusable build slot.

#[cfg(target_os = "linux")]
mod pool;
#[cfg(target_os = "linux")]
mod slot;

/// Prints CLI errors and preserves successful command completion.
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    match pool::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cargo-run: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Reports that this operating system does not provide the required lease
/// support.
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("cargo-run requires Linux");
    std::process::ExitCode::FAILURE
}
