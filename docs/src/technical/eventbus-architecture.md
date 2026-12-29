# EventBus Architecture

## Overview

The daemoneye-eventbus provides a local cross-platform IPC pub/sub messaging system designed specifically for multi-collector coordination within a single DaemonEye system. It enables collectors to communicate with the daemoneye-agent on the same host through a hierarchical topic structure with support for workflow tracking and forensic analysis.

**Scope**: The EventBus is designed for local IPC communication only. All collectors and the agent must run on the same system. For multi-system deployments, each system runs its own independent EventBus broker within its daemoneye-agent instance.

## Key Features

- **Cross-platform transport**: Unix domain sockets (Linux/macOS) and named pipes (Windows)
- **Hierarchical topics**: Up to five-level topic structure with wildcard matching
- **Correlation metadata**: Track events across multi-collector workflows
- **Embedded broker**: Runs within daemoneye-agent orchestrator
- **Access control**: Transport clients may subscribe to public topics only
- **High performance**: 10,000+ messages/second throughput, sub-millisecond latency

## Topic Hierarchy

### Event Topics (Data Flow)

Event topics name the data monitoring collectors emit. The agent does not receive process rows for detection over these topics; it requests them from procmond by RPC.

#### Process Events (`events.process.*`)

| Topic                      | Description                                  | Publisher |
| -------------------------- | -------------------------------------------- | --------- |
| `events.process.lifecycle` | Process start, stop, exit events             | procmond  |
| `events.process.metadata`  | Process metadata updates (CPU, memory)       | procmond  |
| `events.process.tree`      | Parent-child relationship changes            | procmond  |
| `events.process.integrity` | Hash verification and integrity checks       | procmond  |
| `events.process.anomaly`   | Behavioral anomalies and suspicious patterns | procmond  |
| `events.process.batch`     | Bulk process enumeration results             | procmond  |

**Wildcard Pattern**: `events.process.#` - Subscribe to all process events

#### Future Extensions

- `events.network.*` - Network monitoring events (netmond)
- `events.filesystem.*` - Filesystem monitoring events (fsmond)
- `events.performance.*` - Performance monitoring events (perfmond)

### Control Topics (Management Flow)

Control topics manage collector lifecycle, configuration, and health monitoring.

#### Collector Management (`control.collector.*`)

| Topic                            | Description                             | Publisher       |
| -------------------------------- | --------------------------------------- | --------------- |
| `control.collector.lifecycle`    | Start, stop, restart operations         | daemoneye-agent |
| `control.collector.config`       | Configuration updates and reloads       | daemoneye-agent |
| `control.collector.task`         | Task assignment and distribution        | daemoneye-agent |
| `control.collector.registration` | Collector registration and capabilities | collectors      |

**Wildcard Pattern**: `control.collector.#` - Subscribe to all collector control messages

#### Agent Orchestration (`control.agent.*`)

| Topic                         | Description                    | Publisher       |
| ----------------------------- | ------------------------------ | --------------- |
| `control.agent.orchestration` | Agent coordination messages    | daemoneye-agent |
| `control.agent.policy`        | Policy updates and enforcement | daemoneye-agent |

#### Health Monitoring (`control.health.*`)

| Topic                        | Description                     | Publisher      |
| ---------------------------- | ------------------------------- | -------------- |
| `control.health.heartbeat`   | Liveness check heartbeats       | All components |
| `control.health.status`      | Component status updates        | All components |
| `control.health.diagnostics` | Diagnostic information exchange | All components |

**Wildcard Pattern**: `control.health.#` - Subscribe to all health messages

### Other Topics

Status: Implemented

| Topic                                                    | Use                                             |
| -------------------------------------------------------- | ----------------------------------------------- |
| `events.alert.new`                                       | Masked alert projection, published by the agent |
| `control.collector.task.{collector_type}.{collector_id}` | Task delivery to one collector                  |
| `control.collector.{collector_id}`                       | RPC requests to one collector                   |
| `control.collector.config.{collector_id}`                | Configuration RPC                               |
| `control.health.heartbeat.{collector_id}`                | Per-collector heartbeat                         |
| `control.shutdown`, `control.shutdown.{collector_id}`    | Shutdown coordination                           |
| `control.rpc.response.{client_id}`                       | RPC replies                                     |

The tables above list topics the code defines; not every one has a publisher. procmond publishes process changes on `events.process.start`, `events.process.stop` and `events.process.modify`.

## Wildcard Matching

A transport client is refused patterns such as `events.process.#`, `control.collector.#` and `control.health.#` (see [Access Control](#access-control)); they work for in-process subscribers only.

Topic patterns have two wildcards, `+` and `#`. `*` is not a topic wildcard. `daemoneye-eventbus/tests/pattern_truth_table.rs` pins the matching behavior.

### Single-level Wildcard (`+`)

Matches exactly one segment:

```rust,ignore
// Subscribe to lifecycle events from all collector types
let pattern = "events.+.lifecycle";
// Matches: events.process.lifecycle, events.network.lifecycle
// Does not match: events.process.metadata
```

### Multi-level Wildcard (`#`)

Matches zero or more segments (must be at the end):

```rust,ignore
// Subscribe to all process events
let pattern = "events.process.#";
// Matches: events.process.lifecycle, events.process.metadata, events.process.tree

// Subscribe to all control messages
let pattern = "control.#";
// Matches: control.collector.lifecycle, control.health.heartbeat
```

## Correlation Metadata

The EventBus supports comprehensive correlation tracking for multi-collector workflows and forensic analysis.

### Basic Correlation

```rust,ignore
use daemoneye_eventbus::CorrelationMetadata;

// Create correlation metadata
let metadata = CorrelationMetadata::new("workflow-123".to_string())
    .with_stage("collection".to_string())
    .with_tag("source".to_string(), "procmond".to_string());
```

### Hierarchical Correlation

Track events across multiple stages of analysis:

```rust,ignore
// Root correlation for entire workflow
let root_metadata = CorrelationMetadata::new("threat-analysis-001".to_string())
    .with_stage("detection".to_string())
    .with_tag("workflow".to_string(), "suspicious_process_analysis".to_string());

// Collection stage
let collection_metadata = root_metadata.create_child("collection-001".to_string())
    .with_stage("collection".to_string());

// Analysis stage
let analysis_metadata = collection_metadata.create_child("analysis-001".to_string())
    .with_stage("analysis".to_string());

// Alert generation stage
let alert_metadata = analysis_metadata.create_child("alert-001".to_string())
    .with_stage("alerting".to_string());
```

Subscriptions cannot filter by correlation stage or tags: the broker ignores `EventSubscription::correlation_filter`. Filter on the topic pattern.

### Use Cases

#### Multi-Collector Workflows (Local System)

Track events across multiple collectors in a cascading analysis workflow on the same system:

```rust,ignore
// Root correlation for entire local workflow
let root_correlation = CorrelationMetadata::new("workflow-id".to_string())
    .with_stage("detection".to_string())
    .with_tag("workflow".to_string(), "suspicious_process_analysis".to_string())
    .with_tag("host".to_string(), "localhost".to_string());

// Process collection stage (procmond)
let collection_correlation = root_correlation.create_child("collection-id".to_string())
    .with_stage("collection".to_string());

// Binary analysis stage (local analyzer)
let analysis_correlation = collection_correlation.create_child("analysis-id".to_string())
    .with_stage("analysis".to_string());

// Alert generation stage (daemoneye-agent)
let alert_correlation = analysis_correlation.create_child("alert-id".to_string())
    .with_stage("alerting".to_string());
```

#### Forensic Investigation Tracking (Local System)

Track all events related to a security investigation on a single host:

```rust,ignore
let investigation_id = "incident-2024-001";
let forensic_metadata = CorrelationMetadata::new(investigation_id.to_string())
    .with_stage("forensic_analysis".to_string())
    .with_tag("investigation_id".to_string(), investigation_id.to_string())
    .with_tag("analyst".to_string(), "security_team".to_string())
    .with_tag("severity".to_string(), "critical".to_string())
    .with_tag("incident_type".to_string(), "malware_detection".to_string())
    .with_tag("host".to_string(), "compromised-server-01".to_string());
```

#### Local Workflow Tracing

Track events across local collector components on a single system:

```rust,ignore
let trace_metadata = CorrelationMetadata::new("trace-id".to_string())
    .with_stage("local_collection".to_string())
    .with_tag("component".to_string(), "procmond".to_string())
    .with_tag("host".to_string(), "server-01".to_string())
    .with_tag("collector_type".to_string(), "process_monitor".to_string());
```

## Access Control

Status: Implemented

`DaemoneyeBroker::subscribe_client` accepts a transport client's pattern only if public topics cover everything it can match and it overlaps no restricted topic. Anything else returns `AccessDenied`, so a transport client cannot subscribe to `events.alert.new`. The public topics are `control.health.+`, `events.+.anomaly` and `events.+.security`.

In-process subscriptions are not checked. Publishing is not checked against the topic registry, so the Publisher column above records intent, not an enforced rule.

The transport restricts its socket directory to mode `0700` and the socket to `0600` on Unix. The broker can require a per-client token, but the agent starts it with authentication off.

## Delivery, Loss and Recovery

Status: Implemented

The broker keeps nothing on disk. Delivery is at most once: a message published with no matching subscriber is dropped, and subscriptions do not survive a broker restart. Payloads are limited to 1 MiB.

procmond records each event in its write-ahead log before publishing. While disconnected it buffers up to 10 MB; an event that does not fit stays in the log only. It reconnects with backoff and replays the log. "Published" means the socket write succeeded; the broker sends no acknowledgement.

A gap in a collector's sequence numbers, as seen by the agent's ingest writer, marks the evaluation `Degraded` ([Completeness reasons](core-monitoring.md#completeness-reasons)).

## RPC

Status: Implemented

RPC requests and responses are postcard-encoded and travel over the broker. `CollectorOperation` includes registration, start, stop, restart, health check, configuration update, capabilities, shutdown and task execution. The base service rejects task execution.

`daemoneye_eventbus::task_distribution::TaskDistributor` is library code that no DaemonEye binary uses.

## Embedded Broker

The daemoneye-agent runs an embedded EventBus broker that:

### Broker Responsibilities

- **Topic Management**: Manages topic subscriptions and message routing
- **Access Control**: Limits transport subscriptions to public topics
- **Correlation Tracking**: Tracks correlation metadata for workflow coordination
- **Statistics**: Provides message statistics and health monitoring
- **Connection Management**: Manages client connections and reconnection

### Broker Configuration

The agent reads a `broker` section from its configuration; `socket_path` sets the socket the broker listens on.

```yaml
broker:
  socket_path: /run/daemoneye/eventbus.sock
```

The default is `daemoneye-eventbus.sock` in the agent's data directory, or `\\.\pipe\daemoneye-eventbus` on Windows. Unix paths are limited to 107 bytes.

### Broker Statistics

The broker tracks the following statistics:

- Messages published per topic
- Messages delivered per subscriber
- Active subscribers per topic
- Message delivery latency
- Connection count and status

## Performance Characteristics

### Throughput

- **Message Rate**: 10,000+ messages per second
- **Concurrent Subscribers**: 100+ subscribers per topic
- **Message Size**: Up to 1MB per message

### Latency

- **Local IPC**: \<1ms p99 for local IPC. A dedicated criterion benchmark in `benches/ipc_performance.rs` measures latency, but it is not run automatically in CI due to inconsistency on shared GitHub runners. Manual runs on stable hardware typically measure p99 ≈ 20–40µs.
- **Message Routing**: < 100μs per message

### Resource Usage

- **Memory**: < 10MB per 1000 subscribers
- **CPU**: < 1% for message routing
- **Disk**: No persistent storage (in-memory only)

## Security Considerations

### Transport Security

- **Unix Sockets**: File permissions 0600 (owner read/write only)
- **Named Pipes**: Appropriate Windows security descriptors
- **Process Isolation**: Each collector runs in separate process

### Message Security

- **Serialization**: Uses postcard for efficient binary protocol
- **Validation**: All incoming messages validated
- **Size Limits**: Enforce maximum message sizes (1MB default)

### Access Control

See [Access Control](#access-control).

## Integration Examples

### Publishing Events

```rust,ignore
use daemoneye_eventbus::{
    CollectionEvent, DaemoneyeEventBus, ProcessEvent, CorrelationMetadata,
};

// Create correlation metadata
let metadata = CorrelationMetadata::new("workflow-123".to_string())
    .with_stage("collection".to_string())
    .with_tag("source".to_string(), "procmond".to_string());

// Create process event
let event = CollectionEvent::Process(ProcessEvent {
    pid: 1234,
    name: "suspicious_process".to_string(),
    // ... other fields
});

// Publish with correlation metadata
event_bus.publish(event, metadata.correlation_id.clone()).await?;
```

### Subscribing to Events

```rust,ignore
use daemoneye_eventbus::{EventSubscription, SourceCaps};

// Create a subscription
let subscription = EventSubscription {
    subscriber_id: "forensic-analyzer".to_string(),
    capabilities: SourceCaps {
        event_types: vec!["process".to_string()],
        collectors: vec!["procmond".to_string()],
        max_priority: 5,
    },
    event_filter: None,
    correlation_filter: None,
    topic_patterns: Some(vec!["events.process.#".to_string()]),
    enable_wildcards: true,
    include_control: false,  // default: only receive Event messages
};

let mut receiver = event_bus.subscribe(subscription).await?;

// Receive events
while let Some(bus_event) = receiver.recv().await {
    println!("Received event: {:?}", bus_event);
}
```

To also receive control messages (lifecycle commands, task assignments):

```rust,ignore
let subscription = EventSubscription {
    subscriber_id: "agent-aware-collector".to_string(),
    // ... other fields
    topic_patterns: Some(vec!["control.collector.lifecycle".to_string()]),
    include_control: true,
    ..Default::default()
};

let (mut event_rx, mut control_rx) = event_bus.subscribe_with_control(subscription).await?;

// Receive events and control messages on parallel channels
loop {
    tokio::select! {
        Some(bus_event) = event_rx.recv() => {
            println!("Received event: {:?}", bus_event);
        }
        Some(control_msg) = control_rx.recv() => {
            println!("Received control message: {:?}", control_msg);
        }
        else => break,
    }
}
```

## Troubleshooting

### Common Issues

#### Connection Refused

**Symptom**: Cannot connect to EventBus broker

**Solution**:

1. Verify daemoneye-agent is running
2. Check socket path configuration
3. Verify file permissions on Unix socket

#### No Messages Received

**Symptom**: Subscriber not receiving messages

**Solution**:

1. Verify topic pattern matches published topics
2. Verify access control permissions

#### High Latency

**Symptom**: Message delivery is slow

**Solution**:

1. Check message buffer size configuration
2. Verify subscriber is processing messages quickly
3. Monitor broker statistics for bottlenecks

## Further Reading

- [EventBus API Reference](../../../daemoneye-eventbus/README.md)
