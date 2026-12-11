# Security Policy

## Supported Versions

DaemonEye follows semantic versioning (SemVer) with security updates provided for the current major version and the previous major version.

| Version | Supported          | Notes                              |
| ------- | ------------------ | ---------------------------------- |
| 0.1.x   | :white_check_mark: | Current development version        |
| < 0.1   | :x:                | Pre-release versions not supported |

DaemonEye is in pre-1.0 development, so security updates target the latest 0.1.x series. After 1.0, we will support the current major version and one previous major version.

## Security Architecture

DaemonEye is split into three binaries with strict privilege separation, plus three supporting library crates. The full workspace inventory:

- **procmond**: privileged process collector. Runs elevated only as long as it needs to.
- **daemoneye-agent**: user-space orchestrator for detection and alert delivery.
- **daemoneye-cli**: read-only operator interface.
- **daemoneye-lib**: shared library (config, models, storage, detection, crypto). No direct privileges of its own.
- **collector-core**: collector SDK consumed by procmond (`EventSource` trait, runtime, capability negotiation, IPC contracts). Runs in the calling process; no privileges of its own.
- **daemoneye-eventbus**: embedded pub/sub + RPC broker hosted inside daemoneye-agent for local cross-process collector coordination. Local-only transport (Unix domain sockets on Linux/macOS, named pipes on Windows); no inbound network listeners.

### Security Principles

- **Least privilege**: Components run with the minimum permissions they need. procmond is the only component that ever runs elevated, and it drops privileges after collection setup.
- **Privilege separation**: procmond writes only to the audit ledger; daemoneye-agent reads the audit ledger and reads/writes the event store; daemoneye-cli is read-only.
- **Validated IPC**: Inter-process messages use protobuf with CRC32 framing checks. There are no inbound network listeners; alert delivery is outbound-only.
- **Audit trail**: Events are recorded in a BLAKE3 hash-chained ledger. Entries are committed to an RFC 6962 Merkle tree with Ed25519-signed checkpoints and offline inclusion proofs. This is local evidence of alteration; Commercial tiers extend this foundation, are sold separately and are not in this repo.

## Security Features

### Core Security Controls

- **Memory safety**: Built in Rust with `unsafe_code = "forbid"` at the workspace level.
- **Input validation**: External inputs (CLI args, config files, IPC messages, SQL rules) are validated at boundaries and rejected with actionable errors.
- **SQL injection prevention**: AST validation via sqlparser at rule load time [Implemented]. Execution-time enforcement of the SELECT-only/whitelist policy is [Planned]; the current engine uses category-based pattern matching.
- **Credential handling**: Secrets come from environment variables or the OS keychain. Nothing is hardcoded.
- **Attack surface**: No inbound network listeners. Alert delivery is outbound-only.
- **Audit trail**: BLAKE3 hash-chained, Merkle-tree audit ledger with signed checkpoints and inclusion proofs [Implemented, broker-connected mode only; standalone mode keeps no ledger]. Someone with root who holds the signing key can rewrite the whole ledger consistently, keeping the same key id. Only a checkpoint kept off the host detects that, and only for the history it covers; a trusted key id detects only a different key or signing turned off. Entries after the last checkpoint are not signed.

### Planned Hardening (Community Tier)

- **Code signing**: SLSA Level 3 provenance and Cosign signatures on releases. [Planned]
- **Sandboxed execution**: read-only database connections for the detection engine. [Planned]
- **Query whitelist**: SELECT-only with an approved-function list. [Implemented at rule load time; not yet enforced at execution time]

> Fleet-level transport security (mTLS between host agents and upstream aggregators) is provided by commercial tiers, sold separately, not in this repo.

## Reporting a Vulnerability

### How to Report

To report a security vulnerability in DaemonEye, contact us privately:

- Email: <support@evilbitlabs.io>
- PGP key: [available on our website](https://evilbitlabs.io/security)
- Subject line: `[SECURITY] DaemonEye Vulnerability Report`

### What to Include

In your report, please include:

1. **Description**: what the vulnerability is and which component(s) are affected.
2. **Impact**: what an attacker could do with it, and what data or capabilities are at risk.
3. **Reproduction**: steps to reproduce, if you have them.
4. **Environment**: OS, architecture, and DaemonEye version (`daemoneye-cli --version`).
5. **Timeline**: any disclosure timeline you need from us.
6. **Contact**: how you would like us to follow up.

### Response Timeline

- Initial acknowledgment: within 48 hours of receipt.
- Status updates: weekly while the report is under investigation.
- Resolution target: 30 days for critical issues.
- Disclosure: coordinated with the patch release.

### What to Expect

If we accept the report, you will get credit in the resulting advisory (if you want it) and early access to patches before public release.

If we decline, we will explain why and point you to a more appropriate reporting channel where one exists.

## Security Best Practices

### For Operators

- Run with the minimum privileges DaemonEye needs. procmond will request elevated privileges at startup if it has to and drop them after collection setup.
- Review the audit ledger periodically; tampering is detectable through the BLAKE3 chain.
- Keep DaemonEye updated. Advisories are published in the channels listed below.

### For Developers

- Security-relevant changes get reviewed before merge.
- CI runs `cargo deny check` after every CI run. It runs `cargo audit` when a push changes `Cargo.toml`, `Cargo.lock`, `audit.toml` or `.github/workflows/audit.yml`, and on a daily schedule. A new vulnerability advisory fails the build, and so does an unmaintained or unsound advisory against a direct workspace dependency; the same two kinds against a transitive dependency produce warnings. The only allow-listed advisories are those under "Accepted Risks" below.
- Security-critical components (input parsers, IPC framing, SQL validation) are covered by unit tests; fuzzing of these components is planned.

## Security Advisories

Security advisories are published at:

- **GitHub Security Advisories**: [github.com/EvilBit-Labs/DaemonEye/security/advisories](https://github.com/EvilBit-Labs/DaemonEye/security/advisories)
- **Security Website**: [evilbitlabs.io/security](https://evilbitlabs.io/security)
- **Mailing List**: Subscribe to <support@evilbitlabs.io>

## Responsible Disclosure

We work under coordinated disclosure: report privately first, give us reasonable time to ship a fix, and we will release the advisory together with the patch. Researchers who report in good faith get credit (if they want it) and will not be threatened with legal action.

## Accepted Risks (Dependencies)

| Advisory          | Crate       | Why it is accepted                                                                                                            | Removal condition                                                               |
| ----------------- | ----------- | ----------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------- |
| RUSTSEC-2026-0543 | `chrono`    | Unmaintained notice with no patched release. Arrow and DataFusion require `chrono`, so it cannot be dropped yet.              | `chrono` is maintained again, or Arrow drops it and the workspace moves off it. |
| RUSTSEC-2026-0555 | `chrono-tz` | Unmaintained notice with no patched release. Arrow requires it; the workspace does not use it directly.                       | Arrow drops `chrono-tz`, or it is maintained again.                             |
| RUSTSEC-2026-0542 | `humantime` | Unmaintained notice with no patched release. DataFusion's `object_store` requires it; the workspace does not use it directly. | `object_store` drops `humantime`, or it is maintained again.                    |

The `chrono` notice is tracked in [#375](https://github.com/EvilBit-Labs/DaemonEye/issues/375), and its ignore entry lives in `deny.toml`. `cargo deny` does not flag the other two. `cargo audit` reports all three as warnings and needs no entry in `audit.toml`.

### Advisory Resolution History

**March 2026.** Resolved RUSTSEC-2023-0089 (atomic-polyfill unmaintained) and RUSTSEC-2025-0141 (bincode unmaintained) by disabling default features on `postcard` (`default-features = false`) and enabling only the required `alloc` feature. This removed `heapless` and `atomic-polyfill` from the dependency tree entirely. Both advisory ignore entries were removed from `deny.toml`.

**January 2025.** Resolved RUSTSEC-2024-0384 (`instant`) and RUSTSEC-2024-0436 (`paste`) by removing the third-party `busrt` broker. The replacement in-house `daemoneye-eventbus` crate eliminated both advisories from the workspace.

### Operational Controls

- CI enforces `cargo audit` and `cargo deny check`; the only allow-listed advisories are those under "Accepted Risks" above.
- New vulnerabilities or unsound advisories fail CI; we do not silently ignore them.
- If we ever need to accept a risk, the rationale, scope, and removal plan get tracked in a public issue.

## Security Contact

For general security questions or concerns:

- **Email**: <support@evilbitlabs.io>
- **Website**: [evilbitlabs.io/security](https://evilbitlabs.io/security)
- **PGP**: Available on our website for encrypted communication

---

Last updated: March 2026. Next review: March 2027.
