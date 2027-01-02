# Security Design

This page states DaemonEye's security design and how much of it is built. Vulnerability reporting is in [SECURITY.md](https://github.com/EvilBit-Labs/DaemonEye/blob/main/SECURITY.md). Coding rules that protect these properties are in [CODING_STANDARDS.md](https://github.com/EvilBit-Labs/DaemonEye/blob/main/CODING_STANDARDS.md). Commercial tiers extend this foundation, are sold separately and are not in this repository.

## Threat model

Status: Implemented

DaemonEye observes processes on a host and alerts on rules. It does not block, kill, quarantine or isolate anything.

| Concern                                             | What exists against it                                                     | Limit                                                                   |
| --------------------------------------------------- | -------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| A rule used to run arbitrary SQL or reach the host  | Load-time validation and a locked-down executor                            | Rules run inside the agent process, with no OS sandbox                  |
| Remote attack on the monitor                        | No component listens on a network port                                     | Enabled alert sinks make outbound connections                           |
| Another local user reading or injecting IPC traffic | Owner-only socket permissions on Unix                                      | The bus has no client authentication; the same user or root can connect |
| A process posing as a collector                     | Per-spawn token at registration on Windows; registration is closed on Unix | Registration only, not the bus connection                               |
| Alteration of the record of what `procmond` saw     | Hash-chained Merkle ledger with signed checkpoints                         | Root with the signing key can rewrite it                                |
| Secrets in command lines spreading to third parties | Network sinks omit command lines unless a sink opts in                     | Stored data is only partly redacted                                     |

DaemonEye does not defend against a hostile root or Administrator, a compromised kernel, or someone with physical access. It does not encrypt its databases; protect them with file permissions and disk encryption.

## Privileges

Three binaries run separately. `procmond` collects, `daemoneye-agent` detects and delivers alerts, and `daemoneye-cli` is the operator tool. The workspace forbids `unsafe` code and release builds keep integer overflow checks.

### procmond privilege detection

Status: Implemented

`procmond` detects what it was started with and changes nothing: `CAP_SYS_PTRACE` and `CAP_DAC_READ_SEARCH` on Linux, UID 0 on macOS and FreeBSD. On Windows it reports whether the token is elevated and whether `SeDebugPrivilege` is enabled, held but disabled, or absent; only an enabled privilege counts as full process access, and `procmond` does not enable it. Degraded mode means the query failed or the platform is not recognised, and the audit ledger then records no privileges entry. These findings are logged at info and warn level, so they appear only when `RUST_LOG` enables those levels. It runs with whatever privileges its parent gave it for its whole life.

### procmond privilege manager

Status: Planned (#103)

Requesting enhanced privileges, dropping to a retained set after initialization and recording each change in the ledger are not built.

### Agent identity

Status: Implemented

`daemoneye-agent` exits 1 before it touches disk or network when its real or effective user or group is 0, when group 0 is among its supplementary groups, or, on Windows, when its token is elevated or elevation cannot be determined. It never changes its own identity and does not inspect Linux capabilities or saved ids. A Windows service running as LocalSystem, or any elevated start, is therefore refused; run the agent under a non-administrator account. The reasons are in [ADR-0019](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0019-the-agent-refuses-root-and-a-watchdog-launches-it.md).

On Unix the agent launches, stops and restarts no process: those calls return a "not available" error, and it sends collectors nothing at shutdown. On Windows it keeps a process manager that can launch collectors, but nothing starts one yet ([#443](https://github.com/EvilBit-Labs/DaemonEye/issues/443)). On every platform a start-collector request carries no environment, working directory or argument, and the broker rejects a configuration update that names `binary_path`, `args`, `env` or `working_dir` with `LAUNCH_PARAMETER_REJECTED`. A collector refuses a configuration key it does not apply.

### Root watchdog

Status: Planned ([#193](https://github.com/EvilBit-Labs/DaemonEye/issues/193))

A root watchdog is to launch the agent under a non-root account and collectors as root from a root-owned list, restart them and create the state directories. Admission of Unix collectors by a launch secret, `procmond` checking that the broker listener runs as the agent's account, `procmond` recording the agent's identity in the audit ledger and a clean stop on a terminate signal are also planned. Until admission exists, the agent on Unix admits no collector and runs without live data from `procmond` over the broker.

### Operator CLI

Status: Planned (#91)

The design is that `daemoneye-cli` reaches the agent over IPC only and opens no database ([ADR-0017](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0017-the-cli-reaches-the-agent-over-ipc.md)). Today it opens the database file directly and prints statistics, so it needs file access to that database. On Unix it refuses to run as root and opens only an existing store, so operators run it as the agent's account.

### Store separation

Status: Implemented

On Unix the agent's files are under `/var/lib/daemoneye/agent/` and `procmond`'s write-ahead log, audit ledger and key are under `/var/lib/daemoneye/collectors/`. With the directory owners described in [Getting Started](getting-started.md), the agent's account cannot replace the ledger or its key. The agent does not read the ledger.

## IPC trust boundary

Both channels are Unix domain sockets or Windows named pipes. Neither is encrypted. A `procmond` started without a broker also listens on the protobuf transport. Framing details are in [IPC](./technical/ipc.md).

### CLI channel

Status: Implemented

The agent serves it on `/var/lib/daemoneye/agent/agent-cli.sock` (`\\.\pipe\daemoneye\agent-cli` on Windows). Frames are a length, a CRC32C and a protobuf message, limited to 64 KiB on this server and 8 connections. CRC32C detects corruption; it does not authenticate. On Unix the socket is mode `0600`, and a parent directory the agent creates is `0700`. On Windows neither channel sets a security descriptor on its pipe.

The request handler is a placeholder that returns an empty success ([#91](https://github.com/EvilBit-Labs/DaemonEye/issues/91)).

### Collector event bus

Status: Implemented for the controls below; delivery from a socket client is Planned ([#436](https://github.com/EvilBit-Labs/DaemonEye/issues/436))

`procmond` and the agent are designed to talk through a broker inside the agent. `procmond` can connect, but the broker does not yet read the frames it sends, so nothing crosses this path today. Frames are length-prefixed with a 1 MiB limit and have no CRC. On Unix the socket is `0600`, and a parent directory the broker creates is `0700`.

Client authentication is off: any process that can open the socket can connect ([#432](https://github.com/EvilBit-Labs/DaemonEye/issues/432)). Transport clients are refused subscriptions to restricted and other non-public topics, including `events.alert.new`.

### Collector registration

Status: Implemented

On Windows the agent mints a token for a collector it spawns and hands it over in an owner-only file; no code path spawns one yet ([#443](https://github.com/EvilBit-Labs/DaemonEye/issues/443)). Registration without the matching token is refused, and if the token store cannot be opened every registration is refused. A Unix agent holds no token store and admits no collector. This is the agent's side; `procmond` does not send its registration request yet ([#436](https://github.com/EvilBit-Labs/DaemonEye/issues/436)). Reserved table names, such as `processes`, can be owned only by the collector identity they are reserved for ([ADR-0010](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0010-reserved-table-names-bind-to-an-authenticated-identity.md)). On Windows the token directory's permissions are inherited and not verified.

## Rule safety

A rule is untrusted input. It is checked when loaded and runs in a session that can do little else. There is no supported way for an operator to load rules yet ([#91](https://github.com/EvilBit-Labs/DaemonEye/issues/91)).

### Load-time validation

Status: Implemented

The rule is parsed with `sqlparser` (`GenericDialect`, with a recursion limit) and its whole syntax tree is checked. It must be one `SELECT`. Function calls outside `hex`, `instr`, `length`, `like`, `match`, `regexp` and `unhex` are refused, as are casts, aggregates, `GROUP BY`, `HAVING` and subqueries nested deeper than `max_subquery_depth`, as is function-like syntax such as `SUBSTR` and `TRIM` that parses to its own syntax node. A subquery within the depth limit passes this check. The planner then refuses any rule it cannot lower, expression subqueries included. It does not yet refuse a derived table in `FROM`: such a rule plans as a scan of the named table and the derived query's filter is ignored ([#440](https://github.com/EvilBit-Labs/DaemonEye/issues/440)).

While no collector has registered a schema there is nothing to plan against, so a rule the planner would refuse loads and waits deferred until one does ([ADR-0009](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0009-refuse-rules-the-planner-cannot-lower.md), [ADR-0018](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0018-detection-rules-are-written-in-restricted-sql.md)). The accepted language is in the [SQL Dialect Reference](./technical/sql-dialect-reference.md).

### Execution

Status: Implemented

DataFusion runs SQL derived from the rule, not the original text, over redb table providers. The session is built without default functions and registers only the same seven. It draws on a bounded memory pool with no spill to disk. See [Query Pipeline](./technical/query-pipeline.md).

### Separate sandbox for the detection engine

Status: Not built (post-v1.0)

Rules execute inside the agent process. There is no process or operating-system sandbox around them.

## Audit ledger

Status: Implemented

`procmond` writes a hash-chained RFC 6962 Merkle ledger to its own file (`audit.ledger_path`, default `/var/lib/daemoneye/collectors/audit.redb` on Unix, mode `0640`). Agent and CLI actions are not ledger entries. Each collection cycle's recorded events and each `procmond` action (start, privileges detected, config update received, executable-hash drift, clean stop, signing key created or failed) is one entry. Every 64 entries, and at clean stop, a checkpoint records the tree root and is Ed25519-signed (`audit.signing_enabled`, default `true`). The key is `<ledger file name>.key` beside the ledger, mode `0400`, created only for an empty ledger and never regenerated. Design record: [ADR-0016](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0016-the-ledger-commits-what-procmond-records.md).

**What a verified ledger means.** The ledger is local evidence of alteration. Verification reports the first sequence and the check that fails (entry hash, chain link, sequence gap, Merkle root, checkpoint root, checkpoint signature or checkpoint key), and lists every signing key id with any key change or signed-to-unsigned transition. A clean result means internally consistent, not proof of integrity: someone with root on the host who holds the signing key can rewrite the whole ledger consistently under the same key id. Detecting that needs a checkpoint you kept off the host: export one with `export_checkpoint`, store it elsewhere, and pass it to verification as trusted; it covers only the history up to its tree size. A trusted key id detects a ledger rebuilt under a different key or with signing off (and a ledger with no checkpoint), not a same-key rewrite or a rollback. Entries after the last checkpoint are not signed. An inclusion proof binds a leaf to a root; a changed stated total is not always detected.

**Scope.** Only broker-connected (actor) mode keeps a ledger; standalone mode has no WAL to commit from and records nothing. Reading the ledger while `procmond` writes it needs byte-range file locks. On platforms without them (for example FreeBSD) `procmond` still writes the ledger, but the read-only handle reports the platform as unsupported and verification is not available there.

**A ledger that refuses or fails.** A ledger that cannot be opened, fails its start-up consistency check or fails to commit never stops collection. The health check and heartbeat of `procmond` report degraded, and the health check names the ledger. A failed or missing signing key yields unsigned checkpoints and a key-failure entry. To recover:

1. Stop `procmond`.
2. Move the ledger file and its `.key` file aside to a safe location. Never delete them: they are the evidence.
3. Start `procmond`. It creates a fresh ledger and a new key.

Keep the moved files; verification of the old ledger still works against them, and the new ledger starts a new key history.

### Audit commands

Status: Planned (#426)

`verify`, `prove` and `export_checkpoint` are functions in `daemoneye-lib`. No CLI command calls them yet.

## Alert delivery and credentials

Status: Implemented

Delivery is outbound-only and stored-first ([ADR-0015](https://github.com/EvilBit-Labs/DaemonEye/blob/main/docs/adr/0015-delivery-state-is-independent-of-the-detection-cursor.md)). Configuration never holds a credential: `*_env` fields name environment variables, read when the sink is built. An enabled sink whose variable is missing or empty refuses agent startup. There is no OS keychain integration.

The network sinks live in `daemoneye-sinks`, the only crate that links TLS (rustls, TLS 1.2 or later). Certificate verification cannot be turned off, and plain-text transports need an explicit opt-in. Sink settings and trust rules are in [Alert Delivery](./technical/alert-delivery.md).

## Privacy and command-line masking

Status: Implemented

What is built is narrower than "arguments are masked":

- On the broker path, before writing its WAL, `procmond` replaces the value after `--password`, `--secret`, `--token`, `--api-key`, `--api_key`, `-p`, `-s`, `-t` and `-k`, in both `flag value` and `flag=value` forms. It also redacts executable paths under sensitive locations such as `.ssh` and `.aws`.
- Every other argument is kept in full. A secret passed any other way, for example in a URL or an HTTP header, is stored. Standalone mode does not go through this redaction.
- Local sinks (`stdout`, `file`) receive the full stored alert.
- Network sinks receive a fixed field list without the command line or user id, unless the sink sets `include_command_line` or `include_user`. The `events.alert.new` topic never carries them.

Treat the databases and local alert files as sensitive.

## Cryptography

These are the approved choices. New code uses them.

| Purpose             | Approved                             | In use today                        |
| ------------------- | ------------------------------------ | ----------------------------------- |
| Audit ledger hash   | BLAKE3                               | Yes                                 |
| Executable identity | SHA-256, for threat-intelligence use | Yes                                 |
| Binary change       | ssdeep, not cryptographic            | Yes (`fuzzy-hashes`, on by default) |
| Signatures          | Ed25519 (`ed25519-dalek`)            | Ledger checkpoints                  |
| TLS                 | rustls, 1.2 minimum, 1.3 preferred   | Network alert sinks                 |
| Randomness          | `getrandom`                          | Signing key seed                    |
| Secrets in memory   | `secrecy`, `zeroize`                 | Sink credentials, signing seed      |
| AEAD                | ChaCha20-Poly1305, AES-GCM           | No                                  |
| Key derivation      | HKDF-SHA256, Argon2id                | No                                  |

SHA-1 is not allowed. ssdeep is a similarity signal and is never used as an identity or integrity hash.

## Supply chain

### Dependency controls

Status: Implemented

`Cargo.lock` is committed and security-critical dependencies are pinned to exact versions. CI runs `cargo deny check` and `cargo audit`; `deny.toml` bans OpenSSL among other crates. Accepted advisories are listed in [SECURITY.md](https://github.com/EvilBit-Labs/DaemonEye/blob/main/SECURITY.md).

### Release provenance and signing

Status: Planned (#61)

SLSA Level 3 provenance and a signed release pipeline, including Cosign signatures, are not built.

### Signed offline bundles

Status: Planned (#420)

Ed25519-verified configuration and rule bundles for air-gapped hosts are not built.

### Fuzzing and adversarial testing

Status: Planned (#62)

Fuzzing is not set up. The rule validator, IPC codec and ledger verification have automated tests.
