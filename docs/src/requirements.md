# Requirements

This page holds the numbered requirements for DaemonEye core monitoring. GitHub issues cite these numbers (for example `R6.1`–`R6.5` in #103), so requirement and criterion numbers do not change. The v1.0 bar is "fully functional at the CLI and nothing more".

Each requirement carries one status:

- `Status: Implemented` means the code for it exists. It does not claim that the three binaries are wired together end to end; that work is #63. In particular, the collection path from the procmond binary into the agent's event store does not work today: the agent's broker does not read what a socket client sends (#436), and procmond's RPC handler would refuse the task request the agent sends (#431).
- `Status: Planned (#n)` means the main part is not built, and the issue tracks it.
- `Status: Not built (post-v1.0)` means the requirement is outside v1.0.

Where part of a requirement differs from its status, one sentence under the status names that part. Issues #63 (end-to-end integration) and #61 (hardening, including verification of performance budgets) apply across requirements.

## Priority Tiers

| Tier                    | Requirements           | Meaning                                                                              |
| ----------------------- | ---------------------- | ------------------------------------------------------------------------------------ |
| Core v1.0               | R1–R10, R17–R21        | Must be satisfied for the v1.0.0 release                                             |
| Enabling infrastructure | R11, R14               | Framework and event bus work that core monitoring depends on                         |
| Future (post-v1.0)      | R12, R15, R16, R22–R24 | Multi-collector and triggered-analysis extensions; interface contracts only for v1.0 |
| Design constraint       | R13                    | Open-core boundary properties verified by conformance tests, not a deliverable       |

## Requirements

### Requirement 1

**User Story:** As a security operations analyst, I want to continuously monitor all system processes with minimal performance impact, so that I can detect suspicious activity without degrading system performance.

Status: Implemented

Redaction (R1.6) is confirmed only on the events procmond logs and publishes, not on the records it returns for task requests, and no setting to turn it off was found.

#### Acceptance Criteria

- **R1.1** WHEN the system starts THEN procmond SHALL enumerate all accessible processes within 5 seconds for systems with up to 10,000 processes
- **R1.2** WHEN collecting process data THEN the system SHALL maintain less than 5% sustained CPU usage during continuous monitoring
- **R1.3** WHEN enumerating processes THEN the system SHALL collect minimum metadata including PID, PPID, name, executable path, and command line arguments
- **R1.4** WHEN enhanced privileges are available THEN the system SHALL collect additional metadata including memory usage, CPU percentage, and start time
- **R1.5** WHEN a process is inaccessible THEN the system SHALL log the issue and continue enumeration without failing
- **R1.6** WHEN storing command line arguments THEN the system SHALL apply argument sanitization by default, redacting values following known sensitive flags (for example `--password`, `--token`, `--api-key`), with unmasked collection available only via explicit operator configuration

### Requirement 2

**User Story:** As a security engineer, I want to verify executable integrity through cryptographic hashing, so that I can detect tampered or malicious binaries.

Status: Implemented

macOS and Windows report the on-disk state of R2.6 as unknown, and the fuzzy-hash baseline of R2.7 is held in memory, so an agent restart loses it.

#### Acceptance Criteria

- **R2.1** WHEN enumerating processes THEN the system SHALL compute SHA-256 hashes for accessible executable files
- **R2.2** WHEN an executable file is missing or inaccessible THEN the system SHALL record this state without failing the enumeration
- **R2.3** WHEN storing process data THEN the system SHALL include a `hash_algorithm` field set to `sha256` with the computed hash value
- **R2.4** WHEN hashing executables THEN hashing SHALL run asynchronously outside the Requirement 1 enumeration deadline, SHALL reuse cached hashes for unchanged executables, and SHALL keep total sustained CPU within the Requirement 1 budget
- **R2.5** WHEN system processes restrict file access THEN the system SHALL skip hashing gracefully and continue processing
- **R2.6** WHEN the running process image differs from the on-disk executable (deleted or replaced executable) THEN the system SHALL record this mismatch state as distinct metadata; the executable hash attests on-disk state at collection time, not the executing image
- **R2.7** WHEN computing executable hashes THEN the system SHALL compute a SHA-256 identity hash and SHOULD compute an ssdeep fuzzy hash stored alongside it; WHEN a process executable's fuzzy-hash similarity to its previously recorded value falls below a configurable threshold THEN the system SHALL record a binary-change observation

### Requirement 3

**User Story:** As a threat hunter, I want to execute SQL-based detection rules against process data, so that I can identify suspicious patterns and behaviors using flexible queries.

Status: Implemented, with one exception: while no collector has registered a schema, a rule containing a subquery loads and waits deferred; it is refused once a catalog exists (R3.2)

Rules currently read one table, so joins are refused at load, and rejected rules (R3.5) are not written to the audit ledger.

See the [SQL dialect reference](technical/sql-dialect-reference.md).

#### Acceptance Criteria

- **R3.1** WHEN loading detection rules THEN the system SHALL parse and validate SQL queries using AST validation (`sqlparser`) to prevent injection attacks
- **R3.2** WHEN validating SQL THEN the system SHALL only allow a single `SELECT` statement whose function calls are on the allowlist (`hex`, `instr`, `length`, `like`, `match`, `regexp`, `unhex`), and SHALL refuse subqueries, aggregates, `GROUP BY` and `HAVING` (aggregation is refused until windowed aggregation ships)
- **R3.3** WHEN executing queries THEN the system SHALL execute only the derived, load-time-validated query representation against a read-only view of the event store; the original rule text SHALL never reach the execution layer
- **R3.4** WHEN a detection rule executes THEN the system SHALL complete within 30 seconds or time out with appropriate logging
- **R3.5** WHEN SQL contains forbidden constructs THEN the system SHALL reject the query and log the attempt for audit purposes

### Requirement 4

**User Story:** As a SOC analyst, I want to receive structured alerts when suspicious activity is detected, so that I can respond quickly to potential threats.

Status: Implemented

The deduplication window of R4.4 is configurable, but the key format is fixed.

#### Acceptance Criteria

- **R4.1** WHEN a detection rule matches suspicious activity THEN the system SHALL generate an alert with timestamp, severity, `rule_id`, title, and description
- **R4.2** WHEN generating alerts THEN the system SHALL include affected process details including PID, name, and executable path
- **R4.3** WHEN creating alerts THEN the system SHALL support four severity levels: low, medium, high, and critical
- **R4.4** WHEN multiple similar alerts occur THEN the system SHALL implement deduplication using configurable keys
- **R4.5** WHEN alerts are generated THEN the system SHALL store them in the database with delivery tracking information

### Requirement 5

**User Story:** As a security operations team member, I want alerts delivered through multiple channels with reliability guarantees, so that critical threats are not missed due to delivery failures.

Status: Implemented

See [alert delivery](technical/alert-delivery.md).

#### Acceptance Criteria

- **R5.1** WHEN delivering alerts THEN the system SHALL support multiple sinks including stdout, syslog, webhook, email, and file output
- **R5.2** WHEN alert delivery fails THEN the system SHALL implement a circuit breaker with configurable failure thresholds
- **R5.3** WHEN delivery fails repeatedly THEN the system SHALL retry with exponential backoff up to a configurable number of attempts (default 3) with a maximum delay of 60 seconds
- **R5.4** WHEN alerts cannot be delivered THEN the system SHALL store them in a dead letter queue for later processing
- **R5.5** WHEN delivering to multiple sinks THEN the system SHALL process them in parallel without blocking other deliveries
- **R5.6** WHEN alerts are generated THEN the system SHALL store them with one delivery row per configured sink in `alert_deliveries` and SHALL publish the masked projection to the embedded `daemoneye-eventbus` broker on the `events.alert.new` topic as fan-out; sink workers SHALL deliver from the stored rows, never from the broker, so that delivery survives a broker drop (ADR-0015)

### Requirement 6

**User Story:** As a system administrator, I want the monitoring system to operate with minimal privileges, so that the security risk is minimized.

Status: Planned (#103)

procmond only detects its privileges today. The agent refuses to start as root or elevated, which is built; the root watchdog that is to launch it on Unix is not (#193, [ADR-0019](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0019-the-agent-refuses-root-and-a-watchdog-launches-it.md)). On Unix the CLI refuses root; on Windows it has no such check.

#### Acceptance Criteria

- **R6.1** WHEN starting procmond THEN the system SHALL request only the minimal privileges required for process enumeration
- **R6.2** WHEN enhanced access is configured THEN the system SHALL optionally request platform-specific privileges (`CAP_SYS_PTRACE` on Linux, `SeDebugPrivilege` on Windows)
- **R6.3** WHEN initialization completes THEN procmond SHALL drop all privileges except the declared minimum platform-specific set required for steady-state collection, logging the retained set for the audit trail
- **R6.4** WHEN operating post-initialization THEN `daemoneye-agent` and `daemoneye-cli` SHALL run as dedicated non-root users; procmond SHALL hold only its declared retained capability set
- **R6.5** WHEN privilege operations occur THEN the system SHALL log all privilege changes for audit trail

### Requirement 7

**User Story:** As a compliance officer, I want all security-relevant events recorded in a tamper-evident audit ledger, so that I can verify system integrity for forensic analysis.

Status: Implemented

The rule execution metadata, correlation IDs and source pointers of R7.7 and R7.8 are not built, the verify and export functions of R7.4 and R7.6 have no CLI command yet (#426), and only procmond running connected to the broker keeps a ledger.

Only procmond writes the ledger, so agent and CLI actions are not ledger entries (ADR-0016). The ledger is local evidence of alteration; it does not prove integrity against someone who can write both the ledger and its signing key.

#### Acceptance Criteria

- **R7.1** WHEN a collection cycle ends or procmond takes a security-relevant action THEN the system SHALL record each cycle's recorded events (one batch entry holding the WAL sequence range, count and a Merkle root over the events' hashes) and each action in an append-only audit ledger with monotonic sequence numbers
- **R7.2** WHEN creating audit entries THEN the system SHALL include timestamp, kind, payload hash, previous hash, and entry hash
- **R7.3** WHEN computing hashes THEN the system SHALL use BLAKE3
- **R7.4** WHEN verifying integrity THEN the system SHALL provide a chain verification function to detect tampering
- **R7.5** WHEN audit events are recorded THEN the system SHALL maintain proper ordering and millisecond-precision timestamps
- **R7.6** WHEN audit entries are committed THEN the system SHALL periodically produce Ed25519-signed checkpoints over the chain head, exportable for off-host anchoring, so that chain rewrites by a host-resident adversary are detectable for the history an off-host checkpoint covers
- **R7.7** WHEN detection rules execute THEN the system SHALL record execution metadata with correlation IDs, and generated alerts SHALL store pointers to the source data used in detection so that detection logic can be reconstructed
- **R7.8** WHEN recording execution metadata and correlation records THEN the system SHALL apply the project-wide field-masking policy (command-line arguments masked by default) to fields reproducing raw process event data

### Requirement 8

**User Story:** As an operator, I want a command-line interface to query historical data and manage the system, so that I can investigate incidents and maintain the monitoring system.

Status: Planned (#91)

Today's `daemoneye-cli` is a stub that has none of these commands and opens a database directly, contrary to R8.1.

#### Acceptance Criteria

- **R8.1** WHEN querying data THEN `daemoneye-cli` SHALL send user-provided SQL to `daemoneye-agent` over the local protobuf IPC and SHALL open neither the event store nor the audit ledger (ADR-0017); the agent SHALL run the query through the same validation and planner as detection rules (Requirement 3), with all user values bound as parameters rather than interpolated
- **R8.2** WHEN displaying results THEN the system SHALL support JSON, human-readable table, and CSV output formats
- **R8.3** WHEN managing rules THEN the CLI SHALL provide capabilities to list, validate, test, and import/export detection rules
- **R8.4** WHEN checking system health THEN the CLI SHALL display component status with color-coded indicators
- **R8.5** WHEN handling large datasets THEN the system SHALL support streaming and pagination for result sets

### Requirement 9

**User Story:** As a security architect, I want the system to operate offline without external dependencies, so that it can function in airgapped environments and during network outages.

Status: Planned (#420)

The detection pipeline has no network dependency today (R9.1–R9.3), while signed bundles (R9.4, R9.5) are not built.

#### Acceptance Criteria

- **R9.1** WHEN network connectivity is unavailable THEN all core functionality SHALL continue operating normally
- **R9.2** WHEN operating offline THEN process enumeration, detection rules, and database operations SHALL function without degradation
- **R9.3** WHEN the network fails during operation THEN alert delivery SHALL degrade gracefully with local sinks continuing to work
- **R9.4** WHEN distributing to airgapped systems THEN the system SHALL support bundle-based configuration and rule distribution
- **R9.5** WHEN importing bundles THEN the system SHALL verify the bundle's Ed25519 signature against configured trusted keys, reject unsigned or signature-invalid bundles, and apply valid bundles atomically with conflict resolution

### Requirement 10

**User Story:** As a DevOps engineer, I want the system to provide observability and health monitoring, so that I can maintain operational visibility and integrate with existing monitoring infrastructure.

Status: Planned (#60)

Components log through `tracing` and detection emits some tracing metrics today, but logs are not JSON, there is no metrics export, and the `health` command is part of the CLI work (#425).

#### Acceptance Criteria

- **R10.1** WHEN logging events THEN the system SHALL use structured JSON format with consistent field naming and configurable log levels
- **R10.2** WHEN exposing metrics THEN the system SHALL provide Prometheus-compatible metrics for collection rate, detection latency, and alert delivery through the local CLI/IPC path or a Prometheus textfile exporter; this repository has no HTTP metrics listener
- **R10.3** WHEN monitoring health THEN the system SHALL expose component-level health through `daemoneye-cli health` over the local IPC; this repository has no HTTP health endpoint
- **R10.4** WHEN tracking performance THEN the system SHALL embed performance metrics in log entries with correlation IDs
- **R10.5** WHEN integrating with monitoring systems THEN the system SHALL respect the `NO_COLOR` and `TERM=dumb` environment variables for console output
- **R10.6** WHEN the detection pipeline operates THEN the system SHALL emit metrics for rule evaluation latency and match rates, IPC message rates and queue depths, and redb write latency, and SHALL provide detailed execution plans on demand for rule debugging

### Requirement 11

**User Story:** As a system architect, I want a reusable collector-core framework that enables multiple collection components, so that I can extend monitoring capabilities across different domains while maintaining shared infrastructure.

Status: Implemented, except R11.4: the runtime does not call a source's `stop()` or `health_check()` and does not wait for tasks a source spawns

#### Acceptance Criteria

- **R11.1** WHEN creating collection components THEN the system SHALL provide a universal `EventSource` trait that abstracts collection methodology from operational infrastructure
- **R11.2** WHEN registering event sources THEN `collector-core` SHALL support multiple concurrent sources with unified event processing and `daemoneye-eventbus` communication
- **R11.3** WHEN handling different event types THEN the system SHALL support an extensible `CollectionEvent` enum covering process, network, filesystem, and performance domains
- **R11.4** WHEN managing component lifecycle THEN `collector-core` SHALL provide consistent start/stop, health checks, and graceful shutdown across all registered sources
- **R11.5** WHEN configuring components THEN the system SHALL share common configuration loading, validation, and environment handling across all collection types

### Requirement 12

**User Story:** As a platform developer, I want the collector-core framework to enable future monitoring components like network, filesystem, and performance monitoring, so that I can build behavioral analysis capabilities across them.

Status: Not built (post-v1.0)

`collector-core` already defines the network, filesystem and performance event variants, but no collector for those domains exists.

#### Acceptance Criteria

- **R12.1** WHEN implementing new collection components THEN the system SHALL provide shared IPC server logic, configuration management, and logging infrastructure through `collector-core`
- **R12.2** WHEN developing network monitoring THEN the `collector-core` SDK SHALL expose the `NetworkEvent` variant and `EventSource` trait surface such that a future network collector (connection tracking, traffic analysis, DNS monitoring) CAN be built without modifying existing components
- **R12.3** WHEN implementing filesystem monitoring THEN the `collector-core` SDK SHALL expose the `FilesystemEvent` variant and `EventSource` trait surface such that a future filesystem collector (file operations, access patterns, bulk operation detection) CAN be built without modifying existing components
- **R12.4** WHEN adding performance monitoring THEN the `collector-core` SDK SHALL expose the `PerformanceEvent` variant and `EventSource` trait surface such that a future performance collector (resource utilization, system metrics, anomaly detection) CAN be built without modifying existing components
- **R12.5** WHEN correlating multi-domain events THEN `daemoneye-agent` SHALL receive unified event streams from multiple collection components for behavioral analysis

### Requirement 13

**User Story:** As a system architect, I want the collector-core framework to be a public foundation that out-of-tree collectors can build on, so that extensions use the same operational base as the collectors in this repository.

Status: Implemented

Commercial tiers extend this foundation, are sold separately and are not in this repository.

#### Acceptance Criteria

- **R13.1** WHEN managing licensing THEN `collector-core` SHALL remain Apache-2.0 licensed while enabling proprietary `EventSource` implementations
- **R13.2** WHEN defining the `collector-core` public API THEN the API SHALL NOT require types defined outside this repository
- **R13.3** WHEN extending capabilities THEN the system SHALL support capability negotiation that indicates available monitoring features without exposing implementation details
- **R13.4** WHEN verifying extensibility THEN capability negotiation SHALL be exercised by conformance tests using a mock out-of-tree `EventSource` implementation

### Requirement 14

**User Story:** As a system architect, I want the daemoneye-eventbus message broker to carry events between components, so that one layer serves multi-process communication.

Status: Implemented

The agent starts the broker with transport authentication turned off, so R14.6 is not met: collectors are token-checked at registration and the socket is owner-only, but connections are not mutually authenticated.

#### Acceptance Criteria

- **R14.1** WHEN migrating event bus infrastructure THEN the system SHALL replace crossbeam channels with the `daemoneye-eventbus` crate for inter-component communication
- **R14.2** WHEN implementing `daemoneye-eventbus` integration THEN the system SHALL support embedded broker deployment within `daemoneye-agent`
- **R14.3** WHEN establishing message broker capabilities THEN the system SHALL provide pub/sub patterns for event distribution and RPC patterns for control messages
- **R14.4** WHEN the migration is complete THEN end-to-end event delivery through the broker SHALL meet the existing performance budgets (alert latency < 100ms per rule, sustained CPU < 5%) with no regression versus the recorded pre-migration baseline
- **R14.5** WHEN operating the message broker THEN the system SHALL support in-process channels, Unix domain sockets, and Windows named pipes; there is no TCP transport, and any future one SHALL be opt-in and disabled by default
- **R14.6** WHEN establishing message broker connections THEN the system SHALL require mutual authentication between broker and collectors (authentication enabled by default), with the credential distributed out-of-band at collector spawn
- **R14.7** WHEN the `daemoneye-eventbus` in-process transport meets the Requirement 14 performance criteria THEN the legacy crossbeam event-distribution path SHALL be removed (no dual-bus end state)

### Requirement 15

**User Story:** As a security operations engineer, I want the daemoneye-eventbus message broker to coordinate between multiple collector processes and the agent, so that I can scale monitoring capabilities across different domains while maintaining centralized control.

Status: Not built (post-v1.0)

Lifecycle and health RPC for procmond already exist. On Unix the agent refuses start, stop and restart (ADR-0019), and the watchdog that is to do them is not built (#193).

#### Acceptance Criteria

- **R15.1** WHEN coordinating multiple collectors THEN the message broker SHALL route events between procmond, future netmond, fsmond, and perfmond processes via pub/sub topics
- **R15.2** WHEN managing collector lifecycle THEN the system SHALL start and stop collector processes through `daemoneye-agent` on Windows and through a root watchdog on Unix (ADR-0019), and `daemoneye-agent` SHALL monitor collectors using RPC calls through the message broker
- **R15.3** WHEN distributing detection tasks THEN the system SHALL publish tasks to appropriate collector topics based on capability negotiation
- **R15.4** WHEN aggregating results THEN collectors SHALL publish events to domain-specific topics (`events.process.*`, `events.network.*`, and so on) for agent consumption
- **R15.5** WHEN handling control messages THEN the system SHALL use RPC patterns for health checks, configuration updates, and graceful shutdown coordination
- **R15.6** WHEN a detection task requires capabilities that no registered collector advertises THEN the system SHALL fail the rule's evaluation with a logged, operator-visible error surfaced via CLI rule/health status rather than silently dropping the task

### Requirement 16

**User Story:** As a platform developer, I want the daemoneye-eventbus message broker to support additional monitoring and triggered collectors, so that I can add behavioral analysis capabilities with little integration work.

Status: Not built (post-v1.0)

#### Acceptance Criteria

- **R16.1** WHEN adding new monitoring collectors THEN the `daemoneye-eventbus` broker SHALL provide standardized pub/sub patterns for integration without modifying existing components
- **R16.2** WHEN implementing triggered collectors THEN the system SHALL support event-driven activation where monitoring events automatically trigger specialized analysis collectors (illustrative examples: YARA, PE analysis, memory inspection; these are not core-monitoring deliverables)
- **R16.3** WHEN coordinating multiple collector types THEN the `daemoneye-eventbus` broker SHALL enable workflows where one collector's results can trigger cascading analysis by other collectors
- **R16.4** WHEN the system starts THEN static monitor collectors (for example procmond) SHALL be registered from configuration; dynamic runtime registration of triggerable analysis collectors is a future extension and SHALL NOT be required for core monitoring
- **R16.5** WHEN managing collector dependencies THEN the system SHALL provide topic-based coordination that allows collectors to subscribe to relevant event streams and publish results for downstream processing

### Requirement 17

**User Story:** As a security analyst, I want to write detection rules in SQL, so that I can use my existing query skills without learning a proprietary rule language.

Status: Implemented, with the same deferred-load exception for subqueries as Requirement 3 (R17.3)

See the [SQL dialect reference](technical/sql-dialect-reference.md).

#### Acceptance Criteria

- **R17.1** WHEN writing detection rules THEN the system SHALL accept restricted SQL `SELECT` statements parsed with the `sqlparser` `GenericDialect` (ADR-0018); the `AUTO JOIN` and `WHEN` extensions (Requirement 22) are post-v1.0 and are not standard SQL
- **R17.2** WHEN parsing SQL THEN the system SHALL use the `sqlparser` crate for AST generation and load-time validation (Requirement 3)
- **R17.3** WHEN validating queries THEN the system SHALL only allow the seven approved functions (`hex`, `instr`, `length`, `like`, `match`, `regexp`, `unhex`) and SHALL refuse subqueries, aggregates, `GROUP BY` and `HAVING`
- **R17.4** WHEN SQL contains forbidden constructs THEN the system SHALL reject the query with detailed error messages and log the attempt for audit purposes
- **R17.5** WHEN rules reference tables THEN the system SHALL validate references against the collector schema catalog (Requirement 19)
- **R17.6** WHEN rules contain `REGEXP` operators THEN the system SHALL compile patterns at rule load time with the linear-time Rust `regex` crate under compile-time size and complexity limits, rejecting backreferences and lookaround, and SHALL cache compiled patterns keyed by the full pattern string with LRU eviction. The limits are a 256 KiB compiled-program limit, a 256 KiB DFA cache limit and a 64-entry pattern cache. They do not bound resident memory: the crate treats the program limit as approximate, and pooled DFA caches are retained and grow with concurrent searching
- **R17.7** WHEN monitoring regex performance THEN the system SHALL track compilation time, execution time, and cache hit rates, and SHALL disable a rule whose pattern exceeds the latency threshold (default 10ms), checked between record batches (ADR-0011)

### Requirement 18

**User Story:** As a detection engineer, I want simple operations pushed to collectors automatically, so that I get maximum performance without manual optimization.

Status: Implemented

The planner, task protocol, conformance vectors, renewal and collector-side evaluator exist, but the procmond binary does not accept pushed tasks (#63).

#### Acceptance Criteria

- **R18.1** WHEN analyzing a rule's AST THEN the system SHALL identify pushdown-eligible predicates (equality, inequality, `IN`, `LIKE`, `REGEXP`) and projections
- **R18.2** WHEN generating collection tasks THEN the system SHALL push projections and eligible predicates to collectors as protobuf `DetectionTask`s
- **R18.3** WHEN collectors cannot handle predicates THEN the system SHALL execute them in the agent-side execution engine (Requirement 20), falling back gracefully
- **R18.4** WHEN pushing predicates THEN pushed-down evaluation SHALL be semantically equivalent to the agent's reference evaluation; collectors SHALL pass a conformance vector per advertised pushdown operation, and unverified operations SHALL execute agent-side
- **R18.5** WHEN pushdown tasks are active THEN the agent SHALL renew tasks before TTL expiry for as long as their rule is enabled, and SHALL re-issue the active task set when a collector (re)registers

### Requirement 19

**User Story:** As a system architect, I want collectors to advertise their schemas and capabilities, so that the query planner can make sound pushdown decisions.

Status: Implemented on the agent side. `procmond` sends no schema descriptor yet, because its registration is not sent (#436), so R19.1 is unmet for the built-in collector

Showing unhealthy rules to an operator (R19.4) depends on the CLI (#91).

#### Acceptance Criteria

- **R19.1** WHEN collectors start THEN they SHALL register schema descriptors (table definitions, column types, supported pushdown operations); v1.0 uses static startup registration, and dynamic hot-updates are a future extension
- **R19.2** WHEN accepting a registration THEN the agent SHALL authenticate the collector identity (socket peer credentials or pre-shared spawn token) and SHALL reject unauthenticated registrations
- **R19.3** WHEN planning queries THEN the agent SHALL validate table references against the current catalog and provide clear error messages for unsupported operations
- **R19.4** WHEN a collector's schema descriptor changes (upgrade or restart) THEN the system SHALL re-validate and re-plan all enabled rules referencing affected tables; rules that no longer validate SHALL be marked unhealthy and surfaced to operators

### Requirement 20

**User Story:** As a performance engineer, I want queries executed efficiently over redb with bounded resources, so that large datasets cannot exhaust memory or silently degrade detection.

Status: Implemented

Joins and windowed aggregation (R20.2, R20.5, R20.6) are not built, completeness markers are not yet visible through `daemoneye-cli` (#91), time bucket width is fixed (R20.4), and collectors do not filter with pushed predicates yet (R20.7, #63).

See the [query pipeline](technical/query-pipeline.md).

#### Acceptance Criteria

- **R20.1** WHEN executing derived queries THEN the system SHALL use Apache DataFusion over redb-backed per-collector `TableProvider` implementations (ADR-0006); the original rule text SHALL never reach the execution layer (Requirement 3)
- **R20.2** WHEN executing joins and aggregations THEN the system SHALL enforce bounded memory through the query engine's memory manager with configurable cardinality caps, and aggregations SHALL require explicit time windows
- **R20.3** WHEN operations exceed limits or inputs are unavailable THEN the system SHALL emit partial results with diagnostics, and any alert or rule evaluation produced under degraded conditions SHALL carry an explicit completeness marker visible via `daemoneye-cli`, distinguishing "no match" from "could not fully evaluate"
- **R20.4** WHEN storing events THEN the system SHALL partition by time with configurable bucket sizes, use fixed-width keys, and maintain multimap secondary indexes
- **R20.5** WHEN replayed or late events arrive THEN aggregation state SHALL deduplicate by (`task_id`, `seq_no`), apply a configurable late-event grace period after window close, and count later arrivals as late-discarded in metrics
- **R20.6** WHEN correlating across sources THEN the system SHALL use a time-stable process identity (PID plus start time, or a process UUID), constraining joins on recyclable keys to the process lifetime window
- **R20.7** WHEN evaluating rules THEN pushdown predicates SHALL stream-filter at collectors and full rule evaluation SHALL run per collection cycle against the event store; event-to-alert latency SHALL NOT exceed one scan interval plus the 100ms per-rule budget

### Requirement 21

**User Story:** As a reliability engineer, I want error handling and recovery in the detection pipeline, so that the system remains operational despite collector failures or data corruption.

Status: Implemented

A corrupt frame is rejected by its CRC32 check but no retransmission is requested (R21.3), shed events are not counted as their own completeness reason (R21.4), and event bus subscriber queues are not yet bounded (#194).

#### Acceptance Criteria

- **R21.1** WHEN collectors disconnect THEN the system SHALL mark affected tables as unavailable, continue with remaining sources, and surface the degradation per Requirement 20
- **R21.2** WHEN schema mismatches occur THEN the system SHALL request updated descriptors and reconcile differences per Requirement 19
- **R21.3** WHEN data corruption is detected THEN the system SHALL validate checksums and request retransmission
- **R21.4** WHEN rate limits are exceeded THEN the system SHALL apply backpressure and throttle collection requests, counting shed events toward the Requirement 20 completeness markers
- **R21.5** WHEN recovery is needed THEN the system SHALL replay missed events from the last known good sequence numbers

### Requirement 22

**User Story:** As a security operator, I want automatic correlation between related data sources through JOIN triggers, so that I get deeper analysis without complex rule authoring.

Status: Not built (post-v1.0)

This depends on a second collector existing, and joins are refused at rule load today.

#### Acceptance Criteria

- **R22.1** WHEN SQL contains plain JOINs THEN the system SHALL execute them over stored data (Requirement 20); `AUTO JOIN` syntax SHALL be the explicit opt-in path that triggers live collection of the joined source
- **R22.2** WHEN conditional auto-JOINs (`WHEN` clauses) are specified THEN the system SHALL collect only when trigger conditions are met
- **R22.3** WHEN parsing `AUTO JOIN` or `WHEN` constructs THEN they SHALL pass the same AST validation as standard SQL (Requirement 3) before activation
- **R22.4** WHEN `AUTO JOIN` triggers collection THEN the system SHALL enforce a configurable per-rule trigger budget, surfacing budget exhaustion as degraded detection
- **R22.5** WHEN auto-JOIN collection fails THEN the system SHALL continue with available data, log the failure, and mark results degraded

### Requirement 23

**User Story:** As a threat hunter, I want pattern matching (YARA, eBPF) integrated with SQL-based rules, so that I can combine behavioral analysis with signature-based detection.

Status: Not built (post-v1.0)

The security constraints in R23.2 and R23.3 are binding whenever this is built.

#### Acceptance Criteria

- **R23.1** WHEN rules require YARA analysis THEN the system SHALL trigger YARA collectors and make results queryable via SQL
- **R23.2** WHEN supplemental rule data contains YARA rules THEN they SHALL originate from signed rule packs, with configurable maximum rule size and compilation timeout enforced at the agent before transmission
- **R23.3** WHEN supplemental rule data contains eBPF programs THEN the system SHALL verify an Ed25519 signature on the bytecode against operator-provisioned keys before delivery to any collector and SHALL reject unsigned or unverifiable programs
- **R23.4** WHEN specialty analysis fails THEN the system SHALL continue with available data sources, marking results degraded per Requirement 20

### Requirement 24

**User Story:** As a security architect, I want the detection pipeline to operate as a reactive system, so that initial detections can trigger deeper analysis.

Status: Not built (post-v1.0)

R24.1 is the exception to the tier, a v1.0 host-side trace primitive, and no `TraceCommand` exists yet.

#### Acceptance Criteria

- **R24.1** WHEN a detection rule matches THEN the system MAY emit a scoped `TraceCommand` targeting the matching process and its descendants (host-side primitive only; hunt orchestration is not part of this repository)
- **R24.2** WHEN cascading analysis is implemented THEN trigger evaluation and re-evaluation SHALL use bounded, deduplicated analysis queues with priority ordering, never an unbounded queue
- **R24.3** WHEN analysis chains form THEN circuit breakers SHALL enforce a configurable maximum cascade depth (default: 5), detect cycles via correlation-id lineage, reject statically detectable trigger cycles at rule load time, and surface breaker activations as degraded-detection events

## Resolved Questions

Decided at the 2026-06-09 design review.

- **Executable hash algorithms:** SHA-256 is the exact identity hash, because threat intelligence sources key on it. ssdeep fuzzy hashing detects substantial change. BLAKE3 is the audit ledger hash. See R2.7.
- **procmond steady-state privilege model:** procmond is the only elevated collector (on Unix the planned watchdog also runs as root, ADR-0019) and retains only the minimum platform-specific capability set needed for collection (for example `CAP_DAC_READ_SEARCH` or `CAP_SYS_PTRACE` on Linux when enhanced access is configured, `SeDebugPrivilege` on Windows). It drops everything else after initialization and logs the retained set. The agent and CLI run as dedicated non-root users. See R6.3 and R6.4.
- **Host-side hunt primitives:** this repository owns `TraceCommand` intake, focused capture stamped with a trace ID, and RBAC-gated local trace initiation. Their interface contracts are not yet specified.
- **Alert flow and the event bus:** alerts are stored with their delivery rows, sink workers deliver from the rows, and the broker publication is fan-out only. See R5.6 and ADR-0015.
- **Detection engine scope:** v1.0 uses a static schema catalog (R19). DataFusion owns execution strategy (ADR-0006). YARA and eBPF integration (R23) and the reactive cascade (R24) are post-v1.0.
- **AUTO JOIN:** `AUTO JOIN` and `WHEN` are DaemonEye dialect extensions, not standard SQL, deferred with multi-collector support (R22).
- **Rule evaluation model:** pushdown predicates filter at collectors, the agent evaluates full rules once per collection cycle, and event-to-alert latency is at most one scan interval plus 100ms per rule (R20.7).
- **Sigma interoperability:** v1.0 accepts SQL rules only. A Sigma-to-SQL import converter is a post-v1.0 candidate (ADR-0018).
