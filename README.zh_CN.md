# rs-infra-cargo

[![Rust CI](https://github.com/qubit-ltd/rs-infra-cargo/actions/workflows/ci.yml/badge.svg)](https://github.com/qubit-ltd/rs-infra-cargo/actions/workflows/ci.yml)
[English](README.md)

在一台 Linux 主机上并发构建多个 Cargo 工作区。每个正在构建的命令独占一个槽位，槽位有自己的 Cargo home、产物目录和中间文件目录。槽位保留已下载的依赖和构建产物，供下一次运行使用。

## 安装

需要 Linux、Rust 1.94 或更高版本，以及本地文件系统上的私有槽位目录。

```sh
cargo install --locked --git https://github.com/qubit-ltd/rs-infra-cargo qubit-infra-cargo
cargo-run -- cargo build --locked
```

需要共用并发上限的 shell 和 CI 任务使用相同的配置。例如，在有 56 个 CPU 的主机上，可以先用 24 个构建槽，每个构建允许 Cargo 使用两个编译任务，再按吞吐和内存使用量调整。

```sh
export CARGO_RUN_SLOTS=24
export CARGO_RUN_JOBS=2
export CARGO_RUN_WAIT_SECS=600
cargo-run -- cargo +stable test --locked
```

| 环境变量 | 行为 |
| --- | --- |
| `CARGO_RUN_POOL_DIR` | 当前用户的私有绝对目录。默认在全局目标目录名后加 `.cargo-run` 后缀，目标目录从全局 Cargo 配置中的 `build.target-dir` 读取。例如，`/data/cargo-target` 对应 `/data/cargo-target.cargo-run`。未找到全局目标目录设置时，使用 `$XDG_CACHE_HOME/cargo-run` 或 `$HOME/.cache/cargo-run`。 |
| `CARGO_RUN_SLOTS` | 活动槽位数，范围为 1 到 100，默认 24。 |
| `CARGO_RUN_JOBS` | 每个构建默认的 Cargo 编译任务数，默认 2。Cargo 命令行的 `-j` 优先。 |
| `CARGO_RUN_WAIT_SECS` | 最长槽位等待时间，默认 600 秒。设为 0 时只尝试一次。 |

同一池的所有调用方使用相同的槽位数，调整上限时一起更新配置。独立的池各自计数。每个槽位一次运行一条经包装的 Cargo 命令，并行矩阵的每个任务分别包装自己的命令。工具在标准错误输出槽位编号、等待时间和产物目录，并保留 Cargo 的退出状态。本地文件锁在 Cargo 替换启动进程后继续生效。

用 `cargo-run exec -- COMMAND [ARGS...]` 为覆盖率采集等包含多条 Cargo 命令的工具保留同一个槽位。子进程继承槽位的目录和锁，可以直接调用 Cargo。

## 缓存和产物管理

每个槽位有独立的 Cargo home、产物目录和中间文件目录。每次运行命令前，工具都会把全局 Cargo home 中的配置和凭据文件（`config`、`config.toml`、`credentials`、`credentials.toml`）复制到槽位；槽位复用时也会刷新这些文件，因此全局配置的新增、修改和删除都会生效。Cargo 或 Rustup 可执行文件仍从 `PATH` 查找，registry 缓存仍按槽位隔离。槽位目录包含 registry 凭据副本，必须保持私有。命令行的 `--target-dir` 和 `--config` 可以覆盖隔离目录，因此会被拒绝。

调用方设置 `CARGO_TARGET_DIR` 或 `CARGO_BUILD_TARGET_DIR` 时，构建产物写入该目录内的 `cargo-run/slot-NNN`，由调用方负责清理。槽位锁和 Cargo home 仍保存在全局池。

槽位释放后即可复用，产物目录属于缓存。应在槽位仍被占用时交付产物，例如让构建或测试步骤把需要保留的文件写到调用方管理的目录。

下面的命令清理当前空闲、且上次开始构建已超过七天的槽位的产物和中间文件：

```sh
cargo-run prune --older-than 604800
```

清理使用同一把槽位锁，并保留依赖缓存。冷槽位仍可能分别下载依赖或更新 registry。可以保留 Cargo 自带的缓存清理，再根据磁盘、CPU 和内存容量设置槽位数。池只协调经过 `cargo-run` 的命令，直接运行 Cargo 仍使用原有目录。

## 测试

```sh
cargo test --locked
```

集成测试启动 100 个受控进程模拟 Cargo 并发占用槽位，并检查等待超时、复用、清理和退出状态。

## 许可证

Apache License 2.0。参见 [LICENSE](LICENSE)。

## 贡献

欢迎在本仓库提交 issue 或 pull request。

## 作者

[Qubit](https://github.com/qubit-ltd)
