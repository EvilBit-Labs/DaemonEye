//! Verification of a ledger: the hash chain, the Merkle roots, checkpoints and their signatures.
//!
//! A `Consistent` result means the ledger agrees with itself. It is not proof of integrity: see
//! [`CAVEAT`].

use std::fmt;

use thiserror::Error;

use super::checkpoint::CheckpointVerdict;
use super::checkpoint::{ExportBlob, SignatureVerdict};
use super::entry::{Entry, GENESIS_PREV_HASH};
use super::merkle::{self, Frontier, Hash, MerkleError, Proof};
use super::reader::{LedgerReader, ReaderError};
use super::signing::KeyId;

/// Timestamp regressions listed individually; further ones are only counted.
pub const MAX_TIMESTAMP_NOTES: usize = 1024;

/// What a consistent result does and does not show.
pub const CAVEAT: &str = "The ledger agrees with itself. Anyone able to write both the ledger \
file and the signing key file could have rebuilt every entry, root, checkpoint and signature under \
the same key id. A trusted key id detects a ledger rebuilt under a different key or with signing \
off; it does not detect a same-key rewrite or a cut back to an earlier checkpoint. Only a \
checkpoint kept off the host does, and only for the history it covers. Entries after the last \
checkpoint are not signed.";

/// The seven internal checks, in the order they are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum Check {
    /// Sequences are not consecutive from 0, or a row's key differs from its sequence.
    SequenceGap,
    /// An entry cannot be decoded or its hash does not match its content.
    EntryHash,
    /// An entry's `prev_hash` is not the previous entry's hash.
    ChainLink,
    /// An entry's recorded tree size or root differs from the recomputed one.
    MerkleRoot,
    /// A checkpoint is missing, undecodable, or disagrees with the recomputed tree.
    CheckpointRoot,
    /// A checkpoint's signature does not verify.
    CheckpointSignature,
    /// A checkpoint is not signed by the trusted key id.
    CheckpointKey,
}

impl Check {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SequenceGap => "sequence gap",
            Self::EntryHash => "entry hash",
            Self::ChainLink => "chain link",
            Self::MerkleRoot => "Merkle root",
            Self::CheckpointRoot => "checkpoint root",
            Self::CheckpointSignature => "checkpoint signature",
            Self::CheckpointKey => "checkpoint key",
        }
    }
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The first check that failed. `at` is the entry sequence, or the tree size of the checkpoint
/// for the three checkpoint checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Failure {
    /// Entry sequence, or checkpoint tree size.
    pub at: u64,
    /// The check that failed.
    pub check: Check,
}

/// How a checkpoint was signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum CheckpointSigning {
    /// Carries a valid signature from this key.
    Signed { key_id: KeyId },
    /// Signing was off; the checkpoint carries no signature.
    UnsignedByConfig,
    /// Signing was on but the key failed to load; the checkpoint carries no signature.
    UnsignedKeyFailed,
}

/// One checkpoint that passed every check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct CheckpointSummary {
    /// Entries covered by the checkpoint.
    pub tree_size: u64,
    /// How the checkpoint was signed.
    pub signing: CheckpointSigning,
}

/// What a ledger that agrees with itself looks like. [`Report::caveat`] says what that is
/// worth; show it with the result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Report {
    /// Entries read. Those after the last checkpoint are covered by no signature.
    pub entry_count: u64,
    /// The root recomputed from every entry; the empty-tree root for an empty ledger.
    pub final_root: Hash,
    /// Every checkpoint in tree-size order; signed only up to the last one.
    pub checkpoints: Vec<CheckpointSummary>,
    /// Tree sizes of checkpoints signed by a different key than the previous signed one.
    pub key_changes: Vec<u64>,
    /// Tree sizes of the first unsigned checkpoint after a signed one.
    pub signing_downgrades: Vec<u64>,
    /// Sequences whose timestamp is below their predecessor's; at most [`MAX_TIMESTAMP_NOTES`].
    pub timestamp_regressions: Vec<u64>,
    /// How many regressions there were in all.
    pub timestamp_regression_count: u64,
}

impl Report {
    /// What a consistent result does and does not show.
    #[must_use]
    pub const fn caveat(&self) -> &'static str {
        CAVEAT
    }

    /// The checkpoint with the largest tree size.
    #[must_use]
    pub fn latest_checkpoint(&self) -> Option<&CheckpointSummary> {
        self.checkpoints.last()
    }
}

/// How a ledger that agrees with itself disagrees with what the caller brought.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum TrustedDisagreement {
    /// The ledger holds fewer entries than the trusted checkpoint covers: truncation.
    LedgerShorter {
        ledger_entries: u64,
        trusted_tree_size: u64,
    },
    /// The root recomputed at the trusted checkpoint's size is not the trusted root.
    RootMismatch { tree_size: u64 },
    /// A key id was trusted but the ledger holds no checkpoint, so nothing in it is signed by
    /// that key: emptied, rebuilt short, or never checkpointed.
    NoCheckpointForTrustedKey { ledger_entries: u64 },
}

/// The outcome of [`verify`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum Verification {
    /// The ledger agrees with itself and with anything the caller trusted.
    Consistent(Report),
    /// The ledger disagrees with itself.
    Failed(Failure),
    /// The ledger agrees with itself but not with the trusted checkpoint.
    TrustedDisagreement {
        report: Report,
        disagreement: TrustedDisagreement,
    },
}

/// What the caller brings from outside the ledger.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct VerifyOptions<'a> {
    trusted_checkpoint: Option<&'a ExportBlob>,
    trusted_key_id: Option<KeyId>,
}

impl<'a> VerifyOptions<'a> {
    /// Options that trust nothing outside the ledger.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            trusted_checkpoint: None,
            trusted_key_id: None,
        }
    }

    /// Compare the ledger with a checkpoint exported earlier.
    #[must_use]
    pub const fn with_trusted_checkpoint(mut self, blob: &'a ExportBlob) -> Self {
        self.trusted_checkpoint = Some(blob);
        self
    }

    /// Require every checkpoint to be signed by this key id. This pins the signer, not the
    /// history: a same-key rewrite still passes.
    #[must_use]
    pub const fn with_trusted_key_id(mut self, key_id: KeyId) -> Self {
        self.trusted_key_id = Some(key_id);
        self
    }
}

/// Where [`prove`] anchors the proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum ProofAnchor {
    /// The root of the whole ledger as it stands.
    CurrentRoot,
    /// The root at the checkpoint stored for this tree size.
    Checkpoint(u64),
}

/// Operational failures; a ledger that is wrong is a [`Verification`], not an error.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum VerifyError {
    /// The ledger file could not be read.
    #[error(transparent)]
    Read(#[from] ReaderError),
    /// The supplied trusted checkpoint carries a bad signature.
    #[error("the trusted checkpoint's signature does not verify")]
    TrustedCheckpointInvalid,
    /// The requested sequence is not in the tree.
    #[error("sequence {seq} is outside a tree of {total} entries")]
    SequenceOutOfRange { seq: u64, total: u64 },
    /// No checkpoint is stored at the requested size.
    #[error("no checkpoint is stored for tree size {tree_size}")]
    NoCheckpoint { tree_size: u64 },
    /// Entries around `seq` are not consecutive.
    #[error("entries are not consecutive near sequence {seq}; run verify")]
    NotSequential { seq: u64 },
    /// A Merkle computation failed.
    #[error(transparent)]
    Merkle(#[from] MerkleError),
}

/// Why the walk stopped early.
enum Stop {
    Fail(Failure),
    Error(VerifyError),
}

impl From<ReaderError> for Stop {
    fn from(error: ReaderError) -> Self {
        Self::Error(VerifyError::Read(error))
    }
}

const fn fail(at: u64, check: Check) -> Stop {
    Stop::Fail(Failure { at, check })
}

/// The walk's state: a frontier, the previous entry hash and the next checkpoint to meet.
struct Walk<'a> {
    reader: &'a LedgerReader,
    options: &'a VerifyOptions<'a>,
    frontier: Frontier,
    expected_seq: u64,
    prev_hash: Hash,
    prev_ts: Option<i64>,
    next_checkpoint: Option<u64>,
    last_signed_key: Option<KeyId>,
    previous_was_signed: bool,
    trusted: Option<TrustedDisagreement>,
    report: Report,
}

impl<'a> Walk<'a> {
    fn new(reader: &'a LedgerReader, options: &'a VerifyOptions<'a>) -> Result<Self, ReaderError> {
        Ok(Self {
            reader,
            options,
            frontier: Frontier::new(),
            expected_seq: 0,
            prev_hash: GENESIS_PREV_HASH,
            prev_ts: None,
            next_checkpoint: reader.next_checkpoint_size(0)?,
            last_signed_key: None,
            previous_was_signed: false,
            trusted: None,
            report: Report {
                entry_count: 0,
                final_root: merkle::empty_root(),
                checkpoints: Vec::new(),
                key_changes: Vec::new(),
                signing_downgrades: Vec::new(),
                timestamp_regressions: Vec::new(),
                timestamp_regression_count: 0,
            },
        })
    }

    fn run(&mut self) -> Result<(), Stop> {
        self.at_size(0)?;
        let reader = self.reader;
        // Entry pages and checkpoint lookups are separate read transactions, so a checkpoint
        // can name a size committed after the last page. Re-read from where the walk stopped
        // while that makes progress; only a checkpoint still past the end is a failure.
        loop {
            let before = self.expected_seq;
            for row in reader.entries(before) {
                let (key, bytes) = row?;
                self.entry(key, &bytes)?;
            }
            if self.next_checkpoint.is_none() || self.expected_seq == before {
                break;
            }
        }
        if let Some(size) = self.next_checkpoint {
            return Err(fail(size, Check::CheckpointRoot));
        }
        if let Some(blob) = self.options.trusted_checkpoint
            && blob.tree_size > self.frontier.leaf_count()
        {
            self.trusted = Some(TrustedDisagreement::LedgerShorter {
                ledger_entries: self.frontier.leaf_count(),
                trusted_tree_size: blob.tree_size,
            });
        }
        Ok(())
    }

    /// The checks of one entry, in their fixed order.
    fn entry(&mut self, key: u64, bytes: &[u8]) -> Result<(), Stop> {
        if key != self.expected_seq {
            return Err(fail(key, Check::SequenceGap));
        }
        // A row that cannot be decoded is reported as a bad entry hash: its bytes do not
        // describe a hashable entry.
        let entry = Entry::decode(bytes).map_err(|_error| fail(key, Check::EntryHash))?;
        if entry.seq != key {
            return Err(fail(key, Check::SequenceGap));
        }
        entry
            .verify_self()
            .map_err(|_error| fail(key, Check::EntryHash))?;
        if entry.prev_hash != self.prev_hash {
            return Err(fail(key, Check::ChainLink));
        }
        self.frontier
            .append(entry.ledger_leaf())
            .map_err(|_error| fail(key, Check::MerkleRoot))?;
        if entry.tree_size != self.frontier.leaf_count() || entry.root != self.frontier.root() {
            return Err(fail(key, Check::MerkleRoot));
        }
        self.note_timestamp(key, entry.ts_ms);
        self.prev_hash = entry.entry_hash;
        self.expected_seq = key.saturating_add(1);
        self.at_size(self.frontier.leaf_count())
    }

    fn note_timestamp(&mut self, seq: u64, ts_ms: i64) {
        if self.prev_ts.is_some_and(|previous| ts_ms < previous) {
            self.report.timestamp_regression_count =
                self.report.timestamp_regression_count.saturating_add(1);
            if self.report.timestamp_regressions.len() < MAX_TIMESTAMP_NOTES {
                self.report.timestamp_regressions.push(seq);
            }
        }
        self.prev_ts = Some(ts_ms);
    }

    /// What applies once the tree holds `size` entries: the trusted root, then the checkpoint.
    fn at_size(&mut self, size: u64) -> Result<(), Stop> {
        if let Some(blob) = self.options.trusted_checkpoint
            && blob.tree_size == size
            && blob.root != self.frontier.root()
        {
            self.trusted = Some(TrustedDisagreement::RootMismatch { tree_size: size });
        }
        if self.next_checkpoint == Some(size) {
            self.check_checkpoint(size)?;
            self.next_checkpoint = match size.checked_add(1) {
                Some(after) => self.reader.next_checkpoint_size(after)?,
                None => None,
            };
        }
        Ok(())
    }

    fn check_checkpoint(&mut self, size: u64) -> Result<(), Stop> {
        // A row that cannot be decoded, or that vanished, fails as a checkpoint root.
        let checkpoint = match self.reader.checkpoint(size) {
            Ok(Some(checkpoint)) => checkpoint,
            Ok(None) => return Err(fail(size, Check::CheckpointRoot)),
            Err(ReaderError::CorruptCheckpoint { .. }) => {
                return Err(fail(size, Check::CheckpointRoot));
            }
            Err(other) => return Err(other.into()),
        };
        if checkpoint.tree_size != size
            || checkpoint.root != self.frontier.root()
            || checkpoint.frontier != self.frontier
        {
            return Err(fail(size, Check::CheckpointRoot));
        }
        let verdict = match checkpoint.verify() {
            CheckpointVerdict::Inconsistent => return Err(fail(size, Check::CheckpointRoot)),
            CheckpointVerdict::Signature(verdict) => verdict,
        };
        let signing = match verdict {
            SignatureVerdict::BadSignature => {
                return Err(fail(size, Check::CheckpointSignature));
            }
            SignatureVerdict::ValidSigned { key_id } => CheckpointSigning::Signed { key_id },
            SignatureVerdict::UnsignedByConfig => CheckpointSigning::UnsignedByConfig,
            SignatureVerdict::UnsignedKeyFailed => CheckpointSigning::UnsignedKeyFailed,
        };
        // An unsigned checkpoint is not signed by the trusted key either: a ledger rebuilt
        // with signing off must not pass for someone who brought a key.
        if let Some(trusted) = self.options.trusted_key_id
            && signing != (CheckpointSigning::Signed { key_id: trusted })
        {
            return Err(fail(size, Check::CheckpointKey));
        }
        self.record_signing(size, signing);
        Ok(())
    }

    fn record_signing(&mut self, size: u64, signing: CheckpointSigning) {
        match signing {
            CheckpointSigning::Signed { key_id } => {
                if self
                    .last_signed_key
                    .is_some_and(|previous| previous != key_id)
                {
                    self.report.key_changes.push(size);
                }
                self.last_signed_key = Some(key_id);
                self.previous_was_signed = true;
            }
            CheckpointSigning::UnsignedByConfig | CheckpointSigning::UnsignedKeyFailed => {
                if self.previous_was_signed {
                    self.report.signing_downgrades.push(size);
                }
                self.previous_was_signed = false;
            }
        }
        self.report.checkpoints.push(CheckpointSummary {
            tree_size: size,
            signing,
        });
    }

    fn finish(mut self) -> Verification {
        self.report.entry_count = self.frontier.leaf_count();
        self.report.final_root = self.frontier.root();
        let unsigned_by_trusted_key = (self.options.trusted_key_id.is_some()
            && self.report.checkpoints.is_empty())
        .then_some(TrustedDisagreement::NoCheckpointForTrustedKey {
            ledger_entries: self.report.entry_count,
        });
        match self.trusted.or(unsigned_by_trusted_key) {
            None => Verification::Consistent(self.report),
            Some(disagreement) => Verification::TrustedDisagreement {
                report: self.report,
                disagreement,
            },
        }
    }
}

/// Walk every entry in order and apply the checks, stopping at the first failure.
///
/// Memory is O(log n): a frontier, the previous entry hash, the next checkpoint size and one
/// page of raw rows from the reader. The report grows with the number of checkpoints (one per
/// 64 entries) and is capped for timestamp notes.
///
/// # Errors
///
/// [`VerifyError::TrustedCheckpointInvalid`] when the trusted checkpoint's own signature is bad,
/// and [`VerifyError::Read`] when the file cannot be read. Content that is wrong is a
/// [`Verification`], never an error.
pub fn verify(
    reader: &LedgerReader,
    options: &VerifyOptions<'_>,
) -> Result<Verification, VerifyError> {
    if let Some(blob) = options.trusted_checkpoint
        && blob.verify() == SignatureVerdict::BadSignature
    {
        return Err(VerifyError::TrustedCheckpointInvalid);
    }
    let mut walk = Walk::new(reader, options)?;
    match walk.run() {
        Ok(()) => Ok(walk.finish()),
        Err(Stop::Fail(failure)) => Ok(Verification::Failed(failure)),
        Err(Stop::Error(error)) => Err(error),
    }
}

/// An inclusion proof for entry `seq`, against the current root or a checkpoint's root.
///
/// Entry leaves are streamed through [`merkle::inclusion_path`], so memory is O(log n). The
/// proof is built from the stored entries and is not itself a verification of the ledger:
/// `Proof::verify` fails when the stored entries do not hash to the anchor root.
///
/// # Errors
///
/// [`VerifyError::SequenceOutOfRange`] when `seq` is not below the anchor's size and
/// [`VerifyError::NoCheckpoint`] when a named checkpoint is not stored.
pub fn prove(reader: &LedgerReader, seq: u64, anchor: ProofAnchor) -> Result<Proof, VerifyError> {
    let (total, root) = match anchor {
        ProofAnchor::CurrentRoot => current_anchor(reader, seq)?,
        ProofAnchor::Checkpoint(tree_size) => {
            let checkpoint = reader
                .checkpoint(tree_size)?
                .ok_or(VerifyError::NoCheckpoint { tree_size })?;
            (tree_size, checkpoint.root)
        }
    };
    if seq >= total {
        return Err(VerifyError::SequenceOutOfRange { seq, total });
    }
    let leaf_hash = reader
        .entry(seq)?
        .ok_or(VerifyError::NotSequential { seq })?
        .ledger_leaf();
    let siblings = streamed_path(reader, seq, total)?;
    Ok(Proof {
        root,
        index: seq,
        total,
        leaf_hash,
        siblings,
    })
}

fn current_anchor(reader: &LedgerReader, seq: u64) -> Result<(u64, Hash), VerifyError> {
    let total = reader.entry_count()?;
    let last = total
        .checked_sub(1)
        .ok_or(VerifyError::SequenceOutOfRange { seq, total })?;
    let root = reader
        .entry(last)?
        .ok_or(VerifyError::NotSequential { seq: last })?
        .root;
    Ok((total, root))
}

/// The inclusion path over the first `total` entries, reading them once.
fn streamed_path(reader: &LedgerReader, seq: u64, total: u64) -> Result<Vec<Hash>, VerifyError> {
    let mut problem: Option<VerifyError> = None;
    let leaves = (0..total)
        .zip(reader.entries(0))
        .map_while(|(expected, row)| {
            let outcome = row
                .map_err(VerifyError::Read)
                .and_then(|(key, bytes)| leaf_of(key, expected, &bytes));
            outcome.map_err(|error| problem = Some(error)).ok()
        });
    let path = merkle::inclusion_path(seq, total, leaves);
    match problem {
        Some(error) => Err(error),
        None => Ok(path?),
    }
}

fn leaf_of(key: u64, expected: u64, bytes: &[u8]) -> Result<Hash, VerifyError> {
    if key != expected {
        return Err(VerifyError::NotSequential { seq: key });
    }
    let entry =
        Entry::decode(bytes).map_err(|source| ReaderError::CorruptEntry { seq: key, source })?;
    Ok(entry.ledger_leaf())
}

/// The export blob of the checkpoint stored for `tree_size`.
///
/// # Errors
///
/// [`VerifyError::NoCheckpoint`] when none is stored.
pub fn export_checkpoint(reader: &LedgerReader, tree_size: u64) -> Result<ExportBlob, VerifyError> {
    reader
        .checkpoint(tree_size)?
        .map(|checkpoint| checkpoint.export())
        .ok_or(VerifyError::NoCheckpoint { tree_size })
}
