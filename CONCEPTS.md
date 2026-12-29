# Concepts

Shared domain vocabulary for this project — entities, named processes, and status concepts with project-specific meaning. Glossary only, not a spec or catch-all.

## Agent–collector IPC

### Relationships

The agent reaches a collector over the **Eventbus** (the single-host path designed for procmond; delivery from a socket client such as procmond is planned, #436) or, for SDK collectors, over the **Interprocess transport**. The operator CLI is designed to talk to the agent over the Interprocess transport — as a client of the agent, not a collector endpoint; that client is planned (#91), not built. Before sending **Detection tasks** to a collector, the agent performs **Capability negotiation** to learn which monitoring domains that collector supports.

### Collector

A process that gathers host telemetry (process, network, filesystem, performance) and answers the agent's tasks. The privileged built-in collector is procmond; the SDK lets others be built. A collector advertises its supported monitoring domains through Capability negotiation, and the agent routes Detection tasks only to collectors that support them.

### Watchdog

The root process that starts the agent under a non-root account and each **Collector** as root from a root-owned launch list, and restarts them when they exit. The only message it accepts is a request to restart a collector already on that list. Planned, not built (#193).

### Launch list

The root-owned file that fixes, for the agent and each **Collector**, the binary, arguments, environment and account the **Watchdog** starts it with. Nothing outside the list is launched. Planned, not built (#193).

### Launch secret

A random value the **Watchdog** issues to a **Collector** at each launch, in a file only root can read, and also tells the agent. The broker admits a collector on Unix only when it is root and presents the current secret for its name. Planned, not built (#193).

### Capability negotiation

The exchange in which the agent learns a collector's supported monitoring domains before dispatching work. The agent caches the negotiated view and refreshes it on reconnection or health change; a shortfall between a task's required domain and the collector's advertised domains is a degraded-coverage condition, surfaced rather than silently dropped.

### Eventbus

The broker-based message transport that carries agent↔collector RPC (task dispatch, health, config, registration) on a single host. It is the designed path for the built-in collector: in-process delivery works today, and the broker does not yet read what a socket client sends (#436). Distinct from the Interprocess transport, which serves SDK collectors and the CLI.

### Interprocess transport

The framed-protobuf-over-socket transport (Unix socket or named pipe) used for SDK collectors and operator-CLI communication, as opposed to the Eventbus. Its client carries resilience behavior (reconnection, circuit breaking, connection pooling, endpoint routing) intended for the multi-collector future.

### Detection task

A unit of collection work the agent sends to a collector, naming a monitoring domain and filters; the collector answers with a Detection result (the collected records or an error). A task targets a single monitoring domain and is rejected by a collector that lacks the corresponding capability.

## Event store

### Event store

The agent-managed redb database of collected telemetry — `processes.events` and its sibling tables (scans, detection rules, alerts, alert deliveries). The agent is the single writer and the detection engine reads it; the operator CLI is designed to reach it only through the agent over IPC and never open it (ADR-0017); today's CLI still opens the file given by `--database` (#91). Distinct from the procmond-owned audit ledger, which is write-only forensic provenance, not queryable telemetry.

### Audit ledger

The write-once, hash-chained Merkle record of what procmond recorded and did: one batch entry per collection cycle (a root over that cycle's event hashes) and one entry per procmond action, with signed checkpoints. procmond is its only writer; any other process reads it through the read-only handle in the shared library (agent requests and CLI commands for that are planned, not built). Local evidence of alteration, not proof of integrity: someone with root who holds the signing key can rebuild it under the same key id; only a checkpoint kept off the host detects that, and only for the history it covers. Only broker-connected mode keeps one. A cycle whose ledger commit fails has no batch entry: collection continues, and the next entry written records how many commits were missed. The WAL keeps a delivered segment until the ledger has committed it, so a crash before a cycle's batch commits is recovered at the next start. While the ledger is failing or refusing the WAL keeps nothing back. A WAL file that cannot be read at start-up is not recovered. That file, and any file holding a damaged entry, is renamed with a `.quarantined` suffix, and the ledger records a gap entry counting the files set aside, which may hold events no batch covers. That count is held in memory, so a crash or a failed write before it is recorded leaves no gap entry. The newest eight quarantined files are kept; a deletion error can leave more until the next prune. That asymmetry is the point — a component that cannot write the chain cannot forge history in it, so compromising those components gives no way to write to the chain. Distinct from the Event store, which holds collected telemetry and which the agent does write.

### Time bucket

The partition unit of `processes.events`: one base table (plus its secondary indexes) per time window, hourly by default and daily for low-volume hosts. Retention works at bucket granularity — expiring history is an O(1) drop of a whole bucket, not a row scan.

### MRC (materialized relation cache)

An in-memory cache of the parent relation (`pid → {ppid, parent_name, start_time}`), rebuilt on start from a bounded recent window. It turns the common parent/child lookup into a single map read. Always a cache, never a source of truth — if absent it is rebuilt, never recovered.

### Schema-version rebuild

The recovery path when the event store's `schema_version` tag does not match the running binary. The old partitions are exported as a signed bundle and dropped, the store reinitializes at the new version, with an explicit gap record. Deliberately not an in-place migration. The shared library implements the export and rebuild, but no binary runs it yet (the agent refuses to start on a mismatch), and replaying procmond's WAL to narrow the gap is not built.

### Drop gate

The checks a schema-version rebuild must pass before it destroys the live store. Three distinct properties, each rejecting on its own: the archive bundle is authentic (signature), it holds every partition its manifest claims (completeness), and it is the archive this run just wrote rather than an older one (this-run identity). Any failure aborts before the drop, leaving the old store intact.

## Detection rules

### Schema catalog

The agent's registry of what collectors can actually serve: per collector, the tables it contributes to the shared namespace, each table's columns and types, and the pushdown operations it claims per column. Populated by authenticated registration at collector startup and static thereafter — a collector changes its descriptor by re-registering, not by pushing an update.

### Pushdown plan

The two halves a detection rule lowers into at load time. The pushed half is the typed predicate conjunction and projection sent to the owning collector as a Detection task; the residual half is everything the collector was not verified to handle, which the agent evaluates itself. Both halves are recorded, so "not pushed" is always distinguishable from "nothing to push."

### Conformance vector

The per-operation check that a collector's evaluation of a pushdown operation matches the agent's own. An operation the collector advertises but has no passing vector for is treated as unadvertised, and its predicates stay in the residual. The gate is a capability boolean, never a cost estimate.

### Unhealthy rule

A rule the agent has stopped trusting to run correctly. The usual cause is a collector re-registering with a descriptor that dropped a table or column the rule references, but a pushdown task expiring without renewal and a regex pattern exceeding its latency threshold both mark a rule unhealthy too. The rule is marked rather than being silently dropped or left to match nothing; showing it to the operator through daemoneye-cli is planned (#91).

The cause decides how the rule recovers. A dropped reference or an expired task is answered by the catalog, so a later registration that actually revalidates the rule — a first registration, or one whose change touches the rule's tables — re-validates and re-plans it on its own; an identical re-registration produces no change and re-heals nothing. A latency breach is not answered by the catalog at all: nothing about the schema speaks to how long a pattern takes to run, so that verdict survives re-validation, re-planning, and re-enabling, and only reloading the rule clears it. A latency-breached rule is also disabled, which the other two causes leave untouched.

### Completeness marker

A value carried by every evaluation and every alert saying whether the rule saw everything it was meant to: `Complete`, or `Degraded` with at least one concrete reason (a collector failure or missed heartbeat, an ingest failure, ingest shedding, a sequence gap, a resource limit, the match cap, an execution error). The two cannot be mixed: a degraded marker with no reason, or a complete one with reasons, cannot be built or deserialized. Zero matches under `Degraded` means "could not fully evaluate", not "no match". There is deliberately no default, because a defaulted marker would claim `Complete` for a run that examined nothing.

### Evaluation window

The half-open interval of `collection_time`, `(after_ms, through_ms]`, that one detection cycle evaluates each rule against: the previous cycle's high-water mark, exclusive, to this cycle's, inclusive. Consecutive windows tile the timeline, so a row is evaluated by one cycle while `collection_time` is monotonic; a row stamped at or before the mark widens the next window down to it and the overlap is evaluated again (at least once, never zero times). The last completed cycle's mark is persisted so a restart resumes from it. A window normally sits inside one time bucket; a window spanning many buckets (a wide ad-hoc query or catch-up after an outage) is the full-retention shape, which costs far more memory and time.

### Delivery row

The agent's record of one alert bound for one sink, in the `alert_deliveries` table: its state (`pending`, `retrying`, `delivered`, `dead_lettered`, `suppressed_duplicate`), attempt and redrive counts, last error class, enqueue, next-attempt and terminal times, and the alert that suppressed it when it is a duplicate. It is written in the same transaction as the alert and is the source of truth for delivery; the eventbus message that announces it is fan-out only. The detection cursor never depends on it.

### Dead-letter queue

The delivery rows of one sink that reached `dead_lettered`: attempts exhausted, a permanent error, a misconfigured sink, a missing alert, or displacement from a full queue. It is a state of the row, not a second store. It is bounded per sink by row count, the lowest-severity oldest rows evicted first and counted, and it is redriven automatically a hundred rows at a time once a tripped breaker has stayed closed for a full cool-down, and once at agent start, up to a per-row redrive cap, counted when a row moves back to pending.

### Sink breaker

The per-sink circuit breaker in the delivery worker: closed, open, or half-open. Consecutive transient failures open it at the configured threshold; a misconfigured outcome (an authentication or certificate failure) opens it on one occurrence; after the cool-down it admits one probe and closes when the probe is answered (a success, or a permanent rejection). While open, no call is made to the sink and new rows wait. Local sinks have none.

### Rule generation

An engine-unique number issued each time a rule is loaded, naming that load of the rule. A rule id survives a reload, so a latency report carries the generation of the instance it measured and the engine discards it if the rule has since been reloaded. Only the engine can issue one; a caller cannot construct it.
