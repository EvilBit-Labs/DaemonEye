# DaemonEye EventBus

Topic-based publish/subscribe for DaemonEye, with an embedded broker that runs inside `daemoneye-agent`. It is local to one host: Unix domain sockets on Linux and macOS, named pipes on Windows.

> [!IMPORTANT]
> Messaging works inside the broker's own process. The broker does not yet read frames published by socket clients, and client subscriptions are not sent to it. See [EventBus Architecture](../docs/src/technical/eventbus-architecture.md).

## Usage

```rust,ignore
use daemoneye_eventbus::{
    CollectionEvent, DaemoneyeBroker, DaemoneyeEventBus, EventBus, ProcessEvent,
};
use std::collections::HashMap;
use std::time::SystemTime;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let broker = DaemoneyeBroker::new("/tmp/daemoneye-example/bus.sock").await?;
    let mut event_bus = DaemoneyeEventBus::from_broker(broker).await?;

    let event = ProcessEvent {
        pid: 1234,
        name: "example_process".to_string(),
        command_line: Some("example_process --arg".to_string()),
        executable_path: Some("/usr/bin/example_process".to_string()),
        ppid: Some(1000),
        start_time: Some(SystemTime::now()),
        metadata: HashMap::new(),
    };

    event_bus
        .publish(CollectionEvent::Process(event), "correlation-123".to_string())
        .await?;

    Ok(())
}
```

## Behavior

- Topics have up to five segments, for example `events.process.start` or `control.collector.task.{type}.{id}`.
- Patterns have two wildcards: `+` (one segment) and `#` (the rest, last only). `*` matches nothing.
- Messages are `postcard`-encoded, limited to 1 MiB, and delivered at most once.
- `CorrelationMetadata` groups related events. The broker ignores subscription correlation filters.

Topics, access control, delivery and RPC are described in [EventBus Architecture](../docs/src/technical/eventbus-architecture.md).

## Development

```bash
cargo test -p daemoneye-eventbus
cargo bench -p daemoneye-eventbus
```

## License

Apache 2.0. See the LICENSE file.
