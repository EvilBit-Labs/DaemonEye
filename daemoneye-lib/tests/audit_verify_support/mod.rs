//! Builds real ledger files the way the writer lays them out, and tampers with them.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::missing_const_for_fn,
    clippy::unused_self,
    clippy::semicolon_outside_block,
    clippy::integer_division,
    clippy::wildcard_enum_match_arm,
    reason = "fixtures index and count fixed-size vectors"
)]

use std::path::{Path, PathBuf};

use daemoneye_lib::audit::checkpoint::{CHECKPOINT_INTERVAL, Checkpoint};
use daemoneye_lib::audit::entry::{Entry, GapReason, Kind};
use daemoneye_lib::audit::merkle::Frontier;
use daemoneye_lib::audit::reader::LedgerReader;
use daemoneye_lib::audit::signing::{CheckpointSigner, KeyOutcome, SigningMode, resolve_key};
use daemoneye_lib::audit::tables::{
    AUDIT_CHECKPOINTS, AUDIT_FRONTIER, AUDIT_LEDGER, AUDIT_META, LEDGER_FORMAT_VERSION,
    META_FORMAT_VERSION,
};
use daemoneye_lib::audit::verify::{Check, Failure, Report, Verification, VerifyOptions, verify};
use redb::{Builder, ConcurrencyMode, ReadableTable, Table};
use tempfile::TempDir;

const CACHE_BYTES: usize = 4 * 1024 * 1024;
const TS_STEP_MS: i64 = 10;

/// How one checkpoint is signed.
#[derive(Clone, Copy)]
pub enum Choice {
    Key(usize),
    Config,
}

/// What a built ledger contains.
#[derive(Clone, Copy)]
pub struct Spec {
    pub count: u64,
    /// Entries from this sequence on carry different payloads.
    pub salt_from: u64,
    /// This sequence gets a timestamp below its predecessor's.
    pub regress_at: Option<u64>,
    /// Signing choice for the checkpoint at the given tree size.
    pub choose: fn(u64) -> Choice,
}

impl Spec {
    pub fn signed(count: u64) -> Self {
        Self {
            count,
            salt_from: u64::MAX,
            regress_at: None,
            choose: |_size| Choice::Key(0),
        }
    }
}

/// Everything the writer would store.
pub struct Rows {
    pub entries: Vec<Entry>,
    pub checkpoints: Vec<Checkpoint>,
    pub frontier: Frontier,
}

/// A temp dir, two signing keys and a place for ledger files.
pub struct Workspace {
    dir: TempDir,
    signers: Vec<CheckpointSigner>,
}

pub fn interval() -> u64 {
    CHECKPOINT_INTERVAL
}

impl Workspace {
    pub fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let signers = (0..2)
            .map(
                |n| match resolve_key(true, &dir.path().join(format!("key-{n}")), true) {
                    KeyOutcome::Signer { signer, .. } => signer,
                    other => panic!("key {n} not created: {other:?}"),
                },
            )
            .collect();
        Self { dir, signers }
    }

    pub fn key_id(&self, index: usize) -> [u8; 32] {
        self.signers.get(index).unwrap().key_id()
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn build_rows(&self, spec: Spec) -> Rows {
        let mut entries: Vec<Entry> = Vec::new();
        let mut checkpoints = Vec::new();
        let mut frontier = Frontier::new();
        for seq in 0..spec.count {
            let salt = if seq >= spec.salt_from { 1000 } else { 0 };
            let kind = Kind::Gap {
                missed: seq + salt,
                reason: GapReason::CommitFailed,
            };
            let (entry, after) =
                Entry::next(entries.last(), kind, self.ts(spec, seq), &frontier).unwrap();
            entries.push(entry);
            frontier = after;
            let size = frontier.leaf_count();
            if size.is_multiple_of(CHECKPOINT_INTERVAL) {
                checkpoints.push(self.checkpoint(&frontier, (spec.choose)(size)));
            }
        }
        Rows {
            entries,
            checkpoints,
            frontier,
        }
    }

    fn ts(&self, spec: Spec, seq: u64) -> i64 {
        let base = i64::try_from(seq).unwrap() * TS_STEP_MS;
        if spec.regress_at == Some(seq) {
            0
        } else {
            base + 1_000
        }
    }

    fn checkpoint(&self, frontier: &Frontier, choice: Choice) -> Checkpoint {
        let mode = match choice {
            Choice::Key(index) => SigningMode::Signed(self.signers.get(index).unwrap()),
            Choice::Config => SigningMode::UnsignedByConfig,
        };
        Checkpoint::build(frontier, 5_000, mode)
    }

    /// Build and write a ledger file, closing the writer before returning.
    pub fn ledger(&self, name: &str, spec: Spec) -> PathBuf {
        let path = self.path(name);
        write_rows(&path, &self.build_rows(spec));
        path
    }
}

fn open_rw(path: &Path) -> redb::Database {
    Builder::new()
        .set_cache_size(CACHE_BYTES)
        .set_concurrency_mode(ConcurrencyMode::SingleWriter)
        .create(path)
        .unwrap()
}

pub fn write_rows(path: &Path, rows: &Rows) {
    let db = open_rw(path);
    let txn = db.begin_write().unwrap();
    {
        let mut ledger = txn.open_table(AUDIT_LEDGER).unwrap();
        for entry in &rows.entries {
            ledger
                .insert(entry.seq, entry.encode().unwrap().as_slice())
                .unwrap();
        }
        let mut checkpoints = txn.open_table(AUDIT_CHECKPOINTS).unwrap();
        for checkpoint in &rows.checkpoints {
            checkpoints
                .insert(
                    checkpoint.tree_size,
                    checkpoint.encode().unwrap().as_slice(),
                )
                .unwrap();
        }
        let frontier = postcard::to_allocvec(&rows.frontier).unwrap();
        txn.open_table(AUDIT_FRONTIER)
            .unwrap()
            .insert((), frontier.as_slice())
            .unwrap();
        txn.open_table(AUDIT_META)
            .unwrap()
            .insert(META_FORMAT_VERSION, LEDGER_FORMAT_VERSION)
            .unwrap();
    }
    txn.commit().unwrap();
}

/// A file redb created and nothing else: no tables at all.
pub fn create_bare(path: &Path) {
    drop(open_rw(path));
}

/// Reopen the ledger for writing, apply `edit` to the entry and checkpoint tables, and close.
pub fn edit(
    path: &Path,
    edit: impl FnOnce(&mut Table<'_, u64, &[u8]>, &mut Table<'_, u64, &[u8]>),
) {
    let db = open_rw(path);
    let txn = db.begin_write().unwrap();
    {
        let mut ledger = txn.open_table(AUDIT_LEDGER).unwrap();
        let mut checkpoints = txn.open_table(AUDIT_CHECKPOINTS).unwrap();
        edit(&mut ledger, &mut checkpoints);
    }
    txn.commit().unwrap();
}

/// Replace entry `seq` with the result of `change` applied to its decoded form.
pub fn change_entry(path: &Path, seq: u64, change: impl FnOnce(&mut Entry)) {
    edit(path, |ledger, _checkpoints| {
        let mut entry = Entry::decode(ledger.get(seq).unwrap().unwrap().value()).unwrap();
        change(&mut entry);
        ledger
            .insert(seq, entry.encode().unwrap().as_slice())
            .unwrap();
    });
}

pub fn run(path: &Path, options: &VerifyOptions<'_>) -> Verification {
    verify(&LedgerReader::open(path).unwrap(), options).unwrap()
}

pub fn consistent(path: &Path) -> Report {
    match run(path, &VerifyOptions::new()) {
        Verification::Consistent(report) => report,
        other => panic!("expected a consistent ledger, got {other:?}"),
    }
}

pub fn failure(verification: Verification) -> (u64, Check) {
    match verification {
        Verification::Failed(Failure { at, check, .. }) => (at, check),
        other => panic!("expected a failure, got {other:?}"),
    }
}

pub fn reader(path: &Path) -> LedgerReader {
    LedgerReader::open(path).unwrap()
}
