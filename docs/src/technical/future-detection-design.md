# Future Detection Design

Status: Not built (post-v1.0)

No detection rule can use anything described on this page. [ADR-0018](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0018-detection-rules-are-written-in-restricted-sql.md) keeps the v1.0 rule language to a restricted `SELECT`; see the [SQL dialect reference](sql-dialect-reference.md) for what loads today. These designs are kept so the reasoning is not lost, and each would need its own decision before it is built.

Every SQL example below uses `JOIN`, which the planner refuses today. Bounded-memory joins over redb-backed tables are a prerequisite for every design here except rule lifecycle. The example table and column names are proposals.

## YARA Scanning

Status: Not built (post-v1.0)

**Purpose.** Detect content that column predicates cannot describe: string and regular-expression combinations in file content or process memory. Scanning happens in a dedicated collector. Only results reach the agent, never file content.

**Rule language.** No new syntax. Scan results appear as a table that rules filter by YARA rule name and correlate with other tables.

```sql
SELECT p.pid, p.name, f.path, y.rule_name
FROM processes p
JOIN fs.events f ON f.pid = p.pid
JOIN yara.scan_results y ON y.file_path = f.path
WHERE y.rule_name = 'suspicious_behavior'
  AND f.op = 'write';
```

**From collectors and storage.**

- A YARA collector serving `yara.scan_results`: `file_path`, `rule_name`, `matches`, `scan_time`, `file_hash`.
- Pushdown limited to equality and `IN` (rule name filtering) plus projection.
- The YARA rule text delivered to the collector as [supplemental rule data](#supplemental-rule-data).
- Compact result records in redb.
- Sampling for high-volume files, throttling of scan requests by the agent, and timeouts per scan.

**Open questions.**

- What starts a scan: a file event, a process start, or a rule that asks for results?
- Scanning process memory needs elevated privilege. Which process holds it?
- `matches` is structured data. The rule language has no way to look inside it.
- What does sampling do to the meaning of a rule that found nothing?

## Supplemental Rule Data

Status: Not built (post-v1.0)

**Purpose.** Some engines have their own rule formats (YARA rules, eBPF programs, network payload patterns, ETW or EndpointSecurity filters) that predicates cannot express. A collection task would carry that data next to the ordinary pushdown, and the engine's results would come back as a table.

**Rule language.** No new syntax. The SQL rule names the result table; the engine-specific rules travel with the task:

```json
{
  "table": "network.connections",
  "project": [
    "pid",
    "dst_ip",
    "dst_port"
  ],
  "where": {
    "gt": [
      "dst_port",
      1024
    ]
  },
  "supplemental_rules": {
    "yara_rules": {
      "type": "yara",
      "version": "4.3.0",
      "rules": [
        {
          "rule_name": "suspicious_behavior",
          "rule_content": "rule suspicious_behavior { ... }",
          "scan_targets": [
            "file_content",
            "memory_region"
          ],
          "scan_options": {
            "timeout_ms": 1000
          }
        }
      ]
    }
  },
  "ttl_ms": 300000
}
```

**From collectors and storage.**

- A typed, versioned payload per engine on the task message, and a collector-core engine interface to load, execute and unload it.
- Declared platform capabilities, with a stated fallback where a platform lacks a feature.
- Bounds on compilation memory, CPU and execution time.
- Batched results, filtered by the pushed-down predicates and deduplicated across engines, with a correlation key back to the base row (for example a connection id).

**Open questions.**

- An eBPF program sent to a privileged collector is code running with privilege. Who authors, signs and authorizes it? The load-time validation that protects SQL rules does not cover it.
- How does a rule reference its supplemental data: inside the rule file, or as a separate bundle entry?
- What happens to a SQL rule when its engine is unavailable on a platform: refuse at load, or report it as degraded?

## Reactive Pipelines

Status: Not built (post-v1.0)

**Purpose.** Run expensive analysis only when something cheap points at it. A base collector reports an event, a rule needs data from a second collector, and the agent requests it for that specific process or file. Those results can request a third. `collector-core` has trigger request types, a trigger manager that procmond constructs, and a binary hashing collector that no binary registers. No detection rule drives a follow-up collection.

```mermaid
sequenceDiagram
    participant P as procmond
    participant A as daemoneye-agent
    participant PE as PE analysis collector
    participant Y as YARA collector

    P->>A: Process event
    A->>PE: Analyze executable (rule joins PE results)
    PE-->>A: Imports, sections, entry point
    A->>Y: Scan executable (join matched so far)
    Y-->>A: Scan results
    A->>A: Evaluate rule, raise alert
```

**Rule language.** No new syntax. The `JOIN` on an on-demand table is the request.

```sql
SELECT p.pid, p.name, pe.imports
FROM processes p
JOIN pe.analysis_results pe ON pe.file_path = p.executable_path
WHERE pe.imports LIKE '%CreateRemoteThread%';
```

**From collectors and storage.**

- On-demand collectors (PE analysis, YARA, memory analysis, packet inspection) that accept a request scoped to one file path, pid or connection.
- An agent-side orchestrator with a prioritized, rate-limited, batched request queue.
- Stored analysis results with a cache, expiry and invalidation when the source file changes.
- A cap on concurrent analyses and a timeout on each.

**Open questions.**

- Detection evaluates a fixed window per cycle ([ADR-0014](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0014-a-cycle-evaluates-its-own-window.md)). Does a rule wait for a requested result, or match in a later cycle? What happens to late results?
- What stops cascades and feedback loops from requesting analysis without end? Requirement R24.3 sets the bound (a maximum cascade depth, default 5, plus cycle detection); the mechanism that enforces it is not designed. See [requirements](../requirements.md).
- Requests deepen observation only. How is it verified that an on-demand collector leaves no host-visible artifact?
- Analysis of a process that has already exited returns nothing. Is that a miss or an error?

## AUTO JOIN and WHEN

Status: Not built (post-v1.0)

**Purpose.** Let a rule say that related data must be collected for a row, without relying on it already being there. `AUTO JOIN` marks the joined table as collected on demand. `WHEN` limits collection to base rows matching a condition, so that a cheap test guards an expensive collector.

**Rule language.**

```sql
SELECT p.pid, p.name, n.dst_ip, n.dst_port
FROM processes p
AUTO JOIN network.connections n ON n.pid = p.pid
WHEN p.name LIKE '%suspicious%' OR p.cpu_usage > 80.0
WHERE n.dst_port > 1024;
```

Several `AUTO JOIN` clauses may follow each other (network, file, memory). A further variant drops the clause altogether: referencing `n.dst_port` in `WHERE` would imply the collection.

**From collectors and storage.**

- Parser extensions on the `sqlparser` `GenericDialect`, lowered to collection requests and standard SQL before anything runs. DataFusion would see only the derived SQL.
- Join keys declared per table, so the agent knows that `pid` or `executable_path` to `file_path` is a valid correlation.
- The orchestration, caching and limits of [reactive pipelines](#reactive-pipelines), plus a circuit breaker that stops automatic collection under load.

**Open questions.**

- How do `WHEN` and `WHERE` interact when they disagree, as in a broad `WHEN` with a narrow `WHERE`?
- The implicit form uses aliases that nothing declares. How would the planner resolve them, and why is it worth that ambiguity?
- Should the agent also hold standing triggers (for example, always collect the owning process of a connection) outside any rule? That makes collection depend on state an operator cannot read in the rule.
- ADR-0009 refuses any rule the planner cannot lower. What must lowering produce for these clauses to pass?
- If a collection cap is reached, is a partial join result reported as such on the alert?

## Additional Collector Contracts

Status: Not built (post-v1.0)

**Purpose.** A minimum stable schema and pushdown set for each new event source, so that a rule written against it works with any conforming collector. All four are baselines; a collector may add columns.

| Table                 | Required columns (`?` is nullable)                                                                                                | Index keys                  | Minimum pushdown beyond projection                                           |
| --------------------- | --------------------------------------------------------------------------------------------------------------------------------- | --------------------------- | ---------------------------------------------------------------------------- |
| `network.connections` | `pid?`, `proto` (tcp, udp), `src_ip`, `src_port`, `dst_ip`, `dst_port`, `state?`, `bytes_sent?`, `bytes_recv?`, `collection_time` | `pid`, `dst_ip`, `dst_port` | equality on `proto`, IPs, ports, `pid`; `LIKE` and `REGEXP` on IPs and ports |
| `kernel.image_loads`  | `pid?`, `image_path`, `image_hash?`, `collection_time`                                                                            | `pid`, `image_hash`         | equality on `pid`, `image_hash`; `LIKE` and `REGEXP` on `image_path`         |
| `fs.events`           | `pid?`, `op` (create, write, read, delete, rename), `path`, `size?`, `collection_time`                                            | `pid`, `op`                 | equality on `op`, `pid`; `LIKE` and `REGEXP` on `path`                       |
| `security.auth`       | `user`, `host?`, `event` (logon, logoff, lock, unlock, auth_fail), `status?` (success, fail), `pid?`, `collection_time`           | `user`, `event`             | equality on `user`, `event`, `status`; `LIKE` and `REGEXP` on `user`, `host` |

Each table with a `pid` joins to `processes.pid`.

**From collectors and storage.**

- Per-host monotonic timestamps, reported clock skew, a strictly increasing sequence number per task, respect for agent backpressure, and counted drops.
- The same bounded, linear-time regular-expression behavior required of pushdown today.
- redb tables and secondary indexes for the keys above, and a retention budget per table.
- Contract versions: additive columns at any time; a breaking change needs a new version and a deprecation period. The agent tolerates unknown optional fields.

**Open questions.**

- `pid` is reused by operating systems. What identifies a process across tables over time?
- Other examples on this page use columns that these contracts do not define, such as a connection id. Which belong in the baseline?
- Which of these sources can be collected on each supported platform without a kernel component?

## Rule Lifecycle

Status: Not built (post-v1.0)

**Purpose.** Manage rules as a changing, shared body of content rather than a flat list of definitions. A rule today carries a version string and an enabled flag; the states, history and rollback below do not exist. Signed bundle distribution is separate planned work (#420).

**Rule language.** No new syntax. Lifecycle is metadata around a rule:

```json
{
  "rule_id": "r_process_name_exact",
  "version": "1.2.0",
  "state": "active",
  "dependencies": {
    "collectors": [
      "procmond"
    ],
    "tables": [
      "processes"
    ],
    "capabilities": [
      "pushdown_predicates",
      "projection"
    ]
  },
  "expected_cost": {
    "matches_per_hour": 10,
    "memory_mb": 5
  }
}
```

- **Rule packs:** related rules shipped together with their own version, author and description.
- **States:** draft, active, disabled, archived.
- **Versions:** a change creates a new version, the old one has a deprecation period, and an operator can roll back.
- **Side-by-side versions:** two versions of a rule run at once for comparison.
- **Declared dependencies:** a rule names the collectors, tables and capabilities it needs.

**From collectors and storage.** Collectors need to report capabilities that can be checked against declared dependencies. Storage needs version history per rule, which under the current schema policy means a version tag with export-then-rebuild.

**Open questions.**

- Do alerts from two side-by-side versions deduplicate against each other?
- Who may move a rule between states, and where is that change recorded? The audit ledger is written only by procmond.
- Are declared cost figures enforced, or only documentation?

---

The full original text, the SQL-to-IPC detection architecture specification, is in the git history at commit `e71e89c`.
