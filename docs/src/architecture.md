# DaemonEye Architecture

DaemonEye is a Rust workspace that runs on one host as two daemons and a command-line tool. `procmond` collects process data, `daemoneye-agent` stores it, evaluates detection rules and delivers alerts, and `daemoneye-cli` is the operator's client. This repository is the open-source Community tier; commercial tiers extend it, are sold separately and are not in this repository.

**The binaries do not yet work end to end.** The agent's collection request goes unanswered by `procmond`, so no collected process data reaches the event store ([#431](https://github.com/EvilBit-Labs/daemoneye/issues/431)). See [Data flow](#data-flow).

Feature sections carry a status marker. Planned work is tracked under [#64](https://github.com/EvilBit-Labs/daemoneye/issues/64); the requirements are on the [requirements page](requirements.md).

## Crates

Status: Implemented

| Crate                | Kind    | What it does                                                                                                                        |
| -------------------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `procmond`           | binary  | Enumerates processes, hashes executables when started with `--compute-hashes`, writes the audit ledger                              |
| `daemoneye-agent`    | binary  | Hosts the event bus broker, owns the event store, runs detection, delivers alerts                                                   |
| `daemoneye-cli`      | binary  | Operator client. Today a stub, see [CLI access](#cli-access)                                                                        |
| `daemoneye-lib`      | library | Configuration, models, storage, detection engine, alert delivery with local sinks, audit ledger, integrity hashing, IPC             |
| `collector-core`     | library | Rust framework for collectors: event sources, capability negotiation, runtime ([details](architecture/collector-core-framework.md)) |
| `daemoneye-eventbus` | library | Local publish/subscribe broker, client and RPC ([details](technical/eventbus-architecture.md))                                      |
| `daemoneye-sinks`    | library | Webhook, syslog and email alert sinks. The only crate that links the TLS stack                                                      |

## Privilege boundaries

Status: Implemented

This table describes what each process accesses today.

| Component         | Privileges                                                            | Network                       | Event store              | Audit ledger  |
| ----------------- | --------------------------------------------------------------------- | ----------------------------- | ------------------------ | ------------- |
| `procmond`        | Whatever it is started with. It detects and logs them, and drops none | None; local socket only       | Does not open (own file) | Writes        |
| `daemoneye-agent` | A non-root account. It refuses to start as root or elevated           | Outbound only, to alert sinks | Reads and writes         | Does not open |
| `daemoneye-cli`   | The invoking user's; on Unix it refuses root                          | None                          | Opens the file directly  | Does not open |

No component listens on a network port, and there is no HTTP endpoint. Collectors reach the agent over a Unix socket (named pipe on Windows).

In the design, `procmond` is the only elevated collector, and it keeps only the capabilities collection needs. The agent and CLI run as non-root users. On Unix a root watchdog, planned ([#193](https://github.com/EvilBit-Labs/DaemonEye/issues/193)), is to launch the agent and the collectors, and is the only other component that runs as root; see [ADR-0019](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0019-the-agent-refuses-root-and-a-watchdog-launches-it.md).

### Privilege dropping

Status: Planned (#103)

`procmond` privilege management and service install are [#103](https://github.com/EvilBit-Labs/daemoneye/issues/103). The agent drops nothing: it refuses to start as root or elevated and never changes its identity. The root watchdog that is to launch it is [#193](https://github.com/EvilBit-Labs/DaemonEye/issues/193). See [security](security.md#agent-identity).

## Data flow

Solid arrows are connected in today's binaries. Dotted arrows are designed or partly written but carry no data.

```mermaid
flowchart LR
    subgraph host["One host"]
        P[procmond]
        W[(Write-ahead log)]
        L[(Audit ledger)]
        subgraph agent[daemoneye-agent]
            B[Event bus broker]
            D[Detection engine]
            AD[Alert delivery]
            I[CLI IPC server]
        end
        E[(Event store)]
        C[daemoneye-cli]
    end
    S[Alert sinks]

    P --> W
    W --> L
    P -.->|registration, heartbeats, process events, issue 436| B
    B -.->|begin monitoring, issue 436| P
    D -->|collection request, unanswered| B
    P -.->|process records, issue 431| D
    D -->|ingest and query| E
    D -->|alerts| AD
    AD -->|alert and delivery rows| E
    AD --> S
    C -.->|requests, issue 91| I
    C -->|opens the file, today| E
```

### Collection

Status: Implemented

In broker-connected mode (`DAEMONEYE_BROKER_SOCKET` set), `procmond` prepares a registration, waits for the agent's begin-monitoring message and then collects on its own interval (`--interval`, default 30 seconds). It starts anyway if registration or the broker fails, or after 60 seconds. It writes process lifecycle events to a write-ahead log, publishes them on `events.process.*` and commits each batch to the audit ledger. Without the variable it runs standalone and keeps no ledger. Today the registration is not sent and nothing `procmond` publishes reaches the agent ([#436](https://github.com/EvilBit-Labs/DaemonEye/issues/436)), so the 60-second fallback is what starts collection.

The agent does not start `procmond`. On Unix it launches no process and admits no collector; on Windows it can launch collectors and admit them by spawn token, though nothing starts one yet ([#443](https://github.com/EvilBit-Labs/DaemonEye/issues/443)). A collector listed in `collectors.json` that has not registered when the startup timeout expires is logged as an error, and the agent continues without it; the broker's health reads unhealthy and names the collector until it registers. On Unix the agent does not wait, because registration is closed. A missing `collectors.json` means no collectors are expected; one that cannot be read, parsed or validated stops the agent at startup with an error naming the file and the cause. Validation requires each enabled collector's binary to be a regular file, with an execute bit on Unix. See [core monitoring](technical/core-monitoring.md) for enumeration and hashing.

### Handoff to the agent

Status: Planned (#431)

Each scan interval, the agent sends an `ExecuteTask` request for process enumeration over the event bus. Nothing answers it: `procmond` does not connect its RPC handler to the bus, that handler does not support `ExecuteTask` either, and standalone mode starts no RPC service. The agent does not subscribe to `events.process.*`, so the published events do not reach it either.

The stages below are implemented in the agent, but receive no collected process data until this is fixed.

### Storage and detection

Status: Implemented

The agent commits collected rows to the event store before evaluating them. Each cycle runs the eligible rules with DataFusion over redb table providers (ADR-0006), across the window of rows that cycle covers ([ADR-0014](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0014-a-cycle-evaluates-its-own-window.md)). See the [query pipeline](technical/query-pipeline.md) and [ADR-0018](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0018-detection-rules-are-written-in-restricted-sql.md).

The agent loads the rules already persisted in the event store. There is no supported way for an operator to add one yet ([#91](https://github.com/EvilBit-Labs/daemoneye/issues/91)).

### Alert delivery

Status: Implemented

An alert and its per-sink delivery rows are stored before anything is sent, then one worker per sink delivers from those rows ([ADR-0015](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0015-delivery-state-is-independent-of-the-detection-cursor.md)). With no sinks configured, alerts go to standard output as JSON. Stored alerts are also announced on `events.alert.new` in masked form. See [alert delivery](technical/alert-delivery.md).

## Stores

Status: Implemented

Both stores are redb files.

| Store        | Owner             | Contents                                                          | Default path                               |
| ------------ | ----------------- | ----------------------------------------------------------------- | ------------------------------------------ |
| Event store  | `daemoneye-agent` | Process records, detection rules, alerts and delivery rows        | `/var/lib/daemoneye/agent/processes.db`    |
| Audit ledger | `procmond`        | A record of each collection batch and of `procmond`'s own actions | `/var/lib/daemoneye/collectors/audit.redb` |

These are the Unix defaults. `procmond` opens no event database. When `DAEMONEYE_BROKER_SOCKET` is set it keeps its write-ahead log in `--wal-dir` (default `/var/lib/daemoneye/collectors/wal`); in standalone mode it writes none. A lock file in that directory (`procmond.lock`) makes a second `procmond` pointed at it exit at startup.

The store carries a schema version tag and there are no migrations. Today an agent that finds a different version refuses to start; the export-then-rebuild path exists as a library function that no binary calls. See [core monitoring](technical/core-monitoring.md).

The ledger is a BLAKE3 hash chain and RFC 6962 Merkle tree with Ed25519-signed checkpoints, written only by `procmond` ([ADR-0016](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0016-the-ledger-commits-what-procmond-records.md)). Agent and CLI actions are not ledger entries. It is local evidence of alteration: someone with root who holds the signing key can rewrite it consistently, and only a checkpoint kept off the host detects that, for the history it covers.

## CLI access

Status: Planned (#91)

By design, `daemoneye-cli` opens neither store. Every command is a request to the agent over local protobuf IPC with CRC32C framing ([ADR-0017](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0017-the-cli-reaches-the-agent-over-ipc.md), [IPC](technical/ipc.md)). The command groups are described in [operator workflows](operator-workflows.md).

Today the CLI opens an existing database file (`--database`), prints record counts and a health line, and exits. On Unix it refuses to run as root. The agent already listens on its CLI socket (`/var/lib/daemoneye/agent/agent-cli.sock` on Unix), but the handler is a placeholder that returns an empty success.

## Not built

| Area                                                           | Status                |
| -------------------------------------------------------------- | --------------------- |
| Operator CLI: queries, rule management, health, audit commands | Planned (#91)         |
| Privilege management and service install                       | Planned (#103)        |
| Root watchdog and Unix collector admission                     | Planned (#193)        |
| Offline bundles                                                | Planned (#420)        |
| Prometheus textfile metrics and `daemoneye-cli health`         | Planned (#60)         |
| Hardening and fuzzing                                          | Planned (#61)         |
| End-to-end integration                                         | Planned (#63)         |
| Network, filesystem and performance collectors                 | Not built (post-v1.0) |
| eBPF rule integration                                          | Not built (post-v1.0) |

v1.0 is complete when everything works from the CLI.
