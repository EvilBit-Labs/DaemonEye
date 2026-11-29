//! Read-only access to a ledger file: entries, checkpoints and the format version.
//!
//! Every call opens one short read transaction and closes it before returning. Nothing here
//! writes, and every row is treated as untrusted bytes.

use std::error::Error as StdError;
use std::path::Path;

use redb::{
    Key, ReadOnlyDatabase, ReadOnlyTable, ReadTransaction, ReadableDatabase, ReadableTable,
    TableDefinition, TableError, Value,
};
use thiserror::Error;

use super::LedgerReadError;
use super::checkpoint::{Checkpoint, CheckpointError};
use super::db::open_ledger_read_only;
use super::entry::{Entry, EntryError};
use super::tables::{
    AUDIT_CHECKPOINTS, AUDIT_LEDGER, AUDIT_META, LEDGER_FORMAT_VERSION, META_FORMAT_VERSION,
};

/// Page cache for a reading handle; the ledger is read once, front to back.
const READER_CACHE_BYTES: usize = 4 * 1024 * 1024;
/// Rows copied out of one read transaction when streaming entries.
const PAGE_ROWS: usize = 256;

/// Why a ledger could not be read.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ReaderError {
    #[error(transparent)]
    Open(#[from] LedgerReadError),
    #[error(
        "ledger file format version {found} is not supported (this build reads {LEDGER_FORMAT_VERSION})"
    )]
    UnsupportedFormat { found: u64 },
    #[error("ledger holds rows but no format version")]
    MissingFormatVersion,
    #[error("ledger storage read failed: {0}")]
    Storage(#[source] Box<dyn StdError + Send + Sync>),
    #[error("entry row {seq} cannot be decoded: {source}")]
    CorruptEntry {
        seq: u64,
        #[source]
        source: EntryError,
    },
    #[error("checkpoint row {tree_size} cannot be decoded: {source}")]
    CorruptCheckpoint {
        tree_size: u64,
        #[source]
        source: CheckpointError,
    },
}

fn storage<E: StdError + Send + Sync + 'static>(error: E) -> ReaderError {
    ReaderError::Storage(Box::new(error))
}

/// A table that has not been created yet reads as empty.
fn open_table<K: Key + 'static, V: Value + 'static>(
    txn: &ReadTransaction,
    definition: TableDefinition<'static, K, V>,
) -> Result<Option<ReadOnlyTable<K, V>>, ReaderError> {
    match txn.open_table(definition) {
        Ok(table) => Ok(Some(table)),
        Err(TableError::TableDoesNotExist(_name)) => Ok(None),
        Err(other) => Err(storage(other)),
    }
}

/// A read-only handle on a ledger file.
pub struct LedgerReader {
    db: ReadOnlyDatabase,
}

impl std::fmt::Debug for LedgerReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LedgerReader").finish_non_exhaustive()
    }
}

impl LedgerReader {
    /// Open the ledger at `path` and check its format version. A freshly created file with no
    /// rows has no version row yet and opens fine.
    pub fn open(path: &Path) -> Result<Self, ReaderError> {
        let reader = Self {
            db: open_ledger_read_only(path, READER_CACHE_BYTES)?,
        };
        reader.check_format()?;
        Ok(reader)
    }

    fn begin(&self) -> Result<ReadTransaction, ReaderError> {
        self.db.begin_read().map_err(storage)
    }

    fn check_format(&self) -> Result<(), ReaderError> {
        let txn = self.begin()?;
        let version = match open_table(&txn, AUDIT_META)? {
            Some(table) => table
                .get(META_FORMAT_VERSION)
                .map_err(storage)?
                .map(|guard| guard.value()),
            None => None,
        };
        match version {
            Some(found) if found == LEDGER_FORMAT_VERSION => Ok(()),
            Some(found) => Err(ReaderError::UnsupportedFormat { found }),
            None => {
                let has_entries = match open_table(&txn, AUDIT_LEDGER)? {
                    Some(table) => table.first().map_err(storage)?.is_some(),
                    None => false,
                };
                let has_checkpoints = match open_table(&txn, AUDIT_CHECKPOINTS)? {
                    Some(table) => table.first().map_err(storage)?.is_some(),
                    None => false,
                };
                if has_entries || has_checkpoints {
                    Err(ReaderError::MissingFormatVersion)
                } else {
                    Ok(())
                }
            }
        }
    }

    /// One more than the highest stored sequence; 0 for an empty ledger. A ledger with holes
    /// still reports its high end, so the holes show up as verification failures.
    pub fn entry_count(&self) -> Result<u64, ReaderError> {
        let txn = self.begin()?;
        let Some(table) = open_table(&txn, AUDIT_LEDGER)? else {
            return Ok(0);
        };
        let last = table.last().map_err(storage)?;
        Ok(last.map_or(0, |(key, _value)| key.value().saturating_add(1)))
    }

    /// The decoded entry stored under `seq`.
    pub fn entry(&self, seq: u64) -> Result<Option<Entry>, ReaderError> {
        let txn = self.begin()?;
        let Some(table) = open_table(&txn, AUDIT_LEDGER)? else {
            return Ok(None);
        };
        let Some(row) = table.get(seq).map_err(storage)? else {
            return Ok(None);
        };
        Entry::decode(row.value())
            .map(Some)
            .map_err(|source| ReaderError::CorruptEntry { seq, source })
    }

    /// Raw entry rows with keys at or above `from`, in key order, read a page per transaction.
    /// Memory is one page: `PAGE_ROWS` rows, however long the ledger.
    #[must_use]
    pub fn entries(&self, from: u64) -> EntryRows<'_> {
        EntryRows {
            reader: self,
            next_key: from,
            page: Vec::new().into_iter(),
            exhausted: false,
        }
    }

    /// The smallest checkpoint tree size at or above `from`.
    pub fn next_checkpoint_size(&self, from: u64) -> Result<Option<u64>, ReaderError> {
        let txn = self.begin()?;
        let Some(table) = open_table(&txn, AUDIT_CHECKPOINTS)? else {
            return Ok(None);
        };
        let mut range = table.range(from..).map_err(storage)?;
        match range.next() {
            Some(row) => Ok(Some(row.map_err(storage)?.0.value())),
            None => Ok(None),
        }
    }

    /// The checkpoint stored for `tree_size`.
    pub fn checkpoint(&self, tree_size: u64) -> Result<Option<Checkpoint>, ReaderError> {
        let txn = self.begin()?;
        let Some(table) = open_table(&txn, AUDIT_CHECKPOINTS)? else {
            return Ok(None);
        };
        let Some(row) = table.get(tree_size).map_err(storage)? else {
            return Ok(None);
        };
        Checkpoint::decode(row.value())
            .map(Some)
            .map_err(|source| ReaderError::CorruptCheckpoint { tree_size, source })
    }

    /// Every checkpoint tree size, in order. One per interval, so small.
    pub fn checkpoint_sizes(&self) -> Result<Vec<u64>, ReaderError> {
        let txn = self.begin()?;
        let Some(table) = open_table(&txn, AUDIT_CHECKPOINTS)? else {
            return Ok(Vec::new());
        };
        table
            .iter()
            .map_err(storage)?
            .map(|row| row.map(|(key, _value)| key.value()).map_err(storage))
            .collect()
    }

    /// The checkpoint with the largest tree size.
    pub fn latest_checkpoint(&self) -> Result<Option<Checkpoint>, ReaderError> {
        let size = {
            let txn = self.begin()?;
            let Some(table) = open_table(&txn, AUDIT_CHECKPOINTS)? else {
                return Ok(None);
            };
            let last = table.last().map_err(storage)?;
            last.map(|(key, _value)| key.value())
        };
        size.map_or(Ok(None), |tree_size| self.checkpoint(tree_size))
    }
}

/// Raw `(sequence, bytes)` entry rows, loaded one page at a time.
pub struct EntryRows<'a> {
    reader: &'a LedgerReader,
    next_key: u64,
    page: std::vec::IntoIter<(u64, Vec<u8>)>,
    exhausted: bool,
}

impl EntryRows<'_> {
    fn load_page(&self) -> Result<Vec<(u64, Vec<u8>)>, ReaderError> {
        let txn = self.reader.begin()?;
        let Some(table) = open_table(&txn, AUDIT_LEDGER)? else {
            return Ok(Vec::new());
        };
        let mut rows = Vec::with_capacity(PAGE_ROWS);
        for row in table
            .range(self.next_key..)
            .map_err(storage)?
            .take(PAGE_ROWS)
        {
            let (key, value) = row.map_err(storage)?;
            rows.push((key.value(), value.value().to_vec()));
        }
        Ok(rows)
    }
}

impl Iterator for EntryRows<'_> {
    type Item = Result<(u64, Vec<u8>), ReaderError>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(row) = self.page.next() {
            return Some(Ok(row));
        }
        if self.exhausted {
            return None;
        }
        let rows = match self.load_page() {
            Ok(rows) => rows,
            Err(error) => {
                self.exhausted = true;
                return Some(Err(error));
            }
        };
        self.exhausted = rows.len() < PAGE_ROWS;
        self.next_key = rows
            .last()
            .map_or(self.next_key, |&(key, _)| key.saturating_add(1));
        self.page = rows.into_iter();
        self.page.next().map(Ok)
    }
}
