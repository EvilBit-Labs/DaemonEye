# Review Policy

@CODING_STANDARDS.md

This file holds how code review behaves in this repository. The rules code is checked against are in the standards file above.

## What not to flag

- **What the lints already decide.** Do not claim that code fails to compile or fails a lint when CI and `cargo clippy -- -D warnings` pass on it. Do not hand-flag what the `[workspace.lints]` table in [Cargo.toml](Cargo.toml) enforces, such as unsafe code, panics, `unwrap`, `expect`, indexing, arithmetic or `as` casts: a passing build means the code satisfies them or carries a justified `allow`.
- **Suggestions that contradict a documented convention.** Do not propose a change that goes against a convention written in [AGENTS.md](AGENTS.md) or [GOTCHAS.md](GOTCHAS.md), such as the lint allows at the top of test modules, `@file` imports in agent-instructions files, or relative links between docs. The same holds for lints that Cargo.toml sets to `allow`: missing `# Errors` and `# Panics` doc sections, missing `#[must_use]`, function length, type complexity, repeated module names in item names, and large error types or futures.
