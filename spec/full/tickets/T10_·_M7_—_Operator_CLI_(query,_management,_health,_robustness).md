# T10 · M7 — Operator CLI (query, management, health, robustness)

**Milestone:** M7 · **Backlog:** T16.2 (#79), T16.3 (#80), T17 (#57), T18 (#58)

## Scope

**In:**

- Advanced query: IPC client to agent, single-shot `--sql` + `explain`/`validate`, streaming/pagination, parameter binding, NO_COLOR/TERM handling; degraded results return distinct non-zero exit code.
- Management commands: `rules` (incl. file-based + minimal interactive create), `alerts`, `health`, `data`, `config`, `service`; YAML config hierarchy; destructive actions confirm by default with `--yes`/`--force`.
- Health/diagnostics: color-coded overview surfacing collection rate, rule eval latency, alert delivery health, redb write latency, and degraded-detection summary.
- CLI robustness: insta snapshot tests, actionable errors, shell completions (bash/zsh/fish/PowerShell).
- Audit requests (deferred from T8): the CLI-to-agent request kinds and agent handlers for `audit verify`, `audit prove` and `audit export-checkpoint`, over the `daemoneye-lib` functions `verify`, `prove` and `export_checkpoint`. The agent opens the ledger read-only; `ipc.proto` has no such request kinds yet. Verify output must keep the statement that internal consistency is not proof of integrity, and accept a trusted checkpoint and a trusted key id.

**Out:** Interactive REPL shell (post-v1.0).

## Spec references

- spec/full/specs/Core_Flows\_—\_DaemonEye_Operator_Journeys.md (Flows 2, 3, 4, 6, 7, 9)
- requirements R8.1–8.5, R10.2–10.3, R10.5

## Key touchpoints

- file:daemoneye-cli/src/main.rs — expand clap subcommands: `query`, `rules`, `alerts`, `health`, `data`, `config`, `service`, `audit`; CLI talks to agent over IPC only (never opens DB directly).
- file:daemoneye-lib/src/ipc/client.rs — CLI→agent client; query request/response protobuf (extend file:daemoneye-lib/proto/ipc.proto).
- file:daemoneye-lib/src/config.rs — YAML config hierarchy + precedence (flag > env > user > system > default).
- Ad-hoc `--sql` goes through the **same planner as rules** (T5), not just the SELECT-only allowlist: operator queries are lowered to derived SQL before execution, so the Tech Plan's "original dialect never reaches execution" invariant holds on the query path too. Degraded results return a distinct non-zero exit code; honor `NO_COLOR`/`TERM=dumb`.
- New dep: `clap_complete` (shell completions: bash/zsh/fish/PowerShell). Tests: file:daemoneye-cli/tests/cli.rs (insta snapshots).

## Testing & quality gates

- `cargo clippy --workspace -- -D warnings`, `cargo fmt --all --check` clean.
- insta snapshot tests stable under `NO_COLOR=1 TERM=dumb`; test short/long flags; destructive actions confirm-by-default with `--yes`/`--force`; verify exit codes for complete vs degraded.

## Dependencies

T6 (query/detection), T8 (audit commands), T9 (ServiceManager, for the `service` subcommand).

## Acceptance criteria

- All command groups operate over agent IPC (CLI never touches DB directly); completeness markers + exit codes behave per Core Flows; snapshot tests stable under `NO_COLOR=1 TERM=dumb`.
