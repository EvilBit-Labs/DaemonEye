# Testing

Every code change needs tests. Tests run with [cargo-nextest](https://nexte.st/); the toolchain and test tools are pinned in `mise.toml`, so run them through `just` or `mise exec --`.

## What CI runs

```bash
mise exec -- cargo nextest run --profile ci --all-features
```

A local `cargo test --workspace` is not equivalent: it covers one OS and default features only, so it misses feature-gated and platform `cfg` code. See [GOTCHAS.md §1.1](https://github.com/EvilBit-Labs/DaemonEye/blob/main/GOTCHAS.md#11-local-cargo-test-does-not-match-ci).

The [CI workflow](https://github.com/EvilBit-Labs/DaemonEye/blob/main/.github/workflows/ci.yml) runs on pull requests and pushes to `main`:

| Job                   | Runner                                     | What it does                               |
| --------------------- | ------------------------------------------ | ------------------------------------------ |
| `quality`             | `ubuntu-latest`                            | `just lint-rust` (format check and clippy) |
| `test`                | `ubuntu-latest`                            | the command above                          |
| `test-cross-platform` | `macos-15`, `windows-2022`, `ubuntu-22.04` | the command above, then a release build    |
| `coverage`            | `ubuntu-latest`                            | `cargo llvm-cov`, uploaded to Codecov      |

CI has no ARM64, beta or MSRV job.

## Local commands

| Command                 | What it runs                                   |
| ----------------------- | ---------------------------------------------- |
| `just test`             | all workspace tests, default features          |
| `just test-ci`          | the `ci` profile, default features             |
| `just test-fast`        | library and binary unit tests only             |
| `just test-all`         | only the tests marked `#[ignore]`              |
| `just test-security`    | `collector-core`'s `security_critical_test`    |
| `just test-performance` | `collector-core`'s `performance_critical_test` |

To run part of the suite:

```bash
mise exec -- cargo nextest run -p daemoneye-lib --test detection_planner
mise exec -- cargo test --workspace --doc   # nextest does not run doctests
RUST_BACKTRACE=1 mise exec -- cargo test -p daemoneye-lib -- --nocapture
```

Set `NO_COLOR=1 TERM=dumb` when output must be stable.

## Nextest profiles

Profiles are in [`.config/nextest.toml`](https://github.com/EvilBit-Labs/DaemonEye/blob/main/.config/nextest.toml).

| Profile    | Fail fast | Retries | Slow-test limit                 | Used by          |
| ---------- | --------- | ------- | ------------------------------- | ---------------- |
| `default`  | yes       | 0       | killed after 2 periods of 60 s  | local runs       |
| `ci`       | no        | 2       | killed after 3 periods of 120 s | CI test jobs     |
| `coverage` | no        | 0       | killed after 2 periods of 180 s | `just coverage*` |

The `ci` retries can hide a flaky test, so check the log for retried tests.

## Where tests live

Tests are per crate. There is no workspace-level `tests/` or `benches/` directory.

- **Unit tests** sit next to the code, in `#[cfg(test)]` modules or a `tests.rs` submodule.
- **Integration tests** are in each crate's `tests/` directory. They use real redb files in temporary directories and, for alert sinks, local test servers.
- **CLI tests** are `tests/cli.rs` in `procmond`, `daemoneye-agent` and `daemoneye-cli`.

### Lint allowance in test modules

The workspace denies `unwrap_used` and `panic`, and `clippy -- -D warnings` also fails on `expect_used`. Test modules opt out with this header:

```rust,ignore
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
```

Keep it on new test modules and do not remove it from existing ones. See [GOTCHAS.md §1.2](https://github.com/EvilBit-Labs/DaemonEye/blob/main/GOTCHAS.md#12-clippyexpect_used-is-denied-in-production-code).

## Snapshot tests

[insta](https://insta.rs/) snapshots cover CLI output and other rendered text, with the recorded files in `tests/snapshots/` directories. After an intended output change, review the new snapshots and commit them:

```bash
mise exec -- cargo insta review
```

## Property tests

[proptest](https://proptest-rs.github.io/proptest/) is used for input handling, including SQL validation, rule planning, IPC messages and process data. Commit the `.proptest-regressions` files it writes; they replay past failures.

## Fuzzing

Status: Planned (#61)

The repository has no fuzz targets.

## End-to-end tests

Status: Planned (#63)

No test runs the three installed binaries together as a full system.

## Benchmarks

Benchmarks use [criterion](https://github.com/criterion-rs/criterion.rs) and live in the `benches/` directories of `procmond`, `daemoneye-lib`, `daemoneye-eventbus` and `collector-core`.

```bash
just bench           # every benchmark
just bench-procmond  # one crate
just bench-detection # one suite; `just --list` shows the others
```

To compare a change against a saved baseline, name one benchmark:

```bash
mise exec -- cargo bench -p daemoneye-lib --bench database_operations -- --save-baseline before
mise exec -- cargo bench -p daemoneye-lib --bench database_operations -- --baseline before
```

`just measure-detection-memory` (Unix) runs the full-retention memory measurement, which is a set of ignored tests, not a criterion benchmark.

Benchmarks do not run on pull requests, because shared runners are too noisy ([GOTCHAS.md §3.1](https://github.com/EvilBit-Labs/DaemonEye/blob/main/GOTCHAS.md#31-benchmarks-dont-run-on-prs)). The [benchmarks workflow](https://github.com/EvilBit-Labs/DaemonEye/blob/main/.github/workflows/benchmarks.yml) is started by hand. It runs the `procmond` suites and fails on a regression above 20%, and a second job runs `procmond`'s ignored load tests.

## Coverage

Coverage uses [cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov).

```bash
just coverage         # writes lcov.info
just coverage-report  # HTML report, opened in a browser
just coverage-summary # terminal output
```

These recipes use nextest with the `coverage` profile and default features. CI runs `cargo llvm-cov --all-features`.

The targets in [`codecov.yml`](https://github.com/EvilBit-Labs/DaemonEye/blob/main/codecov.yml) are 80% for the project and 70% for changed lines. `just coverage-check`, part of `just ci-check`, enforces only a floor of 9.7% of lines.
