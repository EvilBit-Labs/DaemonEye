# Coding Standards

Rules that code in this repository follows. Each one names a defect class that has reached review here and that no lint, hook or CI check catches. Commands, setup and anything a tool already enforces live in [AGENTS.md](AGENTS.md) and [GOTCHAS.md](GOTCHAS.md).

The `[workspace.lints]` table in [Cargo.toml](Cargo.toml) already rejects unsafe code, panics, `unwrap` and `expect` outside tests, unchecked indexing and string slicing, unchecked arithmetic, `as` casts, stray `print` and `dbg` calls, discarded `must_use` results and wildcard enum arms. None of those is repeated here.

## Component boundaries

- **Each component keeps its privileges.** A change must not widen what a component may reach. procmond opens no network connection, only writes the audit ledger, and exposes no shared code: anything reusable belongs in `daemoneye-lib` or `collector-core`. The CLI never opens a database and reaches data only through the agent. The agent makes outbound connections only. The event bus is local IPC only. TLS is linked by `daemoneye-sinks` and no other crate.

## Guards and input

- **A guard covers every way in.** A validator or guard must reject every entry path and every equivalent spelling of what it forbids: nested and subquery references, function-call forms, reversed operands, negated and range forms, and public SDK entry points. Audit a guard against every reader of the state it protects. See [a-guard-must-be-audited-against-every-reader-of-the-state-it-writes](docs/solutions/security-issues/a-guard-must-be-audited-against-every-reader-of-the-state-it-writes.md).
- **A check that cannot run refuses.** When a security check cannot run, or something it depends on is missing, the operation is refused, not allowed through. Decide by allow-list, not by deny-list or string prefix. See [a-guard-that-fails-open-is-worse-than-no-guard](docs/solutions/security-issues/a-guard-that-fails-open-is-worse-than-no-guard.md).
- **Authorize what you use.** Authorize and then use the same opened handle. Do not authorize a path and look it up again afterwards. See [binary-hashing-authorization-and-toctou-fixes](docs/solutions/security-issues/binary-hashing-authorization-and-toctou-fixes.md).
- **Distinct values stay distinct.** Truncating, joining or encoding identifiers and hash inputs must not let two different values produce the same result. A limit stated in bytes is measured in bytes, not characters.

## Errors and configuration

- **Failure stays visible.** A failure, or work that was skipped, must not be reported as success, replaced by a default or sentinel value, or reduced to a log line. The caller and the operator must be able to see degraded state. A file or resource that could not be examined is not absent: decide absence from the error the read or stat itself returns, not from an existence pre-check that reports every failure as missing.
- **Every option does something.** An accepted option, flag or config field must change behaviour, and a test must show the effect, not only that the value parses.

## Concurrency and resources

- **Check and act together.** A check and the action that depends on it are atomic, or the check is repeated after the lock is reacquired.
- **No async guard across an await.** Do not hold a Tokio lock guard across an `.await` unless serializing that section is the intent, and say so in a comment when it is. The `await_holding_lock` lint catches only guards that are not async-aware, so this case reaches review.
- **One deadline per wait.** A wait or long evaluation has one overall deadline. A timeout that restarts on every message, or no timeout, is not a bound.
- **An unread handle may still be holding something.** Before removing a handle nothing reads, check what acquiring it did: an exclusive lock, a bound socket, a created directory or a refusal to start. If other code or another process relied on that effect, replace it explicitly and test the replacement.
- **Bound by what is open.** Work and storage are bounded by open or pending items, not by retained history, most of all under a write lock. A new path respects the caps that already exist. See [unmeasurable-memory-ceilings-are-not-bounds](docs/solutions/best-practices/unmeasurable-memory-ceilings-are-not-bounds.md).

## Storage and durability

- **Durable before advancing.** Do not advance a cursor or delete retained data past what is durably recorded downstream. Account for partial commits, a crash between two steps, and late or equal timestamps.
- **A commit that succeeded succeeded.** Once a commit has gone through, a failure in follow-up work must not report the whole operation as failed.

## Observability

- **A metric means its name.** A counter or gauge measures what its name says. No double counting, no stale gauges, and no since-restart count presented as a current depth.

## Tests

- **A test can fail.** A test must fail for the wrong behaviour it names. Assert which branch or mechanism ran, include a positive control, and do not rely on an error variant that several causes share. See [a-test-that-cannot-fail-is-a-false-green](docs/solutions/best-practices/a-test-that-cannot-fail-is-a-false-green.md), [assert-mechanism-not-outcome-in-resilience-tests](docs/solutions/best-practices/assert-mechanism-not-outcome-in-resilience-tests-2026-06-13.md) and [assert-which-gate-fired-when-error-variants-collide](docs/solutions/best-practices/assert-which-gate-fired-when-error-variants-collide-2026-09-17.md).
- **No races in tests.** A test must not depend on winning a timing race, or on a temporary directory that is dropped while still in use.

## Documentation

- **Claims match the code.** Docs, rustdoc, comments and security claims say no more than the code does. State the mode, the platform and the failure limits a claim holds under.

## Secrets

- **Sanitize before persisting.** Command lines are sanitized before they are stored, including values attached as `--flag=value`. See [rust-security-batch-cleanup-patterns](docs/solutions/best-practices/rust-security-batch-cleanup-patterns-2026-04-04.md).

## Maintaining this file

A rule enters this file only when its defect class appeared in a review finding the author fixed, a fix commit, a cleanup that removed it across the codebase, or a record under `docs/solutions/`, and no lint, hook or CI check covers it. A new case of a rule already written widens that rule; it does not add one beside it. A rule is removed once a check enforces it.
