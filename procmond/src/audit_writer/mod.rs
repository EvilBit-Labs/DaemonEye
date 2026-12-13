//! The audit ledger writer. procmond is the only process that opens the ledger file for writing.
//!
//! Synchronous and blocking by design: the caller runs it under `spawn_blocking`. Every append is
//! one redb write transaction holding the entry, the new frontier, any checkpoint that falls due
//! and the last committed WAL sequence, so a crash leaves the whole append or none of it. A
//! ledger that fails its start-up consistency check is never written: the writer refuses.
//!
//! The signing key sits beside the ledger as `<ledger file name>.key`.

mod open;
pub mod projection;
#[cfg(test)]
mod tests;

use std::path::Path;

use chrono::Utc;
use daemoneye_lib::audit::checkpoint::{Checkpoint, CheckpointError, is_checkpoint_due};
use daemoneye_lib::audit::entry::{Action, Entry, EntryError, GapReason, Kind};
use daemoneye_lib::audit::merkle::{Frontier, Hash};
use daemoneye_lib::audit::signing::{CheckpointSigner, SigningMode};
use daemoneye_lib::audit::tables::{AUDIT_CHECKPOINTS, AUDIT_FRONTIER, AUDIT_LEDGER, AUDIT_META};
use redb::{Database, ReadableDatabase as _, ReadableTable as _};
use thiserror::Error;

pub use open::RefuseReason;

/// Page cache for the ledger; redb's default is 1 GiB.
const LEDGER_CACHE_BYTES: usize = 4 * 1024 * 1024;

/// Key of the last committed WAL sequence in the metadata table.
const META_LAST_WAL_SEQ: &str = "last_wal_seq";

/// What the writer is doing, for health reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum WriterState {
    /// Appends commit normally.
    Committing,
    /// Appends are failing; `missed` of them have not been committed since the last success.
    Failing { missed: u64 },
    /// The ledger failed its start-up check and is never written.
    Refusing(RefuseReason),
}

/// Why one append did not commit.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CommitError {
    #[error("building the ledger entry failed: {0}")]
    Entry(#[from] EntryError),
    #[error("encoding a checkpoint failed: {0}")]
    Checkpoint(#[from] CheckpointError),
    #[error("encoding the frontier failed: {0}")]
    Frontier(postcard::Error),
    #[error("ledger row {0} already exists")]
    RowExists(u64),
    #[error("ledger storage failed: {0}")]
    Storage(Box<redb::Error>),
    #[cfg(test)]
    #[error("injected commit failure")]
    Injected,
}

fn storage<E: Into<redb::Error>>(error: E) -> CommitError {
    CommitError::Storage(Box::new(error.into()))
}

/// Why an append or checkpoint call returned no success.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AppendError {
    /// The ledger is refusing; nothing was attempted.
    #[error("audit ledger is refusing writes: {0}")]
    Refusing(RefuseReason),
    /// The commit failed and was counted as missed.
    #[error("audit ledger commit failed: {0}")]
    Failed(#[source] CommitError),
}

enum Signing {
    Signer(CheckpointSigner),
    ByConfig,
    KeyFailed,
}

impl Signing {
    const fn mode(&self) -> SigningMode<'_> {
        match *self {
            Self::Signer(ref signer) => SigningMode::Signed(signer),
            Self::ByConfig => SigningMode::UnsignedByConfig,
            Self::KeyFailed => SigningMode::UnsignedKeyFailed,
        }
    }
}

/// Entries and checkpoints built for one transaction, and the tree after them.
struct Pending {
    entries: Vec<Entry>,
    checkpoints: Vec<Checkpoint>,
    tree: Frontier,
}

struct Live {
    db: Database,
    last: Option<Entry>,
    tree: Frontier,
    last_wal_seq: Option<u64>,
    missed: u64,
    signing: Signing,
    #[cfg(test)]
    inject_failures: std::sync::atomic::AtomicU32,
}

enum Mode {
    Live(Box<Live>),
    Refusing(RefuseReason),
}

/// The single writer of one ledger file. Nothing here edits, removes or reorders an entry.
pub struct AuditWriter {
    mode: Mode,
}

impl AuditWriter {
    /// Open the ledger at `ledger_path`, creating it when no file exists. Never fails: a ledger
    /// that cannot be used yields a writer in the refusing state, and the file is left as found.
    #[must_use]
    pub fn open(ledger_path: &Path, signing_enabled: bool) -> Self {
        match open::open_live(ledger_path, signing_enabled) {
            Ok((live, startup)) => {
                let mut writer = Self {
                    mode: Mode::Live(Box::new(live)),
                };
                if let Some(action) = startup {
                    // A failure here is already counted and reported through `state`.
                    let _outcome = writer.append_action(action);
                }
                writer
            }
            Err(reason) => Self {
                mode: Mode::Refusing(reason),
            },
        }
    }

    /// Commit one collection cycle's batch together with the last WAL sequence it covers.
    pub fn append_batch(
        &mut self,
        first_seq: u64,
        last_seq: u64,
        count: u64,
        batch_root: Hash,
        recovered: bool,
    ) -> Result<(), AppendError> {
        let kind = Kind::Batch {
            first_seq,
            last_seq,
            count,
            batch_root,
            recovered,
        };
        self.append(kind, Some(last_seq))
    }

    /// Commit one action procmond took.
    pub fn append_action(&mut self, action: Action) -> Result<(), AppendError> {
        self.append(Kind::Action(action), None)
    }

    /// Commit a gap: `missed` things of the kind `reason` names were never recorded.
    pub fn append_gap(&mut self, missed: u64, reason: GapReason) -> Result<(), AppendError> {
        self.append(Kind::Gap { missed, reason }, None)
    }

    /// Write a checkpoint at the current tree size unless one already exists there.
    pub fn checkpoint_now(&mut self) -> Result<(), AppendError> {
        let live = match self.mode {
            Mode::Live(ref mut live) => live,
            Mode::Refusing(reason) => return Err(AppendError::Refusing(reason)),
        };
        live.checkpoint_now().map_err(AppendError::Failed)
    }

    fn append(&mut self, kind: Kind, wal_seq: Option<u64>) -> Result<(), AppendError> {
        match self.mode {
            Mode::Live(ref mut live) => live.append(kind, wal_seq).map_err(AppendError::Failed),
            Mode::Refusing(reason) => Err(AppendError::Refusing(reason)),
        }
    }

    /// Makes the next `count` commits fail.
    #[cfg(test)]
    pub(crate) fn fail_next_commits(&self, count: u32) {
        if let Mode::Live(ref live) = self.mode {
            live.inject_failures
                .store(count, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[must_use]
    pub const fn state(&self) -> WriterState {
        match self.mode {
            Mode::Live(ref live) if live.missed > 0 => WriterState::Failing {
                missed: live.missed,
            },
            Mode::Live(_) => WriterState::Committing,
            Mode::Refusing(reason) => WriterState::Refusing(reason),
        }
    }

    /// The highest WAL sequence a committed batch covers; survives restart.
    #[must_use]
    pub const fn last_wal_seq(&self) -> Option<u64> {
        match self.mode {
            Mode::Live(ref live) => live.last_wal_seq,
            Mode::Refusing(_) => None,
        }
    }

    /// Entries committed so far; `None` while refusing.
    #[must_use]
    pub const fn tree_size(&self) -> Option<u64> {
        match self.mode {
            Mode::Live(ref live) => Some(live.tree.leaf_count()),
            Mode::Refusing(_) => None,
        }
    }

    /// The ledger tree root; `None` while refusing.
    #[must_use]
    pub fn root(&self) -> Option<Hash> {
        match self.mode {
            Mode::Live(ref live) => Some(live.tree.root()),
            Mode::Refusing(_) => None,
        }
    }
}

impl Live {
    fn append(&mut self, kind: Kind, wal_seq: Option<u64>) -> Result<(), CommitError> {
        let mut kinds = Vec::with_capacity(2);
        if self.missed > 0 {
            kinds.push(Kind::Gap {
                missed: self.missed,
                reason: GapReason::CommitFailed,
            });
        }
        kinds.push(kind);
        match self.plan(kinds).and_then(|pending| {
            self.commit(&pending, wal_seq)?;
            Ok(pending)
        }) {
            Ok(pending) => {
                self.last = pending.entries.last().cloned().or_else(|| self.last.take());
                self.tree = pending.tree;
                self.last_wal_seq = wal_seq.or(self.last_wal_seq);
                self.missed = 0;
                Ok(())
            }
            Err(error) => {
                self.missed = self.missed.saturating_add(1);
                Err(error)
            }
        }
    }

    fn plan(&self, kinds: Vec<Kind>) -> Result<Pending, CommitError> {
        let now = Utc::now().timestamp_millis();
        let mut tree = self.tree.clone();
        let mut prev = self.last.clone();
        let mut entries = Vec::with_capacity(kinds.len());
        let mut checkpoints = Vec::new();
        for kind in kinds {
            let (entry, after) = Entry::next(prev.as_ref(), kind, now, &tree)?;
            if is_checkpoint_due(entry.tree_size) {
                checkpoints.push(Checkpoint::build(&after, now, self.signing.mode()));
            }
            tree = after;
            prev = Some(entry.clone());
            entries.push(entry);
        }
        Ok(Pending {
            entries,
            checkpoints,
            tree,
        })
    }

    fn commit(&self, pending: &Pending, wal_seq: Option<u64>) -> Result<(), CommitError> {
        let txn = self.db.begin_write().map_err(storage)?;
        {
            let mut ledger = txn.open_table(AUDIT_LEDGER).map_err(storage)?;
            for entry in &pending.entries {
                let bytes = entry.encode()?;
                if ledger
                    .insert(entry.seq, bytes.as_slice())
                    .map_err(storage)?
                    .is_some()
                {
                    return Err(CommitError::RowExists(entry.seq));
                }
            }
            let mut checkpoints = txn.open_table(AUDIT_CHECKPOINTS).map_err(storage)?;
            for checkpoint in &pending.checkpoints {
                let bytes = checkpoint.encode()?;
                checkpoints
                    .insert(checkpoint.tree_size, bytes.as_slice())
                    .map_err(storage)?;
            }
            let frontier = postcard::to_allocvec(&pending.tree).map_err(CommitError::Frontier)?;
            txn.open_table(AUDIT_FRONTIER)
                .map_err(storage)?
                .insert((), frontier.as_slice())
                .map_err(storage)?;
            if let Some(seq) = wal_seq {
                txn.open_table(AUDIT_META)
                    .map_err(storage)?
                    .insert(META_LAST_WAL_SEQ, seq)
                    .map_err(storage)?;
            }
        }
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::Relaxed;
            let left = self.inject_failures.load(Relaxed);
            if left > 0 {
                self.inject_failures.store(left.saturating_sub(1), Relaxed);
                return Err(CommitError::Injected);
            }
        }
        txn.commit().map_err(storage)
    }

    fn checkpoint_now(&self) -> Result<(), CommitError> {
        let size = self.tree.leaf_count();
        if size == 0 || self.has_checkpoint(size)? {
            return Ok(());
        }
        let now = Utc::now().timestamp_millis();
        let pending = Pending {
            entries: Vec::new(),
            checkpoints: vec![Checkpoint::build(&self.tree, now, self.signing.mode())],
            tree: self.tree.clone(),
        };
        self.commit(&pending, None)
    }

    fn has_checkpoint(&self, size: u64) -> Result<bool, CommitError> {
        let read = self.db.begin_read().map_err(storage)?;
        let table = read.open_table(AUDIT_CHECKPOINTS).map_err(storage)?;
        Ok(table.get(size).map_err(storage)?.is_some())
    }
}
