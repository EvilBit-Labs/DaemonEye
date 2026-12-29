# DaemonEye

Security-focused process monitoring, written in Rust.

## Overview

DaemonEye collects process information on a host, runs detection rules against it, and delivers alerts. It is built for security operators in sensitive, restricted and air-gapped environments: there is no inbound network listener, and alert delivery is outbound only.

This repository is the open-source Community tier. Commercial tiers extend this foundation, are sold separately and are not in this repository.

| Crate                | Kind             | Purpose                                                                   |
| -------------------- | ---------------- | ------------------------------------------------------------------------- |
| `procmond`           | binary + library | Privileged process collector and sole writer of the audit ledger          |
| `daemoneye-agent`    | binary           | Orchestrator: event bus broker, event store, detection and alert delivery |
| `daemoneye-cli`      | binary           | Operator command line (placeholder today)                                 |
| `daemoneye-lib`      | library          | Configuration, models, storage, detection, IPC and cryptography           |
| `collector-core`     | library          | Framework for building collectors                                         |
| `daemoneye-eventbus` | library          | Local pub/sub and RPC between collectors and the agent                    |
| `daemoneye-sinks`    | library          | Network alert sinks (webhook, syslog, email)                              |

Detection rules are a restricted SQL `SELECT`, run by Apache DataFusion over an embedded [redb](https://www.redb.org/) store. See [ADR-0018](docs/adr/0018-detection-rules-are-written-in-restricted-sql.md).

## Status

DaemonEye is pre-1.0 and has no published releases or packages. The pieces exist separately: procmond collects process data, and the agent has an event store, a rule engine and alert delivery. They do not yet work end to end. The agent's collection request to procmond is not answered ([#431](https://github.com/EvilBit-Labs/DaemonEye/issues/431)), and there is no supported way for an operator to add rules or query results: `daemoneye-cli` only prints database statistics. What remains for v1.0 is tracked in [epic #64](https://github.com/EvilBit-Labs/DaemonEye/issues/64).

## Build and run

Linux, macOS and Windows are the target platforms. Build from source.

You need Rust 1.95 or later (2024 edition) and `protoc`. With [mise](https://mise.jdx.dev/) and [just](https://github.com/casey/just) installed, `just setup` installs the pinned toolchain and tools, including `protoc`.

```bash
just setup
just build            # or: cargo build --workspace
just build-release    # or: cargo build --workspace --release
just test             # needs cargo-nextest
```

Each binary lists its flags with `--help`:

```bash
just run-procmond --help          # or: cargo run -p procmond -- --help
just run-daemoneye-agent --help   # or: cargo run -p daemoneye-agent -- --help
just run-daemoneye-cli --help     # or: cargo run -p daemoneye-cli -- --help
```

## Configuration

Settings are applied in this order, later entries overriding earlier ones:

1. Built-in defaults
2. System file: `/etc/daemoneye/config.toml` (`%PROGRAMDATA%\DaemonEye\config.toml` on Windows)
3. User file: `daemoneye/config.toml` in the platform configuration directory (`~/.config` on Linux)
4. Environment variables prefixed `PROCMOND_`, `DAEMONEYE_AGENT_` or `DAEMONEYE_CLI_`, with `__` between nested keys

Command-line flags apply on top, per binary.

## Documentation

- [Introduction](docs/src/introduction.md) and [getting started](docs/src/getting-started.md). The book lives in `docs/src/`; build it with `mise exec -- mdbook build docs`.
- [Architecture decision records](docs/adr/README.md)
- [Vocabulary](CONCEPTS.md)

## Contributing

Read [AGENTS.md](AGENTS.md), [CODING_STANDARDS.md](CODING_STANDARDS.md) and the review policy in [REVIEW.md](REVIEW.md). Commits must be signed; see [commit signing and GPG setup](docs/src/contributing.md#commit-signing-and-gpg-setup).

## Security

Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md).

## License

Apache License 2.0. See LICENSE for full text.
