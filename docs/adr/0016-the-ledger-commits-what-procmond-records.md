# ADR-0016: The ledger commits what procmond records

**Date**: 2026-11-28 **Status**: accepted **Deciders**: UncleSp1d3r

## Context

DaemonEye observes an adversary who alters logs, and the docs promise that what a collector saw is kept in alter-evident form. Before this decision nothing delivered it: the ledger type was an in-memory list that no production code wrote to, and its inclusion-proof function returned an empty list. procmond's first record of an observation is its write-ahead log (WAL), whose entries carry a CRC32. A CRC catches corruption, not alteration, because whoever edits an entry can recompute it.

The upstream documents disagreed on coverage: "all events", "security-relevant events", and a log file rather than a database table. Process records also do not reach the agent's event store from procmond yet, so a ledger anchored in the agent would commit nothing real.

## Decision

procmond writes a hash-chained RFC 6962 Merkle ledger in its own redb file. Each entry commits one collection cycle's recorded events (first and last WAL sequence, count and a Merkle root over each sanitised event's hash) or one action procmond took. Checkpoints every 64 entries are signed with an Ed25519 key that sits beside the ledger. The ledger is local evidence of alteration; it does not claim to prove integrity against someone who can write both files.

## Alternatives Considered

### Alternative 1: Commit only security-relevant actions

- **Pros**: tiny ledger; matches the original requirement wording.
- **Cons**: the observations themselves stay in a log whose only protection is a CRC.
- **Why not**: the point of the tree is to make the first record of what procmond observed alter-evident.

### Alternative 2: One ledger leaf per event

- **Pros**: an alteration localises to one event.
- **Cons**: ledger growth proportional to event volume.
- **Why not**: a batch root localises an alteration to one collection cycle, which is enough. Per-event leaves can be added if examiners need them.

### Alternative 3: Commit when the agent receives or stores the record

- **Pros**: ties the ledger to what the agent holds.
- **Cons**: the enumeration RPC returns no records today and the agent stores nothing procmond publishes, so the ledger would be empty.
- **Why not**: committing where procmond observes works whichever transport delivers records later. Events are committed whether or not the broker accepted them: the ledger records what was observed, not what was delivered.

### Alternative 4: `rs_merkle` as the production tree

- **Pros**: no tree code to own.
- **Cons**: it keeps every leaf and a clone of every commit in memory, cannot save or restore its state, and applies no leaf or node prefix.
- **Why not**: the writer must hold memory proportional to the logarithm of the entry count and survive a restart from a persisted frontier. The tree is hand-rolled to RFC 6962 over BLAKE3 and `rs_merkle` is a dev-dependency used as a test oracle.

### Alternative 5: Any process may write the ledger

- **Pros**: the agent could record its own actions.
- **Cons**: the agent holds more privilege and a compromised agent could forge history.
- **Why not**: only procmond opens the file for writing, and the function that does so lives in the procmond crate. The library offers a read-only open.

### Alternative 6: Pin the first key or latest checkpoint in the agent

- **Pros**: would expose a ledger rebuilt under a new key.
- **Cons**: new stored state, and no help if the attacker also holds the agent's store.
- **Why not**: verification reports every key id and every signed-to-unsigned or key change, and accepts a trusted key id, which pins the signer, or a trusted checkpoint kept off the host, which pins the history.

### Alternative 7: Stop collecting when the ledger fails

- **Pros**: no unrecorded observations.
- **Cons**: losing visibility is worse than a recorded gap.
- **Why not**: collection continues, health reports degraded and names the ledger, and the next entry written records how many commits were missed.

## Consequences

### Positive

- An alteration to a committed entry, a root or a checkpoint is detected from the ledger alone, and a set of event records can be checked against the batch entry that committed it.
- One writer and any number of read-only readers share the file; CI proves this on Linux, macOS and Windows.
- No per-event growth: the ledger grows with cycles and actions.

### Negative

- Someone with root on the host who holds the signing key can rewrite the whole ledger consistently. The rewrite keeps the same key id, so only a checkpoint taken with `export_checkpoint` and kept off the host detects it, and only for the history it covers. A trusted key id detects a ledger rebuilt under a different key, with signing off, or with no checkpoint. Entries after the last checkpoint are not signed. Off-box anchoring belongs to the commercial tiers, which extend this foundation, are sold separately and are not in this repo.
- The signing key is created only for an empty ledger and never regenerated. A missing or too-wide key file on a non-empty ledger yields unsigned checkpoints.
- An inclusion proof binds a leaf to a root. A changed stated total is not always detected: index 0 of 3 and index 0 of 4 can both verify.
- Only broker-connected (actor) mode keeps a ledger. Standalone mode has no WAL to commit from and records nothing.
- redb's single-writer mode needs byte-range locks. On platforms without them (for example FreeBSD) procmond still writes the ledger, in redb's default mode, but the read-only handle reports the platform as unsupported, so verification is not available there. That path has no CI coverage.
- The WAL keeps a delivered file until the ledger has committed past it, so a crash before a cycle's batch commits leaves its events for recovery at the next start. Two cases are not covered: while the ledger is failing or refusing the WAL keeps nothing back, so that its failure cannot fill the disk; and a WAL file that cannot be read at start-up is not recovered. That file, and any file holding a damaged entry, is renamed with a `.quarantined` suffix, and the ledger records a gap entry counting the files set aside, which may hold events no batch covers. That count is held in memory, so a crash or a failed write before it is recorded leaves no gap entry. The newest eight quarantined files are kept; a deletion error can leave more until the next prune.

### Risks

- The batch check needs every field of the hashed projection. The projection includes the executable hash, its algorithm and the collection time, which the wire event to the agent does not carry today; the end-to-end integration work must extend the wire event or it cannot recompute batch roots.
- A ledger that refuses to open stays refused until an operator moves the ledger and key files aside and restarts procmond; see [security](../src/security.md). The files are moved, never deleted, so the evidence survives.
