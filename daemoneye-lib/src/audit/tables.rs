//! The ledger file's table layout, shared by the writer in procmond and the readers here.
//!
//! Values are the versioned byte encodings produced by `Entry::encode`, `Checkpoint::encode`
//! and the serialised `Frontier`; redb never sees the record types.

use redb::TableDefinition;

/// Ledger entries, keyed by sequence number.
pub const AUDIT_LEDGER: TableDefinition<'static, u64, &'static [u8]> =
    TableDefinition::new("audit_ledger");

/// Checkpoints, keyed by the tree size they cover.
pub const AUDIT_CHECKPOINTS: TableDefinition<'static, u64, &'static [u8]> =
    TableDefinition::new("audit_checkpoints");

/// The current frontier of the ledger tree: one row.
pub const AUDIT_FRONTIER: TableDefinition<'static, (), &'static [u8]> =
    TableDefinition::new("audit_frontier");

/// Ledger file metadata: one row per key in [`META_FORMAT_VERSION`].
pub const AUDIT_META: TableDefinition<'static, &'static str, u64> =
    TableDefinition::new("audit_meta");

/// Key of the ledger file format version in [`AUDIT_META`].
pub const META_FORMAT_VERSION: &str = "format_version";

/// The ledger file format this build reads and writes.
pub const LEDGER_FORMAT_VERSION: u64 = 1;
