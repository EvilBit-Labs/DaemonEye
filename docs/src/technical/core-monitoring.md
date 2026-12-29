# Core Monitoring Technical Specification

## Overview

The Core Monitoring specification defines the fundamental process monitoring capabilities that form the foundation of DaemonEye. This includes process enumeration, executable integrity verification, SQL-based detection engine, and multi-channel alerting across the three-component architecture.

## Process Collection Architecture

### Cross-Platform Process Enumeration

DaemonEye uses a layered approach to process enumeration, providing a unified interface across different operating systems while allowing platform-specific optimizations.

#### Base Implementation (sysinfo crate)

**Primary Interface**: The `sysinfo` crate provides cross-platform process enumeration with consistent data structures.

```rust,ignore
use sysinfo::{Pid, ProcessExt, System, SystemExt};

pub struct ProcessCollector {
    system: System,
    config: CollectorConfig,
    hash_computer: Sha256HashComputer,
}

impl ProcessCollector {
    pub async fn enumerate_processes(&self) -> Result<Vec<ProcessRecord>> {
        self.system.refresh_processes();

        let mut processes = Vec::new();
        let collection_time =
            i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())
                .map_err(|_| "Timestamp overflow: system time exceeds i64::MAX milliseconds")?;

        for (pid, process) in self.system.processes() {
            let process_record = ProcessRecord {
                id: Uuid::new_v4(),
                scan_id: self.get_current_scan_id(),
                collection_time,
                pid: pid.as_u32(),
                ppid: process.parent().map(|p| p.as_u32()),
                name: process.name().to_string(),
                executable_path: process.exe().map(|p| p.to_path_buf()),
                command_line: process.cmd().to_vec(),
                start_time: process.start_time(),
                cpu_usage: process.cpu_usage(),
                memory_usage: Some(process.memory()),
                executable_hash: self.compute_executable_hash(process.exe()).await?,
                hash_algorithm: Some("sha256".to_string()),
                user_id: self.get_process_user(pid).await?,
                accessible: true,
                file_exists: process.exe().map(|p| p.exists()).unwrap_or(false),
                platform_data: self.get_platform_specific_data(pid).await?,
            };

            processes.push(process_record);
        }

        Ok(processes)
    }
}
```

#### Platform-Specific Enhancements

Kernel-level collection (eBPF on Linux, ETW on Windows, EndpointSecurity on macOS) is handled by commercial tiers, not by this repo. The Community tier uses user-space collection via `sysinfo` across all platforms.

### Executable Integrity Verification

**Hash Computation**: SHA-256 hashing of executable files for integrity verification.

```rust,ignore
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

pub trait HashComputer: Send + Sync {
    fn compute_hash(&self, path: &Path) -> Result<Option<String>>;
    fn get_algorithm(&self) -> &'static str;
    fn buffer_size(&self) -> usize;
    fn set_buffer_size(&mut self, size: usize);
}

#[derive(Clone)]
pub struct Sha256HashComputer {
    buffer_size: usize,
}

impl Sha256HashComputer {
    pub fn new(buffer_size: usize) -> Self {
        Self { buffer_size }
    }
}

impl HashComputer for Sha256HashComputer {
    fn compute_hash(&self, path: &Path) -> Result<Option<String>> {
        if !path.exists() {
            return Ok(None);
        }

        let mut file = std::fs::File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; self.buffer_size];

        loop {
            let bytes_read = file.read(&mut buffer)?;
            if bytes_read == 0 {
                break;
            }
            hasher.update(&buffer[..bytes_read]);
        }

        let hash = hasher.finalize();
        Ok(Some(format!("{:x}", hash)))
    }

    fn get_algorithm(&self) -> &'static str {
        "sha256"
    }

    fn buffer_size(&self) -> usize {
        self.buffer_size
    }

    fn set_buffer_size(&mut self, size: usize) {
        self.buffer_size = size;
    }
}
```

**Performance Optimization**: Asynchronous hash computation with configurable buffer sizes.

```rust,ignore
impl ProcessCollector {
    async fn compute_executable_hash(&self, path: Option<&Path>) -> Result<Option<String>> {
        let path = match path {
            Some(p) => p,
            None => return Ok(None),
        };

        // Skip hashing for system processes or inaccessible files
        if self.should_skip_hashing(path) {
            return Ok(None);
        }

        // Compute hash asynchronously
        let hash_computer = self.hash_computer.clone();
        let path = path.to_path_buf();

        tokio::task::spawn_blocking(move || hash_computer.compute_hash(&path)).await?
    }

    fn should_skip_hashing(&self, path: &Path) -> bool {
        // Skip hashing for system processes or temporary files
        let path_str = path.to_string_lossy();
        path_str.contains("/proc/")
            || path_str.contains("/sys/")
            || path_str.contains("/tmp/")
            || path_str.contains("\\System32\\")
    }
}
```

## SQL-Based Detection Engine

Status: Implemented

A detection rule is one restricted SQL `SELECT`, parsed with `sqlparser` (`GenericDialect`), checked when it is loaded and run by Apache DataFusion over redb table providers (ADR-0006, [ADR-0018](../../adr/0018-detection-rules-are-written-in-restricted-sql.md)). The pipeline is described in [Query Pipeline](query-pipeline.md) and the accepted syntax in the [SQL Dialect Reference](sql-dialect-reference.md).

## Alert Generation and Management

### Alert Data Model

**Structured Alerts**: Comprehensive alert structure with full context.

```rust,ignore
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alert {
    pub id: Uuid,
    pub alert_time: i64,
    pub rule_id: String,
    pub title: String,
    pub description: String,
    pub severity: AlertSeverity,
    pub scan_id: Option<i64>,
    pub affected_processes: Vec<u32>,
    pub process_count: i32,
    pub alert_data: serde_json::Value,
    pub rule_execution_time_ms: Option<i64>,
    pub dedupe_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AlertSeverity {
    Low,
    Medium,
    High,
    Critical,
}

impl Alert {
    pub fn new(rule: &DetectionRule, process_data: &ProcessRow, scan_id: Option<i64>) -> Self {
        let alert_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;

        let dedupe_key = self.generate_dedupe_key(rule, process_data);

        Self {
            id: Uuid::new_v4(),
            alert_time,
            rule_id: rule.id.clone(),
            title: rule.name.clone(),
            description: rule.description.clone().unwrap_or_default(),
            severity: rule.severity.clone(),
            scan_id,
            affected_processes: vec![process_data.pid],
            process_count: 1,
            alert_data: serde_json::to_value(process_data).unwrap(),
            rule_execution_time_ms: None,
            dedupe_key,
        }
    }

    fn generate_dedupe_key(&self, rule: &DetectionRule, process_data: &ProcessRow) -> String {
        // Generate deduplication key based on rule and process characteristics
        format!(
            "{}:{}:{}:{}",
            rule.id,
            process_data.pid,
            process_data.name,
            process_data.executable_path.as_deref().unwrap_or("")
        )
    }
}
```

### Alert Deduplication

**Intelligent Deduplication**: Prevent alert spam while maintaining security visibility.

```rust,ignore
pub struct AlertManager {
    db: redb::Database,
    dedupe_cache: Arc<Mutex<HashMap<String, Instant>>>,
    dedupe_window: Duration,
}

impl AlertManager {
    pub async fn generate_alert(
        &self,
        rule: &DetectionRule,
        process_data: &ProcessRow,
        scan_id: Option<i64>,
    ) -> Result<Option<Alert>> {
        let alert = Alert::new(rule, process_data, scan_id);

        // Check for deduplication
        if self.is_duplicate(&alert).await? {
            return Ok(None);
        }

        // Store alert in database
        self.store_alert(&alert).await?;

        // Update deduplication cache
        self.update_dedupe_cache(&alert).await?;

        Ok(Some(alert))
    }

    async fn is_duplicate(&self, alert: &Alert) -> Result<bool> {
        let mut cache = self.dedupe_cache.lock().await;

        if let Some(last_seen) = cache.get(&alert.dedupe_key) {
            if last_seen.elapsed() < self.dedupe_window {
                return Ok(true);
            }
        }

        Ok(false)
    }

    async fn update_dedupe_cache(&self, alert: &Alert) -> Result<()> {
        let mut cache = self.dedupe_cache.lock().await;
        cache.insert(alert.dedupe_key.clone(), Instant::now());
        Ok(())
    }
}
```

## Multi-Channel Alert Delivery

Alerts are stored first and delivered from the stored record by one worker per sink, with retry, a per-sink circuit breaker, a dead-letter queue and a severity-aware queue cap. Local `stdout` and `file` sinks and the `webhook`, `syslog` and `email` network sinks share one `AlertSink` trait; the network sinks live in the `daemoneye-sinks` crate so only the agent links the TLS stack. The operator reference, the configuration knobs, the at-least-once keys and the health fields are in [Alert Delivery](alert-delivery.md); the decision is [ADR-0015](../../adr/0015-delivery-state-is-independent-of-the-detection-cursor.md).

## Event Store

Status: Implemented

The agent keeps events, rules, alerts and delivery state in one redb file that it alone writes (`daemoneye-lib/src/storage/`). The CLI opens no store ([ADR-0017](../../adr/0017-the-cli-reaches-the-agent-over-ipc.md)). Record values (processes, rules, alerts, deliveries, scans) are a one-byte codec version followed by postcard bytes; watermarks, the cursor and the schema version are bare integers.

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

procmond writes the audit ledger in its own redb file ([ADR-0016](../../adr/0016-the-ledger-commits-what-procmond-records.md)).

| Table               | Key                | Value                                              |
| ------------------- | ------------------ | -------------------------------------------------- |
| `audit_ledger`      | sequence number    | entry (batch, action or gap), hash-chained         |
| `audit_checkpoints` | tree size          | checkpoint: root, time, frontier and signing state |
| `audit_frontier`    | none (one row)     | current Merkle frontier                            |
| `audit_meta`        | `"format_version"` | ledger file format, currently 1                    |

A checkpoint is due every 64 entries. The signing key is stored beside the ledger as `<ledger file name>.key`.

## Performance Requirements and Optimization

### Process Collection Performance

**Target Metrics**:

- **Process Enumeration**: \<5 seconds for 10,000+ processes
- **CPU Usage**: \<5% sustained during continuous monitoring
- **Memory Usage**: \<100MB resident under normal operation
- **Hash Computation**: Complete within enumeration time

**Optimization Strategies**:

```rust,ignore
impl ProcessCollector {
    async fn enumerate_processes_optimized(&self) -> Result<Vec<ProcessRecord>> {
        let start_time = Instant::now();

        // Use parallel processing for hash computation
        let (processes, hash_tasks): (Vec<_>, Vec<_>) = self
            .collect_basic_process_data()
            .into_iter()
            .partition(|p| p.executable_path.is_none());

        // Compute hashes in parallel
        let hash_results =
            futures::future::join_all(hash_tasks.into_iter().map(|p| self.compute_hash_async(p)))
                .await;

        let mut all_processes = processes;
        all_processes.extend(hash_results.into_iter().flatten());

        let duration = start_time.elapsed();
        tracing::info!(
            process_count = all_processes.len(),
            duration_ms = duration.as_millis(),
            "Process enumeration completed"
        );

        Ok(all_processes)
    }
}
```

### Detection Engine Performance

**Target Metrics**:

- **Rule Execution**: \<100ms per detection rule
- **SQL Validation**: \<10ms per query
- **Resource Limits**: 30-second timeout, memory limits
- **Concurrent Execution**: Parallel rule processing

**Optimization Strategies**:

```rust,ignore
impl DetectionEngine {
    async fn execute_rules_optimized(&self, scan_id: i64) -> Result<Vec<Alert>> {
        let rules = self.rule_manager.load_enabled_rules().await?;

        // Group rules by complexity for optimal scheduling
        let (simple_rules, complex_rules) = self.categorize_rules(rules);

        // Execute simple rules in parallel
        let simple_alerts = futures::future::join_all(
            simple_rules
                .into_iter()
                .map(|rule| self.execute_rule(rule, scan_id)),
        )
        .await;

        // Execute complex rules sequentially to avoid resource contention
        let mut complex_alerts = Vec::new();
        for rule in complex_rules {
            let alerts = self.execute_rule(rule, scan_id).await?;
            complex_alerts.extend(alerts);
        }

        // Combine results
        let mut all_alerts = Vec::new();
        for result in simple_alerts {
            all_alerts.extend(result?);
        }
        all_alerts.extend(complex_alerts);

        Ok(all_alerts)
    }
}
```

## Error Handling and Recovery

### Graceful Degradation

**Process Collection Failures**:

```rust,ignore
impl ProcessCollector {
    async fn enumerate_processes_with_fallback(&self) -> Result<Vec<ProcessRecord>> {
        match self.enumerate_processes_enhanced().await {
            Ok(processes) => Ok(processes),
            Err(e) => {
                tracing::warn!("Enhanced enumeration failed, falling back to basic: {}", e);
                self.enumerate_processes_basic().await
            }
        }
    }
}
```

**Detection Engine Failures**:

```rust,ignore
impl DetectionEngine {
    async fn execute_rule_with_recovery(
        &self,
        rule: &DetectionRule,
        scan_id: i64,
    ) -> Result<Vec<Alert>> {
        match self.execute_rule(rule, scan_id).await {
            Ok(alerts) => Ok(alerts),
            Err(e) => {
                tracing::error!(
                    rule_id = %rule.id,
                    error = %e,
                    "Rule execution failed, marking as disabled"
                );

                // Disable problematic rules to prevent repeated failures
                self.rule_manager.disable_rule(&rule.id).await?;
                Ok(Vec::new())
            }
        }
    }
}
```

### Resource Management

**Memory Pressure Handling**:

```rust,ignore
const MIN_HASH_BUFFER_SIZE: usize = 4 * 1024;

impl ProcessCollector {
    async fn handle_memory_pressure(&mut self) -> Result<()> {
        let memory_usage = self.get_memory_usage()?;

        if memory_usage > self.config.memory_threshold {
            tracing::warn!("Memory pressure detected, reducing batch size");

            // Reduce batch size for hash computation without dropping below the minimum buffer
            let current = self.hash_computer.buffer_size();
            let new_size = (current / 2).max(MIN_HASH_BUFFER_SIZE);
            if new_size < current {
                self.hash_computer.set_buffer_size(new_size);
            }

            // Trigger garbage collection
            tokio::task::yield_now().await;
        }

        Ok(())
    }
}
```

---

*This core monitoring specification provides the foundation for DaemonEye's process monitoring capabilities, ensuring high performance, security, and reliability across all supported platforms.*
