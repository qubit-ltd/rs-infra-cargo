// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use std::time::Instant;

const RUNNER: &str = env!("CARGO_BIN_EXE_cargo-run");

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "cargo-run-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("other-workspace")).unwrap();
        let cargo = root.join("cargo");
        fs::write(
            &cargo,
            r#"#!/bin/sh
set -eu
[ "$CARGO_BUILD_JOBS" = 3 ]
printf '%s\n%s\n%s\n' "$CARGO_HOME" "$CARGO_TARGET_DIR" "$CARGO_BUILD_BUILD_DIR" > "$1.tmp"
mv "$1.tmp" "$1"
for name in config config.toml credentials credentials.toml; do
    if [ -f "$CARGO_HOME/$name" ]; then
        cp "$CARGO_HOME/$name" "$1.$name"
    fi
done
if [ "$2" != "-" ]; then
    until [ -f "$2" ]; do sleep 0.1; done
fi
exit "${3:-0}"
"#,
        )
        .unwrap();
        fs::set_permissions(cargo, fs::Permissions::from_mode(0o700)).unwrap();
        Self(root)
    }

    fn command(&self, slots: usize) -> Command {
        let mut command = Command::new(RUNNER);
        command
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env_remove("CARGO_HOME")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env("CARGO_RUN_POOL_DIR", self.0.join("pool"))
            .env("CARGO_RUN_SLOTS", slots.to_string())
            .env("CARGO_RUN_JOBS", "3")
            .env("CARGO_RUN_WAIT_SECS", "0")
            .env_remove("CARGO_RUN_ACTIVE");
        command
    }

    fn build(&self, slots: usize) -> Command {
        let mut command = self.command(slots);
        command.arg("--").arg(self.0.join("cargo"));
        command
    }

    fn wait_for(&self, count: usize, children: &mut [Child]) {
        let start = Instant::now();
        loop {
            if (0..count).all(|index| self.0.join(format!("ready-{index}")).is_file()) {
                return;
            }
            for child in children.iter_mut() {
                assert!(child.try_wait().unwrap().is_none(), "Cargo exited before release");
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "Cargo did not reach the ready gate"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn spawn(&self, index: usize, slots: usize) -> Child {
        let mut command = self.build(slots);
        if index % 2 == 1 {
            command.current_dir(self.0.join("other-workspace"));
        }
        command
            .arg(self.0.join(format!("ready-{index}")))
            .arg(self.0.join("release"))
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.0.join("pool").exists() {
            // Release any process still waiting when an assertion fails.
            let _ = fs::write(self.0.join("release"), "");
        }
    }
}

#[test]
fn test_one_hundred_concurrent_cargos_have_distinct_caches_and_build_directories() {
    let fixture = Fixture::new();
    let mut children: Vec<_> = (0..100).map(|index| fixture.spawn(index, 100)).collect();
    fixture.wait_for(100, &mut children);
    let mut directories = std::collections::BTreeSet::new();
    for index in 0..100 {
        let data = fs::read_to_string(fixture.0.join(format!("ready-{index}"))).unwrap();
        assert_eq!(data.lines().count(), 3);
        for line in data.lines() {
            assert!(Path::new(line).is_dir());
            assert!(directories.insert(line.to_string()), "reused {line}");
        }
    }
    let blocked = fixture.build(100).args(["overflow", "-"]).output().unwrap();
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("timed out"));
    fs::write(fixture.0.join("release"), "").unwrap();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    fs::remove_dir_all(&fixture.0).unwrap();
}

#[test]
fn test_prune_skips_a_live_lease_and_reuses_the_slot_after_exit() {
    let fixture = Fixture::new();
    let mut children = [fixture.spawn(0, 1)];
    fixture.wait_for(1, &mut children);
    let slot = fixture.0.join("pool/slot-001");
    let prune = || {
        fixture
            .command(1)
            .args(["prune", "--older-than", "0"])
            .output()
            .unwrap()
    };
    assert!(prune().status.success());
    assert!(slot.join("target").is_dir());
    fs::write(fixture.0.join("release"), "").unwrap();
    assert!(children[0].wait().unwrap().success());
    assert!(prune().status.success());
    assert!(!slot.join("target").exists());
    assert!(!slot.join("build").exists());
    assert!(slot.join("cargo-home").is_dir());
    assert_eq!(
        fixture
            .build(1)
            .args(["second", "-", "42"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(42)
    );
    assert_eq!(
        fs::read(fixture.0.join("ready-0")).unwrap(),
        fs::read(fixture.0.join("second")).unwrap()
    );
    fs::remove_dir_all(&fixture.0).unwrap();
}

#[test]
fn test_exec_keeps_directories_shared_across_commands_in_one_slot() {
    let fixture = Fixture::new();
    let result = fixture
        .command(1)
        .args(["exec", "--", "/bin/sh", "-c"])
        .arg(r#""$1" first - && "$1" second -"#)
        .arg("fixture")
        .arg(fixture.0.join("cargo"))
        .output()
        .expect("execute delegated tool");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(
        fs::read(fixture.0.join("first")).expect("first command directories"),
        fs::read(fixture.0.join("second")).expect("second command directories"),
    );
    fs::remove_dir_all(&fixture.0).expect("clean fixture");
}

#[test]
fn test_launch_syncs_global_cargo_configuration_and_credentials() {
    let fixture = Fixture::new();
    let global_cargo_home = fixture.0.join("global-cargo-home");
    fs::create_dir(&global_cargo_home).expect("create global Cargo home");
    for (name, contents) in [
        ("config", "[net]\noffline = true\n"),
        (
            "config.toml",
            "[registries.qubit]\nindex = 'sparse+https://example.test/'\n",
        ),
        ("credentials", "[registry]\ntoken = 'legacy-token'\n"),
        ("credentials.toml", "[registries.qubit]\ntoken = 'test-token'\n"),
    ] {
        fs::write(global_cargo_home.join(name), contents).expect("write global Cargo file");
    }

    let result = fixture
        .command(1)
        .env("HOME", &fixture.0)
        .env("CARGO_HOME", &global_cargo_home)
        .args(["--"])
        .arg(fixture.0.join("cargo"))
        .arg(fixture.0.join("first"))
        .arg("-")
        .output()
        .expect("launch Cargo with global configuration");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let slot_cargo_home = PathBuf::from(
        fs::read_to_string(fixture.0.join("first"))
            .expect("Cargo home marker")
            .lines()
            .next()
            .expect("Cargo home path"),
    );
    for name in ["config", "config.toml", "credentials", "credentials.toml"] {
        assert_eq!(
            fs::read(slot_cargo_home.join(name)).expect("synced Cargo file"),
            fs::read(global_cargo_home.join(name)).expect("global Cargo file"),
            "{name} should be copied to the isolated Cargo home",
        );
    }

    fs::write(global_cargo_home.join("config.toml"), "[net]\nretry = 2\n").expect("update global Cargo config");
    let result = fixture
        .command(1)
        .env("HOME", &fixture.0)
        .env("CARGO_HOME", &global_cargo_home)
        .args(["--"])
        .arg(fixture.0.join("cargo"))
        .arg(fixture.0.join("second"))
        .arg("-")
        .output()
        .expect("launch Cargo after configuration update");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(
        fs::read(slot_cargo_home.join("config.toml")).expect("updated slot Cargo config"),
        fs::read(global_cargo_home.join("config.toml")).expect("updated global Cargo config"),
    );
    fs::remove_file(global_cargo_home.join("credentials")).expect("remove global legacy credentials");
    let result = fixture
        .command(1)
        .env("CARGO_HOME", &global_cargo_home)
        .args(["--"])
        .arg(fixture.0.join("cargo"))
        .arg(fixture.0.join("third"))
        .arg("-")
        .output()
        .expect("launch Cargo after credential removal");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert!(
        !slot_cargo_home.join("credentials").exists(),
        "removed credentials must not remain in a reused slot"
    );
    fs::remove_dir_all(&fixture.0).expect("clean fixture");
}

#[test]
fn test_cli_rejects_invalid_slot_requests_before_launching_cargo() {
    let fixture = Fixture::new();
    for (args, variable, value, diagnostic) in [
        (
            vec!["--", "cargo", "build", "--target-dir", "/tmp"],
            "CARGO_RUN_JOBS",
            "3",
            "can override",
        ),
        (
            vec!["--", "cargo", "build", "--config=build.target-dir='foo'"],
            "CARGO_RUN_JOBS",
            "3",
            "can override",
        ),
        (
            vec!["--", "cargo", "build"],
            "CARGO_RUN_SLOTS",
            "101",
            "must be between",
        ),
        (vec!["--", "cargo", "build"], "CARGO_RUN_JOBS", "0", "must be between"),
        (
            vec!["--", "cargo", "build"],
            "CARGO_RUN_JOBS",
            "not-a-number",
            "invalid digit",
        ),
        (
            vec!["--", "cargo", "build"],
            "CARGO_RUN_ACTIVE",
            "1",
            "nested cargo-run",
        ),
        (
            vec!["--", "cargo", "build"],
            "CARGO_RUN_POOL_DIR",
            "relative",
            "absolute directory",
        ),
        (
            vec!["prune", "--older-than", "oops"],
            "CARGO_RUN_JOBS",
            "3",
            "invalid digit",
        ),
        (vec!["unknown"], "CARGO_RUN_JOBS", "3", "Usage:"),
    ] {
        let result = fixture
            .command(1)
            .env(variable, value)
            .args(args)
            .output()
            .expect("runner output");
        assert!(!result.status.success());
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains(diagnostic), "{stderr}");
    }
    for argument in ["--help", "--version"] {
        assert!(
            fixture
                .command(1)
                .arg(argument)
                .output()
                .expect("runner output")
                .status
                .success()
        );
    }

    let public = fixture.0.join("not-private");
    fs::create_dir(&public).expect("create pool");
    fs::set_permissions(&public, fs::Permissions::from_mode(0o755)).expect("make pool public");
    let result = fixture
        .command(1)
        .env("CARGO_RUN_POOL_DIR", public)
        .args(["--", "cargo", "build"])
        .output()
        .expect("runner output");
    assert!(String::from_utf8_lossy(&result.stderr).contains("mode 0700"));
    fs::remove_dir_all(&fixture.0).expect("clean fixture");
}

#[test]
fn test_failed_exec_releases_a_lease_after_waiting_for_a_slot() {
    let fixture = Fixture::new();
    let mut children = [fixture.spawn(0, 1)];
    fixture.wait_for(1, &mut children);
    let waiting = fixture
        .command(1)
        .env("CARGO_RUN_WAIT_SECS", "3")
        .args(["exec", "--"])
        .arg(fixture.0.join("missing"))
        .stderr(Stdio::piped())
        .spawn()
        .expect("start queued command");
    thread::sleep(Duration::from_millis(120));
    fs::write(fixture.0.join("release"), "").expect("release original command");
    assert!(children[0].wait().expect("original command").success());
    let failed = waiting.wait_with_output().expect("queued command");
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("No such file"));
    assert!(
        fixture
            .build(1)
            .args(["reused", "-"])
            .output()
            .expect("reused slot")
            .status
            .success()
    );
    fs::remove_dir_all(&fixture.0).expect("clean fixture");
}

#[test]
fn test_prune_retains_recent_builds() {
    let fixture = Fixture::new();
    assert!(
        fixture
            .build(1)
            .args(["ready", "-"])
            .output()
            .expect("build")
            .status
            .success()
    );
    assert!(
        fixture
            .command(1)
            .args(["prune", "--older-than", "600"])
            .output()
            .expect("prune")
            .status
            .success()
    );
    assert!(fixture.0.join("pool/slot-001/target").is_dir());
    fs::remove_dir_all(&fixture.0).expect("clean fixture");
}

#[test]
fn test_pool_directory_defaults_to_xdg_cache_before_home() {
    let fixture = Fixture::new();
    let cache = fixture.0.join("xdg");
    let account = fixture.0.join("account");
    for (xdg, expected) in [
        (Some(cache.as_path()), cache.join("cargo-run")),
        (None, account.join(".cache/cargo-run")),
    ] {
        let mut command = fixture.command(1);
        command.env_remove("CARGO_RUN_POOL_DIR").env("HOME", &account);
        if let Some(path) = xdg {
            command.env("XDG_CACHE_HOME", path);
        } else {
            command.env_remove("XDG_CACHE_HOME");
        }
        let result = command
            .args(["prune", "--older-than", "0"])
            .output()
            .expect("prune default pool");
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert!(expected.is_dir());
    }
    fs::remove_dir_all(&fixture.0).expect("clean fixture");
}

#[test]
fn test_pool_follows_global_target_directory() {
    let fixture = Fixture::new();
    let cargo_home = fixture.0.join("global-cargo");
    fs::create_dir(&cargo_home).unwrap();
    fs::write(
        cargo_home.join("config.toml"),
        "[build]\ntarget-dir = 'shared-target'\n",
    )
    .unwrap();
    fs::create_dir(fixture.0.join(".cargo")).unwrap();
    fs::write(
        fixture.0.join(".cargo/config.toml"),
        "[build]\ntarget-dir = 'project-target'\n",
    )
    .unwrap();

    let result = fixture
        .build(1)
        .env_remove("CARGO_RUN_POOL_DIR")
        .env("CARGO_HOME", &cargo_home)
        .env("XDG_CACHE_HOME", fixture.0.join("xdg"))
        .args(["ready", "-"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let pool = fixture.0.join("shared-target.cargo-run");
    let output = fs::read_to_string(fixture.0.join("ready")).unwrap();
    assert_eq!(
        output.lines().nth(1).map(Path::new),
        Some(pool.join("slot-001/target").as_path()),
    );
    assert!(!fixture.0.join("shared-target").exists());
    assert!(!fixture.0.join("xdg/cargo-run").exists());

    let result = fixture
        .command(1)
        .current_dir(fixture.0.join("other-workspace"))
        .env_remove("CARGO_RUN_POOL_DIR")
        .env("CARGO_HOME", &cargo_home)
        .args(["prune", "--older-than", "0"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert!(!pool.join("slot-001/target").exists());
    assert!(pool.join("slot-001/cargo-home").is_dir());
    fs::remove_dir_all(&fixture.0).unwrap();
}

#[test]
fn test_caller_target_contains_build_outputs_without_creating_another_pool() {
    let fixture = Fixture::new();
    let cargo_home = fixture.0.join(".cargo");
    let temporary_target = fixture.0.join("ci-run");
    fs::create_dir(&cargo_home).unwrap();
    fs::create_dir(&temporary_target).unwrap();
    fs::write(cargo_home.join("config.toml"), "build.target-dir = 'shared-target'\n").unwrap();
    let result = fixture
        .build(1)
        .env_remove("CARGO_RUN_POOL_DIR")
        .env("CARGO_TARGET_DIR", &temporary_target)
        .args(["ready", "-", "42"])
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(42),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pool_slot = fixture.0.join("shared-target.cargo-run/slot-001");
    let outputs = fs::read_to_string(fixture.0.join("ready")).unwrap();
    let mut outputs = outputs.lines().map(Path::new);
    assert_eq!(outputs.next(), Some(pool_slot.join("cargo-home").as_path()));
    for output in outputs {
        assert!(output.starts_with(&temporary_target), "{}", output.display());
        assert!(output.is_dir(), "{}", output.display());
    }
    assert!(!fixture.0.join("ci-run.cargo-run").exists());
    assert!(!pool_slot.join("target").exists());
    assert!(!pool_slot.join("build").exists());

    fs::remove_dir_all(&temporary_target).unwrap();
    assert!(pool_slot.join("cargo-home").is_dir());
    fs::remove_dir_all(&fixture.0).unwrap();
}
