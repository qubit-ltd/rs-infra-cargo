#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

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
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "Cargo exited before release"
                );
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
