# Security Policy

## Supported Versions

DaemonEye follows semantic versioning (SemVer) with security updates provided for the current major version and the previous major version.

| Version | Supported          | Notes                              |
| ------- | ------------------ | ---------------------------------- |
| 0.1.x   | :white_check_mark: | Current development version        |
| < 0.1   | :x:                | Pre-release versions not supported |

DaemonEye is in pre-1.0 development, so security updates target the latest 0.1.x series. After 1.0, we will support the current major version and one previous major version.

## Security Architecture

The design, its limits and what is still planned are in [docs/src/security.md](docs/src/security.md). In brief:

- DaemonEye is three binaries (`procmond`, `daemoneye-agent`, `daemoneye-cli`) and four library crates (`daemoneye-lib`, `collector-core`, `daemoneye-eventbus`, `daemoneye-sinks`).
- Privilege dropping is not built: `procmond` only detects its privileges. `daemoneye-agent` refuses to start as root or elevated and never changes its identity.
- No component listens on a network port. Alert delivery is outbound-only.
- Detection rules are restricted SQL, validated when loaded and executed with only the allowed functions.
- The `procmond` audit ledger is local evidence of alteration, not proof of integrity.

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

- Run `daemoneye-agent` and `daemoneye-cli` under a dedicated non-root account and `procmond` with only the privileges it needs. No component requests or drops privileges itself.
- Protect the audit ledger and its key file. See the [ledger's limits](docs/src/security.md#audit-ledger); there is no operator command to verify it yet.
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
| RUSTSEC-2026-0555 | `chrono-tz` | Unmaintained notice with no patched release. Arrow and DataFusion require it; the workspace does not use it directly.         | Arrow and DataFusion drop `chrono-tz`, or it is maintained again.               |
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
