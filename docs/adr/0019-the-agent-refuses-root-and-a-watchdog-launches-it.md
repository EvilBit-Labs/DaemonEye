# ADR-0019: The agent refuses root, and a root watchdog launches it

**Date**: 2026-12-29 **Status**: accepted **Deciders**: UncleSp1d3r

## Context

The agent has the largest attack surface in DaemonEye: it parses detection rules, delivers alerts over the network, serves the CLI and runs the broker. Collectors need root to observe the host and are meant to expose almost nothing. Nothing enforced that split. The agent ran as whatever account started it, its privilege drop was a stub that reported success, and it built collector launch commands from RPC messages.

The goal is that a compromised agent, or hostile input that reaches it, cannot become code execution as root.

## Decision

1. The agent holds no privileged code. It refuses to start when its real or effective user or group is 0, when group 0 is among its supplementary groups, or, on Windows, when its token is elevated. It never changes its own identity.
2. No privileged process lets input that a less privileged account can produce decide which program it runs, its arguments or environment, or a path it writes to.
3. On Unix a small root watchdog launches the agent under a non-root account and collectors as root from a root-owned list, and restarts them. The agent launches nothing. The watchdog is planned, not built; see [#193](https://github.com/EvilBit-Labs/DaemonEye/issues/193).
4. The threat is hostile input and a compromised agent account. An administrator who deliberately misconfigures the host is not the adversary, so checks whose only trigger is a deliberate root action are not built. The agent does not inspect Linux capabilities or saved ids, and path checks read owner and mode bits, not access-control lists.

## Alternatives Considered

### Alternative 1: The agent starts as root and drops privileges

- **Pros**: one binary; works with no other component
- **Cons**: the most exposed process carries `chown` and identity-switching code and runs as root during startup
- **Why not**: a bug before or in the drop is root code execution in the component that parses untrusted input

### Alternative 2: The OS service manager launches everything

- **Pros**: no new privileged code
- **Cons**: three service managers to support; hosts without one are not covered
- **Why not**: restart and launch policy would differ per platform, and the agent would still need a way to ask for a collector restart

### Alternative 3: The unprivileged agent launches collectors through file capabilities

- **Pros**: no root parent process
- **Cons**: the process with the largest attack surface decides how privileged binaries run
- **Why not**: it inverts the trust direction this decision sets

## Consequences

### Positive

- The agent's dependency tree contains no identity-changing call.
- Request-supplied environment, working directory and arguments are gone from the collector start path on every platform.

### Negative

- A Windows service running as LocalSystem refuses to start until it is installed under a non-admin account.
- Until the watchdog and its admission step land, no Unix collector is admitted by the agent.
- An agent granted Linux capabilities by an administrator is not refused.

### Risks

- The watchdog is new root code. Mitigation: it is to link neither the broker nor any parser, take one fixed-format message from the agent, and read its launch list once from a root-owned file.
