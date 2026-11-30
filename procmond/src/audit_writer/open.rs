//! Opening the ledger file: creation, the format check and the start-up consistency check.

use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use daemoneye_lib::audit::checkpoint::{Checkpoint, CheckpointVerdict, SignatureVerdict};
use daemoneye_lib::audit::entry::{Action, Entry, GENESIS_PREV_HASH};
use daemoneye_lib::audit::merkle::Frontier;
use daemoneye_lib::audit::signing::{KeyOutcome, resolve_key};
use daemoneye_lib::audit::tables::{
    AUDIT_CHECKPOINTS, AUDIT_FRONTIER, AUDIT_LEDGER, AUDIT_META, LEDGER_FORMAT_VERSION,
    META_FORMAT_VERSION,
};
use redb::backends::FileBackend;
use redb::{
    Builder, Database, DatabaseError, ReadableDatabase, ReadableTable as _,
    ReadableTableMetadata as _, StorageError,
};
use thiserror::Error;

use super::{LEDGER_CACHE_BYTES, Live, META_LAST_WAL_SEQ, Signing};

/// Why the writer will not touch the ledger file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum RefuseReason {
    #[error("the ledger file is locked by another handle")]
    Locked,
    #[error("permission denied opening the ledger file")]
    PermissionDenied,
    #[error("the file is not an audit ledger")]
    NotALedger,
    #[error("the ledger file format version is not supported")]
    UnsupportedFormat,
    #[error("the ledger's entries, checkpoints and frontier disagree")]
    Inconsistent,
    #[error("this platform cannot share a ledger between processes")]
    UnsupportedPlatform,
    #[error("the ledger could not be created or read")]
    Storage,
}

impl From<&DatabaseError> for RefuseReason {
    // redb's error enums are #[non_exhaustive], so `if` chains end in the explicit catch-all.
    fn from(err: &DatabaseError) -> Self {
        if matches!(err, DatabaseError::DatabaseAlreadyOpen) {
            return Self::Locked;
        }
        if matches!(err, DatabaseError::UpgradeRequired(_)) {
            return Self::UnsupportedFormat;
        }
        if matches!(err, DatabaseError::Storage(StorageError::Unsupported)) {
            return Self::UnsupportedPlatform;
        }
        if matches!(err, DatabaseError::Storage(StorageError::Corrupted(_))) {
            return Self::NotALedger;
        }
        if let DatabaseError::Storage(StorageError::Io(ref io)) = *err {
            if io.kind() == ErrorKind::PermissionDenied {
                return Self::PermissionDenied;
            }
            if io.kind() == ErrorKind::InvalidData {
                return Self::NotALedger;
            }
        }
        Self::Storage
    }
}

/// The key file's path: the ledger file name plus `.key`, in the same directory.
pub(super) fn key_path(ledger_path: &Path) -> PathBuf {
    let mut name = ledger_path.as_os_str().to_os_string();
    name.push(".key");
    PathBuf::from(name)
}

fn builder() -> Builder {
    let mut builder = Builder::new();
    builder.set_cache_size(LEDGER_CACHE_BYTES);
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    builder.set_concurrency_mode(redb::ConcurrencyMode::SingleWriter);
    builder
}

/// Create the empty ledger file; it is never observable wider than `0640`, whatever the umask.
/// On non-Unix the directory's inherited ACL applies.
fn create_new_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600)
    };
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o640))?
    };
    Ok(file)
}

/// Create and initialise a new ledger, or open the one that exists. A file already at the path
/// is never created over, truncated or replaced, and an empty one is refused like any other
/// non-ledger.
fn open_database(path: &Path) -> Result<Database, RefuseReason> {
    match create_new_file(path) {
        Ok(file) => {
            let created = FileBackend::new(file)
                .and_then(|backend| builder().create_with_backend(backend))
                .map_err(|err| RefuseReason::from(&err))
                .and_then(|db| init_tables(&db).map(|()| db));
            if created.is_err() {
                // Our own file, created a moment ago: an empty husk would refuse forever.
                let _removed = fs::remove_file(path);
            }
            created
        }
        Err(create) if create.kind() == ErrorKind::AlreadyExists => {
            preflight(path)?;
            builder()
                .open(path)
                .map_err(|open| RefuseReason::from(&open))
        }
        Err(err) if err.kind() == ErrorKind::PermissionDenied => {
            Err(RefuseReason::PermissionDenied)
        }
        Err(_err) => Err(RefuseReason::Storage),
    }
}

/// Check an existing file through a read-only handle first: opening it for writing makes redb
/// write to it, and a refused ledger must stay byte-identical. A file left unclean by a crash
/// cannot be read this way; redb repairs it on the writable open and the replay there decides.
fn preflight(path: &Path) -> Result<(), RefuseReason> {
    match builder().open_read_only(path) {
        Ok(db) => replay(&db).map(|_replayed| ()),
        Err(DatabaseError::RepairAborted) => Ok(()),
        Err(err) => Err(RefuseReason::from(&err)),
    }
}

fn init_tables(db: &Database) -> Result<(), RefuseReason> {
    let storage = |_err: redb::Error| RefuseReason::Storage;
    let txn = db.begin_write().map_err(|e| storage(e.into()))?;
    txn.open_table(AUDIT_LEDGER)
        .map_err(|e| storage(e.into()))?;
    txn.open_table(AUDIT_CHECKPOINTS)
        .map_err(|e| storage(e.into()))?;
    txn.open_table(AUDIT_FRONTIER)
        .map_err(|e| storage(e.into()))?;
    txn.open_table(AUDIT_META)
        .map_err(|e| storage(e.into()))?
        .insert(META_FORMAT_VERSION, LEDGER_FORMAT_VERSION)
        .map_err(|e| storage(e.into()))?;
    txn.commit().map_err(|e| storage(e.into()))
}

/// What the replay learned.
struct Replayed {
    last: Option<Entry>,
    tree: Frontier,
    last_wal_seq: Option<u64>,
}

/// Open the ledger and run the start-up checks. Returns the live writer and the action to
/// record first (a key was created, or the key failed), if any.
pub(super) fn open_live(
    path: &Path,
    signing_enabled: bool,
) -> Result<(Live, Option<Action>), RefuseReason> {
    let db = open_database(path)?;
    let replayed = replay(&db)?;
    let (signing, startup) = match resolve_key(
        signing_enabled,
        &key_path(path),
        replayed.tree.leaf_count() == 0,
    ) {
        KeyOutcome::Signer { signer, created } => {
            let action = created.then(|| Action::SigningKeyCreated {
                key_id: signer.key_id(),
            });
            (Signing::Signer(signer), action)
        }
        KeyOutcome::UnsignedByConfig => (Signing::ByConfig, None),
        KeyOutcome::KeyFailed(failure) => {
            tracing::warn!(reason = ?failure, "Audit signing key unusable; checkpoints are unsigned");
            (Signing::KeyFailed, Some(Action::SigningKeyFailed))
        }
    };
    let live = Live {
        db,
        last: replayed.last,
        tree: replayed.tree,
        last_wal_seq: replayed.last_wal_seq,
        missed: 0,
        signing,
        #[cfg(test)]
        inject_failures: std::sync::atomic::AtomicU32::new(0),
    };
    Ok((live, startup))
}

/// Format check, then the replay of every entry after the latest checkpoint.
fn replay<D: ReadableDatabase>(db: &D) -> Result<Replayed, RefuseReason> {
    let unreadable = |_err: redb::Error| RefuseReason::Storage;
    let read = db.begin_read().map_err(|e| unreadable(e.into()))?;
    let meta = read
        .open_table(AUDIT_META)
        .map_err(|_err| RefuseReason::NotALedger)?;
    let version = meta
        .get(META_FORMAT_VERSION)
        .map_err(|e| unreadable(e.into()))?
        .map(|guard| guard.value());
    if version != Some(LEDGER_FORMAT_VERSION) {
        return Err(RefuseReason::UnsupportedFormat);
    }
    let last_wal_seq = meta
        .get(META_LAST_WAL_SEQ)
        .map_err(|e| unreadable(e.into()))?
        .map(|guard| guard.value());
    let ledger = read
        .open_table(AUDIT_LEDGER)
        .map_err(|_err| RefuseReason::Inconsistent)?;
    let checkpoints = read
        .open_table(AUDIT_CHECKPOINTS)
        .map_err(|_err| RefuseReason::Inconsistent)?;
    let frontier_table = read
        .open_table(AUDIT_FRONTIER)
        .map_err(|_err| RefuseReason::Inconsistent)?;

    let (mut tree, mut prev, start) = match checkpoints.last().map_err(|e| unreadable(e.into()))? {
        None => (Frontier::new(), None, 0),
        Some((key, value)) => {
            let checkpoint =
                Checkpoint::decode(value.value()).map_err(|_err| RefuseReason::Inconsistent)?;
            check_checkpoint(&checkpoint, key.value())?;
            let anchor = checkpoint
                .tree_size
                .checked_sub(1)
                .ok_or(RefuseReason::Inconsistent)?;
            let entry = ledger
                .get(anchor)
                .map_err(|e| unreadable(e.into()))?
                .ok_or(RefuseReason::Inconsistent)
                .and_then(|row| decode_entry(row.value()))?;
            if entry.seq != anchor
                || entry.tree_size != checkpoint.tree_size
                || entry.root != checkpoint.root
            {
                return Err(RefuseReason::Inconsistent);
            }
            (checkpoint.frontier, Some(entry), checkpoint.tree_size)
        }
    };

    for row in ledger.range(start..).map_err(|e| unreadable(e.into()))? {
        let (key, value) = row.map_err(|e| unreadable(e.into()))?;
        let entry = decode_entry(value.value())?;
        let (expected_seq, expected_prev) = prev
            .as_ref()
            .map_or(Some((0, GENESIS_PREV_HASH)), |last| {
                last.seq.checked_add(1).map(|seq| (seq, last.entry_hash))
            })
            .ok_or(RefuseReason::Inconsistent)?;
        if key.value() != expected_seq
            || entry.seq != expected_seq
            || entry.prev_hash != expected_prev
        {
            return Err(RefuseReason::Inconsistent);
        }
        tree.append(entry.ledger_leaf())
            .map_err(|_err| RefuseReason::Inconsistent)?;
        if entry.tree_size != tree.leaf_count() || entry.root != tree.root() {
            return Err(RefuseReason::Inconsistent);
        }
        prev = Some(entry);
    }

    let stored = frontier_table
        .get(())
        .map_err(|e| unreadable(e.into()))?
        .map(|row| postcard::from_bytes::<Frontier>(row.value()))
        .transpose()
        .map_err(|_err| RefuseReason::Inconsistent)?;
    let frontier_agrees = stored
        .as_ref()
        .map_or_else(|| tree.leaf_count() == 0, |persisted| *persisted == tree);
    let rows = ledger.len().map_err(|e| unreadable(e.into()))?;
    if !frontier_agrees || rows != tree.leaf_count() {
        return Err(RefuseReason::Inconsistent);
    }
    Ok(Replayed {
        last: prev,
        tree,
        last_wal_seq,
    })
}

fn decode_entry(bytes: &[u8]) -> Result<Entry, RefuseReason> {
    let entry = Entry::decode(bytes).map_err(|_err| RefuseReason::Inconsistent)?;
    entry
        .verify_self()
        .map_err(|_err| RefuseReason::Inconsistent)?;
    Ok(entry)
}

fn check_checkpoint(checkpoint: &Checkpoint, key: u64) -> Result<(), RefuseReason> {
    let verdict = checkpoint.verify();
    let sound = matches!(
        verdict,
        CheckpointVerdict::Signature(
            SignatureVerdict::ValidSigned { .. }
                | SignatureVerdict::UnsignedByConfig
                | SignatureVerdict::UnsignedKeyFailed
        )
    );
    if sound && key == checkpoint.tree_size {
        Ok(())
    } else {
        Err(RefuseReason::Inconsistent)
    }
}
