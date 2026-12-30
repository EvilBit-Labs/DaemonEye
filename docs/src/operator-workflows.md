# Operator Workflows

These are the intended operator journeys for v1.0, and none of the `daemoneye-cli` subcommands shown here exist yet. By design the CLI is the single console for investigation and management, and it reaches the agent over IPC only and opens no database ([ADR-0017](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0017-the-cli-reaches-the-agent-over-ipc.md)). Today's `daemoneye-cli` is a stub that opens the event store directly and prints record counts; moving it to IPC is part of #91.

All command output is to support human, JSON and CSV formats and respect `NO_COLOR` and `TERM=dumb`.

```mermaid
graph TD
    O[Operator] --> SVC[Service control: install, start, status, stop]
    O --> CON[daemoneye-cli]
    CON --> RULES[Rules: author, validate, test, enable]
    CON --> QUERY[Query: run, explain, validate, export]
    CON --> ALERTS[Alerts: list, show, acknowledge, close]
    CON --> SINKS[Alert sinks: configure, test]
    CON --> AUDIT[Audit: verify, prove, export checkpoint]
    CON --> HEALTH[Health and diagnostics]
    CON --> BUNDLE[Offline bundle import]
    CON --> CONFIG[Configuration: show, validate, set]
    SVC --> RUN((Supervised monitoring))
    RUN --> ALERTS
```

## Deploy and control the service

Status: Planned (#103)

The operator installs DaemonEye as a supervised OS service and confirms it is healthy. Service control is on `daemoneye-agent` (`--install`, `--start`, `--status`, `--stop`, `--uninstall`). `daemoneye-cli service` (#91) is to offer the same actions over agent IPC, so it can only act while the agent is running.

1. **Install**, optionally pointing at a configuration file. DaemonEye validates the configuration and privileges, registers the service and reports the resolved install paths.
2. **Start** brings up the agent and the collector. On Unix a root watchdog is to launch the agent under a non-root account and the collector as root ([ADR-0019](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0019-the-agent-refuses-root-and-a-watchdog-launches-it.md)); the agent itself launches nothing and refuses to start as root or elevated. procmond drops to its minimal retained privileges and logs what it kept.
3. **Status** shows each component's state (running, degraded, stopped), uptime, and whether monitoring has reached steady state. The console health view shows the same.
4. **Stop** drains in-flight work and shuts down. **Uninstall** removes the service and reports what it cleaned up.

```text
$ daemoneye-agent --status
COMPONENT        STATE      UPTIME   NOTES
collector        running    2h13m    retained: CAP_SYS_PTRACE
orchestrator     running    2h13m    steady-state
event store      ok         —        4,812 processes
overall          ● healthy
```

A failed install or start gives an actionable error (missing privilege, bad configuration path) and a non-zero exit. procmond is to record its privilege changes in its audit ledger. The agent does not write that ledger ([ADR-0016](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0016-the-ledger-commits-what-procmond-records.md)), and `procmond` recording the agent's identity there is planned (#193).

What exists today: you create the state directories by hand and start the agent as a non-root account and `procmond` as root ([Getting Started](getting-started.md#run-the-binaries)). The agent runs in the foreground, shuts down on Ctrl+C and has no service flags. It refuses to start as root or elevated. The watchdog is not built (#193), and on Unix the agent admits no collector. `procmond` records the privileges it detects in the ledger but drops none.

## Author and manage detection rules

Status: Planned (#91)

The operator creates a rule, validates and tests it, then enables it.

1. **Author** the rule as a SQL file, or with a short interactive prompt (id, name, severity, SQL, test window) that validates and offers to enable it.
2. **Validate** checks the syntax tree (`SELECT` only, function allowlist, nesting and regex limits) and the referenced tables and columns. Errors are precise and point to the line.
3. **Test** runs the rule against stored data for a chosen window and shows what would have fired, with a completeness marker. Validation and testing never write alerts.
4. **Enable** the rule. **List** and **show** report status and health; a rule that no longer validates, for example because its collector is gone, is shown unhealthy with the reason.
5. **Disable** and **delete** ask for confirmation.

The rule language is described in the [SQL dialect reference](technical/sql-dialect-reference.md).

What exists today: the agent validates persisted rules when it loads them, logs each rejected rule by id, and marks rules unhealthy when their collection tasks lapse. No operator command adds, tests, enables or removes a rule.

## Investigate with SQL queries

Status: Planned (#91)

The operator hunts through stored process data during an investigation.

1. Run a **single query** with `--sql`, binding values as parameters, and choose the output format and optional pagination or streaming.
2. **Validate** checks syntax and safety without running the query. **Explain** shows the execution plan.
3. Results render as a table, JSON or CSV. Every result set carries a completeness marker.
4. **Export** the results to a file.

```text
$ daemoneye-cli query --sql "SELECT pid,name FROM processes WHERE name LIKE ?" --param "%nc%"
PID    NAME
4821   ncat
result: ⚠ degraded — rate limit shed events; partial evaluation
```

An ad hoc query goes through the same planner and allowlist as a rule, so forbidden constructs are rejected and the rejection is logged. Parameters are for ad hoc queries only; a stored rule is a complete statement. An interactive query shell is post-v1.0. See the [query pipeline](technical/query-pipeline.md) and the [SQL dialect reference](technical/sql-dialect-reference.md).

## Triage alerts

Status: Planned (#91)

The operator reviews and acts on the alerts that rules raised.

1. **List** alerts, filtered by severity, rule, status or time window. Each row shows severity, rule, time and completeness.
2. **Show** one alert: the affected process (PID, name, path), the rule context, the correlation id and pointers to the source data used.
3. **Acknowledge**, **close** and, if needed, **reopen** the alert. Close and reopen ask for confirmation.

```text
$ daemoneye-cli alerts list --severity high --since "24h"
SEV   RULE                 WHEN     STATUS  EVAL
high  apache-bash-spawn    10:42    open    ✓ complete
high  cred-flag-exec       09:15    open    ⚠ degraded: events shed
```

Degraded alerts are visually distinct, and listing or showing them returns the degraded exit code.

## Configure alert delivery sinks

Status: Planned (#91)

The operator sets up notification channels and confirms that they work.

1. Configure one or more sinks (`stdout`, `file`, `webhook`, `syslog`, `email`) and **validate** the configuration.
2. Run a **sink test**, which sends a synthetic alert and reports success or an actionable error (authentication, unreachable) per sink.
3. Read each sink's status in the health view, including the circuit-breaker state and dead-letter backlog.

What exists today: sink configuration, its validation at agent startup, delivery, retries, dead-lettering and the per-attempt record in the `alert_deliveries` table all work. When the network is down, local sinks keep delivering. Sink health is written to the agent log only; there is no sink test and no CLI view. See [alert delivery](technical/alert-delivery.md).

## Verify audit integrity

Status: Planned (#91)

The operator checks the ledger during a compliance review, an incident or routine verification.

1. **Verify** walks the ledger chain and reports that it is consistent, or names the first entry where continuity or a hash breaks.
2. **Prove** returns an inclusion proof for one entry that can be checked offline.
3. **Export-checkpoint** writes a signed checkpoint to keep off the host.

```text
$ daemoneye-cli audit verify
chain: 12,904 entries  ✓ intact   head#12904  checkpoint: 11:00 (signed)
$ daemoneye-cli audit prove --seq 4821
proof: ✓ entry 4821 included under head#12904
```

A failed verification is loud. A passing one shows internal consistency, which is not proof of integrity: someone with root who holds the signing key can rewrite the whole ledger consistently. The output must say so, and `verify` must accept a trusted checkpoint kept off the host and a trusted key id ([ADR-0016](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0016-the-ledger-commits-what-procmond-records.md) states what each one detects).

What exists today: procmond writes the ledger when connected to the broker, and `daemoneye-lib` has the verify, prove and checkpoint export functions. No command or IPC request calls them. The ledger holds only what procmond observes and does; rule, alert, bundle and configuration changes made through the agent or CLI are not ledger entries.

## Check system health and diagnostics

Status: Planned (#60)

The operator gets one view of operational state and detection completeness.

1. **Health** gives a color-coded overview: overall health, component status, resource use, and which sources or rules are not fully evaluating and why. It surfaces collection rate, rule evaluation latency, alert delivery health and database write latency.
2. Drill into a **component**, or run **diagnostics** for deeper checks and configuration validation.
3. View recent logs and metrics. Metrics are exported as a Prometheus textfile.

A healthy result says so explicitly: collection active, rules evaluating, sinks healthy, storage writes within budget. The exit code reflects health so scripts can use it. This view is the canonical place to learn that detection is degraded.

What exists today: the agent periodically logs broker, IPC server, telemetry and alert delivery health.

## Import an offline bundle

Status: Planned (#420)

The operator distributes rules and configuration to an air-gapped host.

1. Run **bundle import** on the bundle file.
2. DaemonEye verifies the signature against trusted public keys and rejects an unsigned or invalid bundle with the reason. The keys are provisioned at install time in a root-owned file that only root can write, under directories that only root can write and with symbolic links refused, so adding or removing a key is a privileged action.
3. It summarizes the changes and conflicts. The operator resolves each conflict, or passes `--yes` to apply the configured default policy.
4. The bundle is applied atomically; a failure part-way rolls everything back. Imported rules are re-validated and any that fail are flagged unhealthy. The import and the changes it made are recorded in the audit ledger.

## Manage configuration

Status: Planned (#91)

The operator inspects and adjusts the effective configuration. Precedence, highest first, is command-line flag, environment, user file, system file, built-in default.

1. **Show** displays the effective configuration and, on request, the layer each value came from.
2. **Validate** checks a configuration before it is used, with actionable messages. Invalid configuration must never apply silently.
3. **Set** updates a value at the chosen layer. A change that weakens privacy or security, such as turning off argument masking, is called out and asks for confirmation.

What exists today: `daemoneye-agent` and `daemoneye-cli` merge built-in defaults, the system TOML file, the user TOML file and component-prefixed environment variables, then validate the result when loading it. The CLI stub does not use the loaded values yet. The agent's `--database` flag has a default that always overwrites `database.path`, so file and environment values for that key have no effect.

## Confirm by default

Status: Planned (#91)

Actions that destroy state or weaken posture ask for confirmation:

- Deleting or disabling a rule
- Closing or reopening an alert
- Data cleanup, vacuum or retention purge
- Importing or applying a bundle
- Configuration changes that weaken privacy or security
- Uninstalling the service

Scripts skip the prompt with `--yes` or `--force` where appropriate.

## Completeness marker and exit codes

Status: Planned (#91)

Every detection-bearing result carries `complete` or `degraded: <reason>`. A degraded result means part of the data could not be evaluated, so an empty result does not mean nothing matched. Query and alert commands that return degraded results exit with a distinct non-zero code, so automation can fail closed.

The detection engine already records this marker on every evaluation and alert (see the [query pipeline](technical/query-pipeline.md)). Showing it in the CLI and setting the exit code are planned.
