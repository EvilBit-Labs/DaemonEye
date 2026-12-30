# EventBus Architecture

`daemoneye-eventbus` is a topic-based publish/subscribe library. `daemoneye-agent` embeds its broker, and the broker listens on a Unix domain socket (Linux, macOS) or a named pipe (Windows). It is local to one host. The wire format and endpoints are in [Inter-Process Communication](ipc.md).

## What Works Today

The in-process half of the bus is built. The socket half does not carry messages between processes.

| Path                                              | State                                                                                                                                                       |
| ------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Code inside the broker's process: publish         | Works                                                                                                                                                       |
| Code inside the broker's process: subscribe       | Works                                                                                                                                                       |
| Socket client: connect                            | Only in the first seconds after start on Unix ([#439](https://github.com/EvilBit-Labs/DaemonEye/issues/439)); see [Endpoints](ipc.md#endpoints) for Windows |
| Socket client: publish (events, heartbeats, RPC)  | The broker does not read it                                                                                                                                 |
| Socket client: subscribe                          | The request never leaves it                                                                                                                                 |
| Agent's collection request to `procmond` over RPC | Never reaches `procmond`                                                                                                                                    |

```mermaid
flowchart LR
    subgraph agent["daemoneye-agent"]
        AC[Agent code] <-->|publish, subscribe| B[Broker]
    end
    P[procmond] -.->|frames written, not read| B
```

### Socket clients

Status: Planned (#436)

- After the optional authentication frame, the broker reads from a client only while waiting for a health-check reply. It does not route published frames.
- `EventBusClient::subscribe` and `subscribe_with_control` record the patterns inside the client. Nothing is sent to the broker, so the broker holds no patterns for that client.
- A control message with no in-process subscriber is dropped before socket clients are considered. This includes the agent's `BeginMonitoring` broadcast.
- The broker health-checks each client after about 30 seconds by sending `PING` and expecting `PONG`. `EventBusClient` sends no `PONG`, so the broker drops the connection.

These points come from reading `broker.rs`, `client.rs` and `transport.rs`; they have not been observed in a running system.

## Topics

Status: Implemented

A topic has one to five dot-separated segments of ASCII lowercase letters, ASCII digits, `-` and `_`. The first segment is `events` or `control`. `system` and `debug` are reserved: `Topic::new` rejects them, so nothing can publish to them today.

The code defines the topics below. A definition does not mean that anything publishes on it.

| Topic                                                                                | Use                                             |
| ------------------------------------------------------------------------------------ | ----------------------------------------------- |
| `events.process.start`, `.stop`, `.modify`                                           | Process changes, sent by `procmond`             |
| `events.process.lifecycle`, `.metadata`, `.tree`, `.integrity`, `.anomaly`, `.batch` | Process event categories                        |
| `events.network.#`, `events.filesystem.#`, `events.performance.#`                    | Defined for collectors that do not exist        |
| `events.alert.new`                                                                   | Masked alert projection, published by the agent |
| `control.collector.lifecycle`, `.config`, `.task`, `.registration`                   | Collector management                            |
| `control.collector.task.{collector_type}.{collector_id}`                             | Task delivery to one collector                  |
| `control.collector.{collector_id}`                                                   | RPC requests to one collector                   |
| `control.collector.config.{collector_id}`                                            | Configuration RPC                               |
| `control.agent.orchestration`, `control.agent.policy`                                | Agent coordination                              |
| `control.health.heartbeat`, `.status`, `.diagnostics`                                | Health                                          |
| `control.health.heartbeat.{collector_id}`                                            | Per-collector heartbeat                         |
| `control.shutdown`, `control.shutdown.{collector_id}`                                | Shutdown coordination                           |
| `control.rpc.response.{client_id}`                                                   | RPC replies                                     |

The agent does not receive process rows for detection over these topics. It requests them by [RPC](#rpc).

## Wildcard Matching

Status: Implemented

Subscription patterns have two wildcards. `daemoneye-eventbus/tests/pattern_truth_table.rs` pins the matching behavior.

- `+` matches exactly one segment: `events.+.lifecycle` matches `events.process.lifecycle`, not `events.process.metadata`.
- `#` matches zero or more segments and must be last: `control.#` matches `control.health.heartbeat`.

`*` is not a wildcard. A pattern such as `events.process.*` is accepted without an error and matches no topic, because `*` is compared literally and is not a legal topic character.

## Correlation Metadata

Status: Implemented

`CorrelationMetadata` holds a correlation ID, parent and root IDs, a sequence number, a workflow stage, tags and a creation time. `create_child` keeps the root ID, stage and tags.

```rust,ignore
let root = CorrelationMetadata::new("workflow-123".to_string())
    .with_stage("collection".to_string())
    .with_tag("source".to_string(), "procmond".to_string());
let child = root.create_child("analysis-001".to_string());
```

Publishing carries only the correlation ID to subscribers, so stage and tags do not reach them. The broker ignores `EventSubscription::correlation_filter`. Filter on the topic pattern.

## Access Control

Status: Implemented

`DaemoneyeBroker::subscribe_client` accepts a pattern for a socket client only if public topics cover everything it can match and it overlaps no restricted topic, so `events.alert.new` is refused. The public topics are `control.health.+`, `events.+.anomaly` and `events.+.security`. No production code calls this method today, because socket clients send no subscription.

In-process subscriptions are not checked. Publishing is not checked against the topic registry.

On Unix the socket is `0600`, and a socket directory the transport creates is `0700`. The broker has a shared-token authentication option; the agent starts it with authentication off (#432).

## Delivery, Loss and Recovery

Status: Implemented

The broker keeps no messages on disk. Delivery is at most once: a message with no matching subscriber is dropped, and subscriptions do not survive a broker restart. Payloads are limited to 1 MiB.

`procmond` records each event in its write-ahead log before publishing. While disconnected it buffers up to 10 MB; an event that does not fit stays in the log only. It reconnects with backoff and replays the log. "Published" means the socket write succeeded. The broker sends no acknowledgement and, as described [above](#socket-clients), does not read the frame.

## RPC

Status: Implemented

RPC requests and responses are `postcard`-encoded. `CollectorOperation` covers register, deregister, start, stop, restart, health check, configuration update, capabilities, graceful and forced shutdown, pause, resume and task execution. Each request carries an absolute deadline; the service rejects an expired request and the client stops waiting at the deadline. The RPC client does not retry. The base service rejects task execution. A start request cannot set the launched program's environment, working directory or arguments, and a configuration update that names `binary_path`, `args`, `env` or `working_dir` is rejected with `LAUNCH_PARAMETER_REJECTED`.

### Collection over RPC

Status: Planned (#431)

The agent asks `procmond` for processes by sending `ExecuteTask` to `control.collector.procmond`. `procmond` does not receive it:

- its only bus subscription is `control.collector.lifecycle`;
- it constructs an `RpcServiceHandler` that nothing feeds;
- the broker does not route to socket clients in any case.

The agent's call therefore ends in a timeout. If the request were delivered, the handler would refuse `ExecuteTask` as unsupported.

`procmond`'s registration is also simulated: it reports success without sending a request.

## Embedded Broker

Status: Implemented

The agent reads `broker.socket_path` and listens there.

```yaml
broker:
  socket_path: /var/lib/daemoneye/agent/daemoneye-eventbus.sock
```

The default is `daemoneye-eventbus.sock` in the agent's data directory, or `\\.\pipe\daemoneye-eventbus` on Windows. For socket path limits see [Unix path length](ipc.md#unix-path-length). The broker's connection limit is 100, and accept attempts that time out are wrongly counted against it ([#439](https://github.com/EvilBit-Labs/DaemonEye/issues/439)); `broker.max_connections` and `broker.message_buffer_size` are not passed to it.

`DaemoneyeBroker::statistics` returns messages published, messages delivered, active subscribers, active topics and uptime.

## Process Manager

Status: Implemented

`CollectorProcessManager` starts, stops and restarts collector processes. The agent holds it on Windows only, where no code path starts a collector yet ([#443](https://github.com/EvilBit-Labs/DaemonEye/issues/443)); a Unix agent launches and stops nothing ([ADR-0019](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0019-the-agent-refuses-root-and-a-watchdog-launches-it.md)). The binary comes from the per-collector configuration or, if that path is empty, from the `collector_binaries` map; there is no search of default paths. Auto-restart needs both the global and the per-collector flag and stops at `max_restarts`. A graceful stop tries RPC first when a client is attached. Unix signals, including the forced kill, are compiled only with the crate's `freebsd` feature. Without it, a stop on Linux or macOS sends no signal: unless RPC shutdown succeeds, it waits for the timeout, returns a timeout error and leaves the process running. Pause and resume return an error on Windows and in builds without the `freebsd` feature.

## Library Code No Binary Uses

Status: Implemented

`task_distribution::TaskDistributor` picks a registered collector by operation, priority, capacity and heartbeat age, publishes to its task topic, and queues the task when none qualifies. `result_aggregation::ResultAggregator` subscribes with `*` patterns, so it would receive nothing from the broker.

`DaemoneyeEventBus::subscribe` also builds `*` patterns when a subscription gives no `topic_patterns`. Set `topic_patterns` explicitly.

## In-Process Example

A fragment, not a complete program: it assumes `event_bus` is a `DaemoneyeEventBus` built with `DaemoneyeEventBus::from_broker`, which starts the broker itself (pass it one that has not been started), and that something else publishes process events.

```rust,ignore
let subscription = EventSubscription {
    subscriber_id: "analyzer".to_string(),
    capabilities: SourceCaps {
        event_types: vec!["process".to_string()],
        collectors: vec![],
        max_priority: 5,
    },
    event_filter: None,
    correlation_filter: None,
    topic_patterns: Some(vec!["events.process.#".to_string()]),
    enable_wildcards: true,
    include_control: false,
};

let mut receiver = event_bus.subscribe(subscription).await?; // DaemoneyeEventBus
while let Some(bus_event) = receiver.recv().await {
    println!("{bus_event:?}");
}
```

## Performance

`daemoneye-eventbus/benches/` holds latency and throughput benchmarks. They are not run on pull requests.

## Further Reading

- [daemoneye-eventbus README](https://github.com/EvilBit-Labs/DaemonEye/blob/main/daemoneye-eventbus/README.md)
