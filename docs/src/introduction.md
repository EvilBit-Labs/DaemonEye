# DaemonEye

DaemonEye collects process information on a host, runs detection rules against it, and delivers alerts. It is written in Rust. There is no inbound network listener, alert delivery is outbound only, and telemetry leaves the host only through sinks an operator configures.

This repository is the open-source Community tier, licensed under Apache 2.0. Commercial tiers extend this foundation, are sold separately and are not in this repository.

## Who it is for

Security operators, incident responders and threat hunters who work in sensitive, restricted or air-gapped environments and want process visibility without sending data to an outside service.

## Components

| Component         | Role                                                                      |
| ----------------- | ------------------------------------------------------------------------- |
| `procmond`        | Privileged process collector and sole writer of the audit ledger          |
| `daemoneye-agent` | Orchestrator: event bus broker, event store, detection and alert delivery |
| `daemoneye-cli`   | Operator command line. A placeholder today                                |

## The ShadowHunt use case

A web server that spawns a shell is worth watching, and often worth watching before anyone reacts to it. ShadowHunt is the workflow DaemonEye is built around:

| Step             | What happens                                                                 | Today                                                                                                                                     |
| ---------------- | ---------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| Passive baseline | `procmond` records process metadata and parent/child relationships           | `procmond` collects, but the agent cannot yet receive the data ([#431](https://github.com/EvilBit-Labs/DaemonEye/issues/431))             |
| Rule trigger     | A rule such as "Apache spawned bash" matches                                 | Rule evaluation and alert delivery are built. Operators cannot add rules yet ([#91](https://github.com/EvilBit-Labs/DaemonEye/issues/91)) |
| Focused trace    | The matching process and its descendants are traced closely on the same host | Planned, not built                                                                                                                        |
| Analyst review   | An analyst queries the records and decides what to do                        | Planned ([#91](https://github.com/EvilBit-Labs/DaemonEye/issues/91))                                                                      |

DaemonEye does not enforce. It does not kill, block, quarantine or isolate anything; the analyst decides on containment and acts with other tools.

## Status

DaemonEye is pre-1.0 and has no published releases. The parts exist but are not yet connected into a usable product: there is no working collection path from `procmond` to the agent, no supported way to load rules, and no way to query results. Version 1.0 means everything works from the command line. The remaining work is tracked in [epic #64](https://github.com/EvilBit-Labs/DaemonEye/issues/64).

## Where to go next

- [Getting Started](./getting-started.md): build from source and run what works today
- [Operator Workflows](./operator-workflows.md): how operating DaemonEye is designed to work
- [Requirements](./requirements.md): numbered requirements and their status
- [Architecture](./architecture.md): components and boundaries
- [Technical Documentation](./technical.md): detection, alerting, IPC and collectors
- [Security](./security.md): security model
- [Testing](./testing.md) and [Contributing](./contributing.md)
