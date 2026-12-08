//! Launch Cargo with an exclusive lease on a reusable build slot.

#[cfg(target_os = "linux")]
mod pool;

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

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("cargo-run requires Linux");
    std::process::ExitCode::FAILURE
}
