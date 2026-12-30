# Inter-Process Communication

DaemonEye has two local transports with different wire formats. The event bus is the designed path for all traffic between `procmond` and `daemoneye-agent`; the broker does not yet read what a socket client sends, so nothing crosses it today ([#436](https://github.com/EvilBit-Labs/DaemonEye/issues/436)). A second transport, built on `interprocess` local sockets with protobuf frames, serves collectors built on `collector-core` and is the designed path for the CLI ([ADR-0017](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0017-the-cli-reaches-the-agent-over-ipc.md)). Neither opens a network port.

| Property      | Event bus                             | Protobuf transport                                      |
| ------------- | ------------------------------------- | ------------------------------------------------------- |
| Code          | `daemoneye-eventbus/src/transport.rs` | `daemoneye-lib/src/ipc/`, `collector-core/src/`         |
| Frame         | `u32` length, payload                 | `u32` length, `u32` CRC32C, payload (all little-endian) |
| Payload       | `postcard`                            | protobuf                                                |
| Checksum      | none                                  | CRC32C                                                  |
| Message limit | 1 MiB                                 | 1 MiB by default, configurable                          |

Both use Unix domain sockets on Unix and named pipes on Windows.

## Endpoints

Status: Implemented

| Listener                                    | Unix path                                          | Windows pipe                        |
| ------------------------------------------- | -------------------------------------------------- | ----------------------------------- |
| Agent event bus broker                      | `/var/lib/daemoneye/agent/daemoneye-eventbus.sock` | `\\.\pipe\daemoneye-eventbus`       |
| Agent CLI listener                          | `/var/lib/daemoneye/agent/agent-cli.sock`          | `\\.\pipe\daemoneye\agent-cli`      |
| `procmond` without a broker (standalone)    | `/var/run/daemoneye/procmond.sock`                 | `\\.\pipe\daemoneye\procmond`       |
| `collector-core` collector with no endpoint | `c<id>.sock` in a new temporary directory          | `\\.\pipe\daemoneye\collector-<id>` |

The broker path is set by `broker.socket_path`. `procmond` connects to the broker when `DAEMONEYE_BROKER_SOCKET` is set, and runs standalone when it is not. On Unix the variable is the socket path. On Windows its value is ignored and `procmond` dials `\\.\pipe\DaemonEye-broker`, which is not the agent's default pipe.

### Unix path length

Configuration validation rejects a broker socket path longer than 107 bytes (the Linux `sun_path` size less the trailing NUL), and also rejects NUL bytes and `..`. macOS allows only 104 bytes including the NUL, so on macOS a path of 104 to 107 bytes passes validation and then fails to bind. The protobuf transport does not check the length of a configured path. `collector-core` shortens its own generated path to `s.sock` when it reaches 100 bytes.

### Permissions

Both servers remove any existing socket file, bind, and set the socket to `0600`. A parent directory that does not exist is created and restricted to `0700`. For the broker path, the agent also refuses to start if an existing parent directory is a symlink or is group- or world-writable; it does not change that directory's mode. Neither transport sets a security descriptor on Windows named pipes.

## Event bus

Status: Implemented

`daemoneye-agent` embeds the broker. `procmond` connects to it and is designed to publish process events, register as a collector, send heartbeats and answer control requests over it. Today the broker does not read what a socket client sends (#436), so none of that reaches the agent; see [EventBus Architecture](eventbus-architecture.md). Messages are `postcard`-encoded Rust types. `daemoneye-lib/proto/eventbus.proto` is not compiled and is not the bus format. What is enforced:

- The socket is owner-only. The broker's own client authentication is off in the agent.
- A connected client may subscribe only to public topic patterns, and none that match the restricted alert topic.
- On Windows a collector's registration is accepted only with the spawn token the agent issued for it. The agent writes the token to an owner-only file when it spawns the collector and passes the path; nothing spawns one yet ([#443](https://github.com/EvilBit-Labs/DaemonEye/issues/443)). If the agent cannot open the token store, it refuses every registration. A `procmond` started by hand has no token. On Unix the agent spawns nothing and refuses every registration; admission is planned ([#193](https://github.com/EvilBit-Labs/DaemonEye/issues/193)).

A client reconnects with exponential backoff (default 10 attempts, 100 ms rising to 30 s, 5 s connect timeout). `procmond` uses 5 attempts and a 10 s connect timeout, and records events in its write-ahead log before publishing so they survive a disconnect. The broker accepts up to 100 connections.

## Protobuf transport

Status: Implemented

`InterprocessServer` reads a `DetectionTask`, calls one handler and writes a `DetectionResult`, repeating until the client disconnects. `InterprocessClient` opens a connection per task.

| `IpcConfig` field   | Default | Agent CLI listener | Effect                                        |
| ------------------- | ------- | ------------------ | --------------------------------------------- |
| `max_frame_bytes`   | 1 MiB   | 64 KiB             | Largest payload read or written               |
| `read_timeout_ms`   | 30000   | 30000              | Frame read, and also the handler's time limit |
| `write_timeout_ms`  | 10000   | 10000              | Frame write and flush                         |
| `accept_timeout_ms` | 5000    | 5000               | Connect timeout in `ResilientIpcClient` only  |
| `max_connections`   | 16      | 8                  | Extra connections are dropped                 |

`IpcConfig` also has `panic_strategy`, which is stored and not applied. Because the read timeout covers waiting for the next frame, an idle connection is closed after 30 s.

### Errors and rejected input

The codec (`daemoneye-lib/src/ipc/codec.rs`) rejects, as an `IpcError`:

- a zero-length payload (`InvalidLength`)
- a payload over `max_frame_bytes` (`TooLarge`), checked before the body is read
- a checksum that does not match (`CrcMismatch`)
- a payload that protobuf cannot decode (`Decode`)
- a connection closed mid-frame (`PeerClosed`) or a read or write that times out (`Timeout`)

On a rejected frame the server closes the connection without replying. A handler error or handler timeout is returned as a `DetectionResult` with `success = false` and an `error_message`.

### Client resilience

`ResilientIpcClient` adds retry with jittered backoff (default 10 attempts, 100 ms to 30 s), a per-endpoint circuit breaker (opens after 5 failures, retries after 30 s), connection pooling and failover between endpoints. No DaemonEye binary uses it today; only tests and examples do. With the defaults a send to a dead endpoint can block for a long time, so latency-sensitive callers should lower them with `with_reconnect_config` and `with_breaker_config`.

## SDK collectors

Status: Implemented

`CollectorIpcServer` (`collector-core/src/ipc.rs`) wraps the protobuf transport for any `collector-core` collector. Set `ipc_endpoint` to choose the path; `max_connections` follows `max_event_sources`. It refuses a task whose monitoring domain the registered event sources do not declare.

The runtime's built-in task handler does not collect anything yet. It returns an empty success for `EnumerateProcesses` and a "not yet implemented" failure for other task types.

## CLI access

Status: Planned (#91)

The agent already listens on `agent-cli.sock` and will not start if it cannot bind it. Its handler is a placeholder that answers every task with an empty success. Today's `daemoneye-cli` does not connect: it opens the database file directly and prints statistics. Moving it to IPC, and defining the request and response messages, is #91.

## Protobuf messages

Status: Implemented

`daemoneye-lib/build.rs` compiles `proto/ipc.proto` and the `common.proto` it imports.

| File           | Families                                                                                                                                     |
| -------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| `ipc.proto`    | `DetectionTask`, `DetectionResult`, `CapabilityRequest`, `CapabilityResponse`, `CollectionCapabilities`                                      |
| `common.proto` | task types, filters, hash check and result, process records, network, filesystem and performance records, pushdown plans, schema descriptors |

The network, filesystem and performance messages are defined for collectors that do not exist in this repository.

The agent also sends these types to collectors over the event bus, where the task and result travel as JSON values inside an RPC payload. `procmond` never receives that `ExecuteTask` request today, and its handler would refuse it as unsupported (#431).

## Capability negotiation

Status: Implemented

On the event bus, a collector is designed to send a registration request with its capability strings and a schema descriptor: its tables, columns and supported pushdown operations. The agent plans rules against that descriptor; see [Query Pipeline](query-pipeline.md). `procmond`'s registration is simulated today and nothing is sent (#436).

On the protobuf transport, `CapabilityRequest` and `CapabilityResponse` are defined but no server reads them. `ResilientIpcClient::negotiate_capabilities` instead sends an `EnumerateProcesses` task marked `capability_negotiation` and, if it succeeds, records a fixed set of process capabilities without reading any from the server.
