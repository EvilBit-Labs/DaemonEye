# T8 · M5 — Audit ledger (persisted, Merkle proofs, signed checkpoints)

**Milestone:** M5 · **Backlog:** T10 (#42)

## Scope

**In:**

- Move ledger persistence into procmond: append-only `AUDIT_LEDGER`/`AUDIT_CHECKPOINTS`/`AUDIT_FRONTIER` in a separate redb (write-only handle, `0640`, `daemoneye` group).
- Inclusion proofs from an RFC 6962 Merkle tree over BLAKE3 (`rs_merkle` is a test oracle only), persisted-frontier checkpoints, Ed25519-signed checkpoints (key `0400`, `secrecy`/`zeroize`). See ADR-0016.
- Commit each collection cycle's recorded events (one batch entry per cycle: first and last WAL sequence, count, Merkle root over each sanitised event's hash) and procmond's security-relevant actions (start, privileges detected, config update received, executable-hash drift, clean stop, signing key created or failed).
- Chain verification + recovery/consistency check; library functions `verify`, `prove`, `export_checkpoint` and the batch check, over a read-only handle.
- Local evidence only: anchoring checkpoints off the host is outside this repo.

**Out:** the agent IPC surface and CLI command surface for audit verify/prove/checkpoint (T10); tying stored rows to batch entries (T12); entries for actions that originate in the agent.

## Spec references

- spec/full/specs/Core_Flows\_—\_DaemonEye_Operator_Journeys.md (Flow 6)
- spec/full/specs/Tech_Plan\_—_DaemonEye_Core_Monitoring_(v1.0_priority_areas).md(Audit ledger DB, read path)
- requirements R7.1–R7.6

## Key touchpoints

- file:daemoneye-lib/src/audit/ — Merkle tree, entries, event hash, checkpoints, signing, read-only reader, verification. `crypto.rs` keeps BLAKE3 hashing and the hash-chained entry encoding.
- procmond — `audit_writer` module owns the only writable handle; the commit hooks sit in the collection cycle and the start/stop path; separate redb file (`AUDIT_LEDGER`/`AUDIT_CHECKPOINTS`/`AUDIT_FRONTIER`), `0640`; the `daemoneye` group is assigned with privilege drop (T9). Only broker-connected (actor) mode keeps a ledger.
- Readers open the ledger **read-only** through `daemoneye-lib`; the agent/CLI request path is T10.
- Deps present: `blake3`. New deps: `ed25519-dalek` (signing), `secrecy`/`zeroize` (key handling); key file `0400` under procmond UID.
- Reference: Tech Plan "Audit ledger DB" + design.md "Audit Ledger" + ADR-0016.

## Testing & quality gates

- `cargo clippy --workspace -- -D warnings`, `cargo fmt --all --check` clean; new crypto deps pass `cargo deny`/`cargo audit`.
- Crypto tests: chain verify, tamper detection pinpointing first bad entry, offline inclusion-proof verification, checkpoint signature verify, recovery from frontier; canonical-serialization stability test.

## Dependencies

T3 (redb codecs/patterns established).

## Acceptance criteria

- Tamper-evident chain verifies; inclusion proofs verify offline from `(root, index, total, leaf_hash, siblings[])`; signed checkpoints exportable.
- Tampering detected and pinpointed to first bad entry; recovery replays from latest checkpoint frontier.
