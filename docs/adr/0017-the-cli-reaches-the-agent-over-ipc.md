# ADR-0017: The CLI reaches the agent over IPC and opens no store

**Date**: 2026-12-28 **Status**: accepted **Deciders**: UncleSp1d3r

## Context

Two documents disagree about how `daemoneye-cli` gets data. `AGENTS.md` gives the CLI read-only database access and draws it reading the event store and the audit ledger directly, and the CLI as it stands opens the database itself. The T10 ticket and the Tech Plan say the CLI never opens a database and talks to the agent over protobuf IPC.

v1.0 is defined as "entirely functional at the CLI, and nothing more". What comes after the CLI, such as a local TUI or GUI, is undecided, so whichever data path the CLI uses is the path any later front end inherits.

redb 5 lets one process write a file while other processes open it read-only, but only when the handles select a shared concurrency mode. The audit ledger reader selects `SingleWriter` for that reason. The agent opens the event store without selecting a mode.

## Decision

`daemoneye-cli` opens neither the event store nor the audit ledger. Every command is a request to `daemoneye-agent` over the existing local protobuf IPC, and the agent is the only process that reads the event store on an operator's behalf.

## Alternatives Considered

### Alternative 1: The CLI opens the stores read-only

- **Pros**: no request and response messages to define; the CLI works when the agent is stopped
- **Cons**: an ad hoc `--sql` query bypasses the rule planner, so the original dialect can reach execution; completeness markers are computed in the agent and would have to be rebuilt in the CLI; every operator account needs read permission on the store files; the event store would have to be reopened in a shared concurrency mode, which redb supports only where the platform has file range locks
- **Why not**: it creates a second query path with weaker guarantees than the rule path, and every later front end would need the same duplicate

### Alternative 2: IPC for queries, direct reads for the audit ledger

- **Pros**: `audit verify` works without a running agent, which suits offline forensics
- **Cons**: two access models in one tool; operator accounts need read access to the ledger file
- **Why not**: the ledger reader already supports a read-only open beside procmond's writer, so the agent can serve verify, prove and export-checkpoint (it does not open the ledger yet); one model is simpler to secure and to test

## Consequences

### Positive

- Ad hoc queries go through the same planner and allowlist as rules, and carry the same completeness markers and exit codes.
- A later TUI or GUI is a second client of the same agent API, with no new data path.
- Only the agent's account needs read access to the store files.

### Negative

- `daemoneye-cli` does nothing useful when the agent is down, including reading historical data.
- T10 adds request and response messages to `ipc.proto` for every command group, including the three audit requests.
- `AGENTS.md` shows the CLI reading stores in its component table, its deployment diagram and its database table, and has to change.

### Risks

- An operator investigating a host whose agent will not start has no query tool. Troubleshooting a broken agent is the job of a separate diagnostic binary, if one is built; it is not a mode of `daemoneye-cli`. The `audit` verification functions stay in `daemoneye-lib`, so such a binary can verify a ledger offline without changing this decision.
