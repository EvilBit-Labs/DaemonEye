# macOS Process Collector

`EnhancedMacOSCollector` (`procmond/src/macos_collector.rs`) lists processes with the `sysinfo` crate and adds macOS-specific attributes, most of them inferred from the executable path. It does not call the Security framework.

## When it runs

Status: Implemented

`procmond` uses this collector only in standalone mode, when `DAEMONEYE_BROKER_SOCKET` is not set. Connected to the agent's broker, `procmond` uses the generic `sysinfo` collector on every platform, so none of the macOS attributes below reach the agent. If the macOS collector fails to initialize, standalone mode also falls back to the generic collector.

## Collected fields

Status: Implemented

| Field                                | Source and meaning                                               |
| ------------------------------------ | ---------------------------------------------------------------- |
| PID, parent PID, name, command line  | `sysinfo`                                                        |
| Executable path, start time, user ID | `sysinfo`                                                        |
| `file_exists`                        | True when a path was returned; the file is not checked           |
| `accessible`                         | True for every returned process                                  |
| CPU and memory usage                 | Only with `--enhanced-metadata`                                  |
| SHA-256 executable hash              | Only with `--compute-hashes`, filled by a pass after enumeration |

`--max-processes` caps the number of processes per cycle (0, the default, means no limit). Command line, path and user ID can be empty for processes that `procmond` is not permitted to inspect.

## macOS attributes

Status: Implemented

These are attached to each event only with `--enhanced-metadata`, which is off by default. They are approximations. Do not treat them as evidence of how a binary is signed or confined.

| Attribute      | How it is determined                                                                                                                                                                                                                |
| -------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Entitlements   | Path prefix. `/System/` and `/usr/`: system access, not sandboxed. `.app/`: sandboxed. Anything else: unsandboxed, library validation disabled. `can_debug` is always false.                                                        |
| Code signing   | Any path under `/System/` or `/usr/`, or containing `.app/`, is reported as signed, valid, authority `Apple`. All others are reported unsigned. No signature is read.                                                               |
| SIP protection | SIP status comes from `csrutil status` (assumed enabled if the command cannot run). A process is marked protected when SIP is on and its path is under `/System/`, `/usr/bin/`, `/usr/sbin/`, `/usr/libexec/`, `/bin/` or `/sbin/`. |
| Bundle         | Name only, parsed from the path. Bundle ID, team ID and version are always empty.                                                                                                                                                   |
| Architecture   | The architecture `procmond` was built for, not that of the observed process.                                                                                                                                                        |
| Memory         | Resident and virtual size. Thread count and priority are always empty.                                                                                                                                                              |

## Known limits

- Memory values are 1024 times too large. The collector multiplies `sysinfo` results by 1024, but `sysinfo` already returns bytes.
- CPU usage is unreliable: the two refreshes run back to back, closer than the 200 ms minimum `sysinfo` requires.
- A third-party application under any `.app` directory is reported as Apple-signed.
- Kernel threads are not reported.
- The collector's own configuration (`MacOSCollectorConfig`) has no command-line or file setting. `procmond` uses the defaults, and `handle_sandboxed_processes` has no effect.
