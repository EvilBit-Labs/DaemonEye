# DaemonEye Development Guide

> *"We watch from the shadows — our eyes never close."*

@GOTCHAS.md

This file holds the rules for working in this repository and says where everything else is. Design lives in the book under [docs/src/](docs/src/introduction.md). Planned work lives in GitHub issues under [epic #64](https://github.com/EvilBit-Labs/DaemonEye/issues/64). Do not restate either here.

## Mission

DaemonEye is a **silent observability and hunt layer** for sensitive, restricted, and air-gapped environments: passive by default, traceable on demand, and cryptographically auditable. Telemetry never leaves customer control unless an operator exports it.

This repository is the open-source Community tier. Commercial tiers extend this foundation, are sold separately and are not in this repo.

| Principle                | Description                                                                              |
| ------------------------ | ---------------------------------------------------------------------------------------- |
| **Customer sovereignty** | All telemetry owned by the customer; no automatic egress to external services            |
| **Silent observation**   | Default mode is passive; rules and traces generate no host-visible artifacts             |
| **Auditable forensics**  | Collection cycles and procmond actions are committed to a signed, append-only ledger     |
| **Air-gap friendly**     | Fully functional offline                                                                 |
| **Privacy defaults**     | Command arguments masked by default                                                      |
| **No enforcement**       | DaemonEye observes and alerts. It never blocks, quarantines or isolates; analysts decide |

What the product is, the ShadowHunt use case and current status: [docs/src/introduction.md](docs/src/introduction.md).

## AI Assistant Rules

01. **No Merging**: Never merge without a passing CI check and code review approval on a PR. This must be performed by a human maintainer, not an AI assistant.
02. **No Direct Commits to main**: Never commit **to main** without explicit permission. Work on a feature branch and open a PR for review so all changes go through the proper CI and review process. (Committing to a feature branch during agentic work is expected; merging to main is the gated step — see rule 01.)
03. **Security-First**: All changes must maintain least privilege and undergo security review.
04. **Zero-Warnings Policy**: `cargo clippy -- -D warnings` with no exceptions.
05. **Operator-Centric**: Prioritize workflows efficient in contested/airgapped environments.
06. **Documentation**: Mermaid for diagrams, relative links, maintain link hygiene. Mark what is built and what is planned.
07. **Testing Required**: All code changes must include appropriate tests.
08. **Linter Restrictions**: Never remove clippy restrictions or `deny` attributes.
09. **File Size Limit**: Keep source files under 500-600 lines when possible.
10. **AI Disclosure**: Always disclose AI usage in PR descriptions, following the [AI Usage Policy](AI_POLICY.md). Be transparent, but brief — no need to list every prompt, just the tools used (e.g., "Used Claude Code (`Claude Opus 4.7 (1M Context)`) for initial draft of detection engine refactor. All code reviewed and tested.").
11. **Compounding Learnings**: After a solved, verified problem, automatically invoke the `ce-compound` skill with `mode:non-interactive` at the completion checkpoint only when the work produced durable project reasoning that is not readily recoverable from the final code, tests, types, comments, or existing documentation, and losing it would plausibly cause recurrence, material risk, or substantial rediscovery. Apply this counterfactual: if the learning document disappeared, would a future engineer reading the final implementation still be likely to repeat the mistake or redo substantial investigation? If not, do not invoke it. Completion, effort, and diff size alone are not enough. Capture at the checkpoint so a qualifying learning can ship in the PR that produced it, and only where the repository treats captured learnings as tracked, committed knowledge. In an `lfg` run, always invoke it at the compound step, whether or not the run went as planned: the skill applies this bar itself and writes nothing when no lesson qualifies.
12. **Chat Register**: Write every report, summary, or handoff to the user through the `ce-noslop` skill. This applies when you are the top-level agent writing to the user, not when you are a subagent reporting to its caller. Do not apply it to code, config, verbatim quotes, or text the user asked to post as written.
13. **One Source of Truth**: Design goes in `docs/src`; work goes in GitHub issues. Do not add status reports, task write-ups, plans or design copies as new markdown files elsewhere in the repository, and do not list follow-up work in a PR description — open an issue.

### Rule Precedence

1. This file
2. [CODING_STANDARDS.md](CODING_STANDARDS.md) and [REVIEW.md](REVIEW.md)
3. Accepted ADRs in [docs/adr/](docs/adr/README.md)
4. The book under [docs/src/](docs/src/introduction.md)
5. Embedded defaults

The code is the authority on what is built. When a document disagrees with the code, fix the document or open an issue for the code.

## Standards and Review

- [CODING_STANDARDS.md](CODING_STANDARDS.md) holds the defect classes code here must avoid. Read it before writing or reviewing code, and update it when a change establishes or retires a rule.
- [REVIEW.md](REVIEW.md) holds this repository's review policy, including what not to flag. Read it before reviewing code, and update it when that policy changes.
- [GOTCHAS.md](GOTCHAS.md) holds traps that cost real time: CI differences, pre-commit behavior, clippy and rustdoc lint traps.
- Rust 2024, MSRV 1.95. `unsafe_code = "forbid"` and `warnings = "deny"` at workspace level; an `allow` needs a written justification. `rustfmt` at 119 columns. `thiserror` for structured errors, `anyhow` for context. Tokio for async, `tracing` for logs.
- Input: treat all external input as untrusted, validate early, put a length limit on every variable-length input, and prefer typed parsers to regex. Use newtypes with `TryFrom` for domain values (ports, PIDs, timestamps). Use `checked_*`, `saturating_*` or explicit `wrapping_*` arithmetic in security-sensitive calculations.
- Dependencies: commit `Cargo.lock` (`resolver = "3"`), pin security-critical crates, `default-features = false`, git dependencies pinned to a commit SHA. Run `cargo audit` and `cargo deny`.
- Review is by the maintainer, with coderabbit.ai as the primary automated reviewer.

## Commands

Use the `justfile`; its recipes run under the pinned toolchain.

```bash
just fmt          # Format all code
just lint         # fmt-check + clippy + lint-justfile
just build        # Build all binaries
just test         # Run all tests
just ci-check     # The full local gate; run before committing
just format-docs  # Format markdown

gh run list --branch <branch> --limit 5   # CI status
gh run view <run-id> --log-failed         # Failed job logs
```

How tests are organized and why a local run differs from CI: [docs/src/testing.md](docs/src/testing.md).

### Before Committing

1. `cargo clippy -- -D warnings` (zero warnings)
2. `cargo fmt --all --check`
3. `cargo test --workspace` (all tests pass)
4. `just lint-justfile`
5. No new `unsafe` without approval
6. Benchmarks within acceptable ranges

Commits follow Conventional Commits (`feat`, `fix`, `docs`, `style`, `refactor`, `perf`, `test`, `build`, `ci`, `chore`; `!` or a `BREAKING CHANGE:` footer for breaking changes), carry a DCO sign-off (`git commit -s`) and are GPG-signed. See [.github/commit-instructions.md](.github/commit-instructions.md) and [docs/src/contributing.md](docs/src/contributing.md). Pre-commit hook behavior is in [GOTCHAS.md](GOTCHAS.md) §1.3 and §1.5.

## Open-Core Hygiene (any PR touching docs or this file)

DaemonEye is the Community tier of an open-core product. Content for commercial tiers lives in separate private codebases — not here.

- [ ] No paid-tier feature enumerations (Business/Enterprise specifics, Security Center internals, fleet-management details, STIX/TAXII, federation)
- [ ] No internal-only URLs (private wiki hyperlinks, retired ticket IDs, internal chat references, pricing specifics)
- [ ] No references to deleted files (sweep for `spec/`, `.kiro/`, `BACKLOG.md`, `pricing.md`, `feature-tiers.md`, `business-tier.md`, `enterprise-tier.md`, `product_strategy.md`)
- [ ] Boundary-acknowledgement footnotes preferred over erasure ("commercial tiers extend this foundation, sold separately, not in this repo")
- [ ] **Never delete a repo doc that holds commercial-tier content without first verifying the private copy fully matches** — see [docs/solutions/workflow-issues/open-core-hygiene-confluence-migration-2026-04-18.md](./docs/solutions/workflow-issues/open-core-hygiene-confluence-migration-2026-04-18.md)

## Where Things Are

| Need                                             | Go to                                                                                                  |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------ |
| What remains for v1.0, and in what order         | [Epic #64](https://github.com/EvilBit-Labs/DaemonEye/issues/64)                                        |
| What the product is and its current status       | [docs/src/introduction.md](docs/src/introduction.md)                                                   |
| Build and run from source, configuration         | [docs/src/getting-started.md](docs/src/getting-started.md)                                             |
| Numbered requirements (R1–R24) cited by issues   | [docs/src/requirements.md](docs/src/requirements.md)                                                   |
| Planned operator CLI journeys                    | [docs/src/operator-workflows.md](docs/src/operator-workflows.md)                                       |
| Crates, privilege boundaries, data flow, stores  | [docs/src/architecture.md](docs/src/architecture.md)                                                   |
| Collector SDK                                    | [docs/src/architecture/collector-core-framework.md](docs/src/architecture/collector-core-framework.md) |
| Collection, hashing, event store design          | [docs/src/technical/core-monitoring.md](docs/src/technical/core-monitoring.md)                         |
| Rule language and what loads today               | [docs/src/technical/sql-dialect-reference.md](docs/src/technical/sql-dialect-reference.md)             |
| How a rule is planned and executed               | [docs/src/technical/query-pipeline.md](docs/src/technical/query-pipeline.md)                           |
| Event bus topics, RPC, broker                    | [docs/src/technical/eventbus-architecture.md](docs/src/technical/eventbus-architecture.md)             |
| Protobuf IPC transport                           | [docs/src/technical/ipc.md](docs/src/technical/ipc.md)                                                 |
| Alert sinks, retry, dead-letter queue            | [docs/src/technical/alert-delivery.md](docs/src/technical/alert-delivery.md)                           |
| Security model, cryptography, audit ledger limit | [docs/src/security.md](docs/src/security.md)                                                           |
| Post-v1.0 detection designs (not built)          | [docs/src/technical/future-detection-design.md](docs/src/technical/future-detection-design.md)         |
| Why a decision was made                          | [docs/adr/](docs/adr/README.md) (ADR-0001 to ADR-0007 are kept privately and cited by number)          |
| Past problems and how they were solved           | [docs/solutions/](docs/solutions/), by category with YAML frontmatter                                  |
| Domain vocabulary                                | [CONCEPTS.md](CONCEPTS.md)                                                                             |
| Testing layout and CI                            | [docs/src/testing.md](docs/src/testing.md)                                                             |
| Contributor guide and contribution checklists    | [docs/src/contributing.md](docs/src/contributing.md)                                                   |
| Vulnerability reporting                          | [SECURITY.md](SECURITY.md)                                                                             |

Dated records (`docs/adr/`, `docs/decisions/`, `docs/solutions/`, `docs/archive/`) describe what was true when written and are not rewritten. `docs/plans/` and `docs/brainstorms/` are local working files and are not tracked.

---

**Remember**: DaemonEye is security-focused. Prioritize security, performance, and reliability. When in doubt, choose the more secure and observable approach.

## Agent Rules <!-- tessl-managed -->

@.tessl/RULES.md follow the [instructions](.tessl/RULES.md)
