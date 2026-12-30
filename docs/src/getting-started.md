# Getting Started

DaemonEye is pre-1.0 and has no published release or package. You build it from source and run it in the foreground. This page describes what the binaries do today, which is less than the design. The remaining v1.0 work is tracked in [epic #64](https://github.com/EvilBit-Labs/DaemonEye/issues/64).

## Prerequisites

- Linux, macOS or Windows
- Rust 1.95 or later (2024 edition)
- `protoc`, the Protocol Buffers compiler
- [mise](https://mise.jdx.dev/) and [just](https://github.com/casey/just), which the `just` recipes use to run the tool versions pinned in `mise.toml`

## Build from source

Status: Implemented

```bash
git clone https://github.com/EvilBit-Labs/DaemonEye.git
cd DaemonEye
just setup            # mise install: toolchain, protoc, cargo-nextest and other tools
just build            # debug binaries in target/debug/
just test             # cargo nextest run --workspace
```

`just build-release` writes optimized binaries to `target/release/`.

## Run the binaries

Status: Implemented

Each binary lists its flags with `--help`:

```bash
just run-procmond --help
just run-daemoneye-agent --help
just run-daemoneye-cli --help
```

Logging is controlled by the `RUST_LOG` environment variable. Without it only errors are printed. The `--log-level` flag on `procmond` and `daemoneye-agent` does not change the log filter.

The agent refuses to run as root or elevated; `procmond` needs root to see every process. The commands below are for Linux and macOS, where the default paths are under `/var/lib/daemoneye`. A root watchdog that creates these directories and launches both daemons is planned ([#193](https://github.com/EvilBit-Labs/DaemonEye/issues/193)). Until it exists, create the directories by hand. The agent's account here is your own login; on a real host use a dedicated non-root account.

```bash
sudo install -d -o root -m 755 /var/lib/daemoneye
sudo install -d -o "$(id -un)" -m 700 /var/lib/daemoneye/agent
sudo install -d -o root -m 700 /var/lib/daemoneye/collectors
```

The agent takes its database path only from `--database` and ignores `database.path` in the configuration ([#428](https://github.com/EvilBit-Labs/DaemonEye/issues/428)).

### daemoneye-agent

Run it without `sudo`:

```bash
RUST_LOG=info ./target/debug/daemoneye-agent
```

The agent opens its event store, starts the event bus broker and the CLI IPC socket (`/var/lib/daemoneye/agent/agent-cli.sock`), loads any rules already in the store, starts alert delivery and prints `daemoneye-agent started successfully`. Then it asks `procmond` for processes every 30 seconds until you press Ctrl+C. It does not start `procmond` itself. Its event bus broker accepts local connections without authentication ([#432](https://github.com/EvilBit-Labs/DaemonEye/issues/432)).

### procmond

In a second terminal, point `procmond` at the agent's broker socket:

```bash
sudo env RUST_LOG=info \
  DAEMONEYE_BROKER_SOCKET=/var/lib/daemoneye/agent/daemoneye-eventbus.sock \
  ./target/debug/procmond
```

`procmond` opens the [audit ledger](./security.md) and records a registration, but sends nothing to the agent: that request is not wired yet ([#436](https://github.com/EvilBit-Labs/DaemonEye/issues/436)). It then waits up to 60 seconds for the agent's begin-monitoring message, which does not reach it for the same reason, and starts collecting. Pass `--standalone` to skip the wait.

The agent on Unix admits no collector until the watchdog's admission step exists ([#193](https://github.com/EvilBit-Labs/DaemonEye/issues/193)), so it runs without live data from `procmond`. It also cannot yet collect from it: `procmond` does not serve the collection request the agent sends ([#431](https://github.com/EvilBit-Labs/DaemonEye/issues/431)), so expect warnings from the agent and no process records in its store.

Without `DAEMONEYE_BROKER_SOCKET`, `procmond` runs on its own with no audit ledger.

Other `procmond` flags: `--interval` (5 to 3600 seconds, default 30), `--max-processes`, `--enhanced-metadata`, `--compute-hashes` and `--standalone` (when connected to the broker, start without waiting for the agent).

### daemoneye-cli

Run it as the agent's account, not with `sudo`; on Unix it refuses root. It reads the agent's store, `/var/lib/daemoneye/agent/processes.db`, by default. It creates no store and reports a missing one. The running agent holds the store's lock, so stop the agent first.

```bash
./target/debug/daemoneye-cli --format human
```

The CLI is a placeholder. It opens a database file directly, prints record counts that are not implemented yet and so always read zero, then prints a health status line. It has no subcommands and does not talk to the agent. The other format is `json`. Moving the CLI to IPC is [#91](https://github.com/EvilBit-Labs/DaemonEye/issues/91) ([ADR-0017](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0017-the-cli-reaches-the-agent-over-ipc.md)).

## Configuration

Status: Implemented

Settings are applied in this order, later entries overriding earlier ones:

1. Built-in defaults
2. System file: `/etc/daemoneye/config.toml`, or `%PROGRAMDATA%\DaemonEye\config.toml` on Windows
3. User file: `daemoneye/config.toml` in the platform configuration directory (`~/.config` on Linux, `~/Library/Application Support` on macOS, `%APPDATA%` on Windows)
4. Environment variables prefixed `PROCMOND_`, `DAEMONEYE_AGENT_` or `DAEMONEYE_CLI_`, with `__` between nested keys

Command-line flags apply on top, per binary. Under `sudo`, the user file and the environment are root's, which is why the `procmond` command above passes variables with `sudo env`.

Not every setting is read by every binary. `procmond` uses only the `[audit]` section; its interval and database path come from flags. `daemoneye-cli` loads the configuration and uses none of it.

```toml
[app]
scan_interval_ms = 30000 # how often the agent asks for processes

[database]
retention_days = 30
```

The same scan interval as an environment variable is `DAEMONEYE_AGENT_APP__SCAN_INTERVAL_MS=30000`. Alert sinks are configured as described in [Alert Delivery](./technical/alert-delivery.md).

## Not available yet

### Installers and packages

Status: Planned (#423)

#423 covers deployment files and the Windows installer. No issue tracks published downloads or distribution packages. The release workflow exists but has never published a release; see the [release process](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/release-process.md).

### Service install

Status: Planned (#103)

No command installs DaemonEye as a service, and `procmond` does not drop privileges. The agent refuses to run as root or elevated, so a Windows service running as LocalSystem does not start; use a non-administrator account. The Unix watchdog that is to launch both daemons is [#193](https://github.com/EvilBit-Labs/DaemonEye/issues/193).

### Operator commands

Status: Planned (#91)

You cannot add rules, query data, triage alerts or check health from the CLI. There is no other supported way to load a detection rule. [Operator Workflows](./operator-workflows.md) describes the design.

### Offline bundles

Status: Planned (#420)

## Next steps

- [Architecture](./architecture.md)
- [Technical documentation](./technical.md)
- [Contributing](./contributing.md)
