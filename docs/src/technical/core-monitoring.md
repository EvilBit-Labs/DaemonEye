# Core Monitoring Technical Specification

## Overview

This page covers how `procmond` collects processes, what an alert holds, how the agent stores events and what performance it aims for.

## Process Collection Architecture

### Process Enumeration

Status: Implemented

`procmond` lists processes in user space with the `sysinfo` crate. Connected to the agent's broker it uses that generic collector on every platform. In standalone mode, when `DAEMONEYE_BROKER_SOCKET` is not set, it picks a platform-specific collector. Kernel-level collection is not in this repository; commercial tiers extend this foundation and are sold separately.

The agent's collection request does not currently reach `procmond` (#431); see [RPC](eventbus-architecture.md#rpc).

### Windows collection

Status: Implemented

`procmond` uses a Windows-specific collector (`procmond/src/windows_collector.rs`) only in standalone mode. Connected to the agent's broker it uses the generic `sysinfo` collector. The Windows attributes are collected only with `--enhanced-metadata`.

Integrity level, elevation, debug privilege, protected status, session ID, service and container values are guesses from the process name and path, not read from process tokens or the service manager. Service type, state and start type are fixed strings. Defender status comes from one registry value. Private bytes repeats the working set size, and architecture is the one `procmond` was built for.

### macOS collection

Status: Implemented

In standalone mode `procmond` uses a macOS-specific collector whose extra attributes are mostly inferred from the executable path. See [macOS Process Collector](macos-process-collector.md).

### Executable Integrity Verification

Status: Implemented

With `--compute-hashes`, `procmond` computes a SHA-256 hash of each process's executable (`daemoneye-lib/src/integrity/`).

## SQL-Based Detection Engine

Status: Implemented

A detection rule is one restricted SQL `SELECT`, parsed with `sqlparser` (`GenericDialect`), checked when it is loaded and run by Apache DataFusion over redb table providers (ADR-0006, [ADR-0018](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0018-detection-rules-are-written-in-restricted-sql.md)). The pipeline is described in [Query Pipeline](query-pipeline.md) and the accepted syntax in the [SQL Dialect Reference](sql-dialect-reference.md).

## Alert Generation and Delivery

Status: Implemented

An alert carries an id, severity, title, description, rule id, the process record it matched, a timestamp, a deduplication key, context and a completeness marker (`Alert` in `daemoneye-lib/src/models/alert.rs`). The default deduplication key is `severity:rule_id:title`.

Alerts are stored first and delivered from the stored record by one worker per sink, with retry, a circuit breaker and a dead-letter queue. If the store refuses an alert, the agent sends it once to the local sinks only, marked `not_persisted`, with no retry; with no local sink configured it is logged as lost. Sinks, deduplication, configuration and health fields are described in [Alert Delivery](alert-delivery.md); the decision is [ADR-0015](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0015-delivery-state-is-independent-of-the-detection-cursor.md).

## Event Store

Status: Implemented

The agent keeps events, rules, alerts and delivery state in one redb file that it alone writes (`daemoneye-lib/src/storage/`). By design the CLI opens no store ([ADR-0017](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0017-the-cli-reaches-the-agent-over-ipc.md)); today's CLI still opens the file given by `--database` ([#91](https://github.com/EvilBit-Labs/DaemonEye/issues/91)). Record values (processes, rules, alerts, deliveries, scans) are a one-byte codec version followed by postcard bytes; watermarks, the cursor and the schema version are bare integers.

| Table                       | Key                                       | Value                                                      |
| --------------------------- | ----------------------------------------- | ---------------------------------------------------------- |
| `processes.events@<bucket>` | `(ts_ms, seq)`                            | process record                                             |
| `idx:pid@<bucket>`          | pid (multimap)                            | `(ts_ms, seq)` pointers                                    |
| `idx:ppid@<bucket>`         | parent pid (multimap)                     | `(ts_ms, seq)` pointers                                    |
| `idx:name@<bucket>`         | 128 bits of BLAKE3 of the lowercased name | `(ts_ms, seq)` pointers                                    |
| `idx:exe_hash@<bucket>`     | first 128 bits of the executable SHA-256  | `(ts_ms, seq)` pointers                                    |
| `ingest_watermarks`         | collector id                              | highest committed sequence number                          |
| `detection_cursor`          | collector id                              | time through which rules have run                          |
| `detection_rules`           | rule id                                   | rule (the agent reads it; nothing in the agent writes it)  |
| `alerts`                    | alert UUID                                | alert, including its completeness                          |
| `alert_deliveries`          | sink name, `0x1F`, alert UUID             | delivery state ([Alert Delivery](alert-delivery.md))       |
| `scans`                     | scan id                                   | scan metadata (defined; the agent does not write it today) |
| `schema_version`            | `"version"`                               | `u32`, currently 2                                         |

### Row key encoding

The primary key is 16 bytes: `ts_ms` (`u64`, big-endian), `seq` (`u32`, big-endian) and 4 reserved zero bytes. Byte order therefore equals numeric order. `ts_ms` is the record's `collection_time`. `seq` is the row's index in its collection cycle; if that key is already taken (the clock stepped back), the next free sequence at that millisecond is used. Keys are unique but not strictly increasing.

Index tables store only 16-byte pointers to the primary row. Name and hash terms can collide, so a lookup verifies each candidate against the row.

### Time partitioning

Each bucket has its own event table and four index tables. The bucket id is `ts_ms` divided by the bucket width. Retention deletes whole tables; the agent runs the sweep periodically.

The event retention window is fixed at 7 days, so buckets are hourly. The store has code to switch to daily buckets for windows over 1,000 hours, but nothing sets such a window. `database.retention_days` does not change event retention; the agent applies it only to finished delivery rows.

### Writer and group commit

One writer task receives records over a bounded channel and commits them in groups: up to 2,000 records or 7 ms, whichever comes first, in one redb transaction. When the channel is full the producer waits; records are not dropped there. The writer stores each collector's highest sequence number in the same transaction as the rows, discards records at or below it, and reports a skipped number as a gap. Readers use redb's MVCC snapshots and do not block the writer.

### Tunables

| Setting                                 | Value                | Configurable                               |
| --------------------------------------- | -------------------- | ------------------------------------------ |
| Ingest channel capacity                 | 4,096 records        | No                                         |
| Group commit size                       | 2,000 records        | No                                         |
| Group commit window                     | 7 ms                 | No                                         |
| Event retention                         | 7 days               | No                                         |
| Parent-map window (`EventStore` helper) | 30 minutes           | No; the agent does not build the map today |
| `database.page_cache_mb`                | 32 (range 4 to 1024) | Yes                                        |
| `detection.posting_cache_max_entries`   | 256 lists            | Yes                                        |
| `detection.posting_cache_max_postings`  | 1,024 per list       | Yes                                        |

The memory effect of the configurable settings is covered in [Sizing the executor](query-pipeline.md#sizing-the-executor).

### Completeness reasons

Every evaluation and alert is `Complete` or `Degraded`. A degraded one carries at least one reason:

| Reason                 | Meaning                                                       |
| ---------------------- | ------------------------------------------------------------- |
| `CollectorUnavailable` | The collector owning the table failed or missed its heartbeat |
| `CollectionFailed`     | The collector returned an error this cycle                    |
| `IngestFailed`         | This cycle's rows were not committed                          |
| `SequenceGapDetected`  | A collector's sequence numbers skipped                        |
| `ResourceLimit`        | The evaluation hit a resource bound                           |
| `ResultCapped`         | More rows matched than the per-rule cap                       |
| `ExecutionError`       | The plan could not be built or the run failed                 |

### Schema change: export then rebuild

Status: Implemented

This is a library function (`storage::schema::migrate`) that no DaemonEye binary calls, and no production signer implements its `BundleSigner` trait. Today, an agent that finds a different `schema_version` refuses to start. There is no in-place migration.

The function writes `<database>.rebuild-bundle` (mode `0600` on Unix) and a detached signature in `<database>.rebuild-bundle.sig`. The bundle is:

1. the manifest length, `u64` little-endian;
2. a postcard manifest: bundle format version (2), old schema version, write time and table names;
3. the whole old database file.

The old database is deleted only after the bundle has been read back from disk, its signature verified, its manifest matched against this run, and its tables matched against the manifest. A resumed run verifies the bundle again before deleting. Progress is kept in `<database>.migration`. After three failures the function returns a degraded read-only error. It reports the gap from the oldest archived event to the rebuild time to its caller; it does not replay collector write-ahead logs or store the gap.

Retention sweeps are a separate path: they delete expired buckets without exporting them.

### Audit ledger file

Status: Implemented

procmond writes the audit ledger in its own redb file ([ADR-0016](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0016-the-ledger-commits-what-procmond-records.md)).

| Table               | Key                | Value                                              |
| ------------------- | ------------------ | -------------------------------------------------- |
| `audit_ledger`      | sequence number    | entry (batch, action or gap), hash-chained         |
| `audit_checkpoints` | tree size          | checkpoint: root, time, frontier and signing state |
| `audit_frontier`    | none (one row)     | current Merkle frontier                            |
| `audit_meta`        | `"format_version"` | ledger file format, currently 1                    |

A checkpoint is due every 64 entries. The signing key is stored beside the ledger as `<ledger file name>.key`.

## Performance Targets and Measurements

These budgets are targets for a reference host, not hard bounds. Resident memory scales with the deployment, so size the tunables that govern it to the host. Verifying them is #61.

| Metric              | Target                          |
| ------------------- | ------------------------------- |
| Process enumeration | Under 5 s for 10,000+ processes |
| CPU                 | Under 5% sustained              |
| Resident memory     | Under 100 MB                    |
| Database writes     | Over 1,000 records per second   |
| Alert latency       | Under 100 ms per rule           |

Detection memory has been measured on macOS/aarch64 only. With one hourly bucket in the query window, the shape the agent normally runs, peak resident size was 31 to 33 MiB and three rules took about 3 ms per cycle. Scanning a full 168-bucket retention window took about 155 ms per cycle and peaked at about 112 to 146 MiB. Method and caveats: [full-retention memory characterization](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/decisions/2026-10-08-t6-full-retention-memory.md).

## Failure Handling

Status: Implemented

A collection, ingest or rule failure does not discard the cycle's result silently: the evaluation is marked `Degraded` with a [completeness reason](#completeness-reasons). Delivery failures are retried as described in [Alert Delivery](alert-delivery.md), and `procmond` buffers events across broker disconnects as described in [EventBus Architecture](eventbus-architecture.md#delivery-loss-and-recovery).
