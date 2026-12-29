# ADR-0018: Detection rules are written in restricted SQL

**Date**: 2026-12-28 **Status**: accepted **Deciders**: UncleSp1d3r

## Context

A design review asked whether rules should stay in a modified SQL or move to a purpose-built DSL or to TypeScript. Rule load is the security decision point: the validator admits a single `SELECT`, seven allowlisted functions and bounded subquery depth, and refuses any rule the planner cannot lower (ADR-0009). The planner derives collector pushdown tasks from the rule's predicates, and the derived SQL runs in DataFusion (ADR-0006).

The dialect extensions `AUTO JOIN` and `WHEN` are deferred past v1.0, so the v1.0 language is a subset of standard SQL, not a modified one.

## Decision

Detection rules are written as restricted SQL `SELECT` statements. v1.0 adds no rule language beside it, and operators use the same language for ad hoc queries.

## Alternatives Considered

### Alternative 1: TypeScript rules

- **Pros**: familiar to many engineers; arbitrary logic, including sequences and state
- **Cons**: needs a script runtime inside the agent; pushdown cannot be derived from imperative code; termination and memory can only be bounded at run time
- **Why not**: it replaces a load-time decision with run-time containment, in the component that reads all telemetry

### Alternative 2: A purpose-built DSL

- **Pros**: syntax shaped for process lineage and time windows
- **Cons**: a new parser, documentation and tooling; it would lower to the same plan
- **Why not**: it buys syntax only, and operators lose having one language for rules and for hunting

### Alternative 3: Sigma as the native format

- **Pros**: an existing community rule corpus
- **Cons**: joins and parent/child correlation are the core use case and sit outside what its matching model expresses well
- **Why not**: better served as an import converter that emits SQL, which stays a post-v1.0 candidate

## Consequences

### Positive

- The allowlist, the refuse-what-cannot-be-lowered rule and pushdown derivation all keep working unchanged.
- One language covers rules and operator queries.

### Negative

- Aggregates, `GROUP BY` and `HAVING` are refused at load today.
- "A then B within N seconds" and multi-generation ancestry are awkward to express.
- No community rule format loads directly.

### Risks

- The rules wanted at v1.0 may turn out to be ones the validator refuses. Mitigation: write a handful of representative rules in the current dialect before the bundle format is fixed, and count the refusals.
