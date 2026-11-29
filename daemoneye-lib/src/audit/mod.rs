//! Audit ledger read access. The writer lives in another crate; this module only reads.

mod db;

pub use db::{LedgerReadError, open_ledger_read_only};
