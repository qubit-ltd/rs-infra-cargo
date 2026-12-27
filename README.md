# rs-infra-cargo

[![Rust CI](https://github.com/qubit-ltd/rs-infra-cargo/actions/workflows/ci.yml/badge.svg)](https://github.com/qubit-ltd/rs-infra-cargo/actions/workflows/ci.yml)
[简体中文](README.zh_CN.md)

Run Cargo builds from multiple workspaces on one Linux host. Each active build holds an exclusive slot with its own Cargo home, target directory, and intermediate build directory. Slots retain downloaded dependencies and build artifacts for the next run.

## Install

Requires Linux, Rust 1.94 or later, and a private pool on a local filesystem.

```sh
cargo install --locked --git https://github.com/qubit-ltd/rs-infra-cargo qubit-infra-cargo
cargo-run -- cargo build --locked
```

Use the same pool settings in shells and CI jobs that should share a concurrency limit. For example, on a host with 56 CPUs, start with 24 builds and two Cargo jobs per build, then adjust based on throughput and memory usage.

```sh
export CARGO_RUN_SLOTS=24
export CARGO_RUN_JOBS=2
export CARGO_RUN_WAIT_SECS=600
cargo-run -- cargo +stable test --locked
```

| Variable | Behavior |
| --- | --- |
| `CARGO_RUN_POOL_DIR` | Absolute pool directory, private to the current user. By default, the runner appends `.cargo-run` to `build.target-dir` from the global Cargo config. For example, `/data/cargo-target` gives `/data/cargo-target.cargo-run`. Without a global target setting, it uses `$XDG_CACHE_HOME/cargo-run` or `$HOME/.cache/cargo-run`. |
| `CARGO_RUN_SLOTS` | Number of active slots, from 1 to 100. Defaults to 24. |
| `CARGO_RUN_JOBS` | Default Cargo compiler jobs per build. Defaults to 2. A Cargo command line `-j` override still takes precedence. |
| `CARGO_RUN_WAIT_SECS` | Maximum slot wait. Defaults to 600. Set 0 to try once. |

Set the same slot limit for all clients of a pool. Apply a new limit to those clients together. Independent pools have independent limits. Each slot can run one wrapped Cargo command at a time. Parallel matrix jobs should each wrap their own command. The runner reports the slot, wait time, and target directory on stderr and preserves Cargo's exit status. It uses a local file lock that survives replacement of the runner process by Cargo.

Use `cargo-run exec -- COMMAND [ARGS...]` to hold one slot across a tool that runs several Cargo commands, such as coverage collection. Descendants inherit the same directories and lease. A tool started this way can invoke Cargo directly.

## Cache and artifact management

A slot has its own Cargo home, target directory, and intermediate build directory. Before each command, the runner copies the global Cargo home configuration and credentials (`config`, `config.toml`, `credentials`, and `credentials.toml`) into the slot. It refreshes these files on every run, so updates and removals in the global Cargo home take effect when a slot is reused. Keep the Cargo or Rustup executable on `PATH`. Registry caches remain isolated per slot. The pool directory must remain private because slot Cargo homes contain copies of your registry credentials. CLI `--target-dir` and `--config` are rejected because they could override directory isolation.

When the caller sets `CARGO_TARGET_DIR` or `CARGO_BUILD_TARGET_DIR`, the runner puts the slot’s build outputs under `cargo-run/slot-NNN` inside that directory. The caller owns cleanup of these outputs. Slot leases and Cargo homes stay in the global pool.

A free slot can be reused as soon as its lease ends. Treat its target directory as a cache. Publish or copy artifacts before allowing another build to reuse that slot, for example through a build or test step that writes to a caller-owned output directory while the lease is held.

To remove intermediates and final build artifacts from idle slots last started more than seven days ago:

```sh
cargo-run prune --older-than 604800
```

Pruning takes the same lease as a build and preserves the dependency cache. Downloads and registry updates can still run independently in each cold slot. Keep Cargo's normal cache cleanup enabled. Size the pool for available disk, CPU and memory. The pool coordinates commands that use `cargo-run`. Direct Cargo commands continue to use their normal directories.

## Testing

```sh
cargo test --locked
```

The integration tests launch 100 controlled Cargo substitutes to exercise simultaneous leases, then check timeout, reuse, pruning and exit status.

## License

Apache License 2.0. See [LICENSE](LICENSE).

## Contributing

Open an issue or submit a pull request in this repository.

## Author

[Qubit](https://github.com/qubit-ltd)
