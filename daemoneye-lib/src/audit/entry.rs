//! Ledger entries, their canonical encoding and their hash chain.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::event_hash::put_len_prefixed;
use super::merkle::{self, Frontier, Hash, MerkleError};

/// Format version of the entry and of its hash input; also the leading byte on disk.
pub const ENTRY_VERSION: u8 = 1;

/// The `prev_hash` of the first entry.
pub const GENESIS_PREV_HASH: Hash = [0; 32];

/// Most privilege names one action may carry.
pub const MAX_PRIVILEGES: usize = 16;
/// Longest privilege name, in bytes.
pub const MAX_PRIVILEGE_LEN: usize = 32;

const ENTRY_MAGIC: &[u8; 4] = b"DEAL";

/// Failures building, checking, encoding or decoding an entry.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum EntryError {
    #[error("unsupported entry version {0}")]
    UnsupportedVersion(u8),
    #[error("entry bytes are empty")]
    Empty,
    #[error("{0} unread bytes follow the entry")]
    TrailingBytes(usize),
    #[error("entry codec failure: {0}")]
    Codec(postcard::Error),
    #[error("the entry sequence number overflowed")]
    SequenceOverflow,
    #[error("the tree holds {found} leaves but entry {expected} follows {expected} entries")]
    TreeSizeMismatch { expected: u64, found: u64 },
    #[error("a privilege name is {len} bytes, over the {MAX_PRIVILEGE_LEN} byte limit")]
    PrivilegeTooLong { len: usize },
    #[error("{count} privilege names, over the limit of {MAX_PRIVILEGES}")]
    TooManyPrivileges { count: usize },
    #[error("entry {sequence} does not hash to its recorded hash")]
    HashMismatch { sequence: u64 },
    #[error("entry {sequence} does not match its recorded payload hash")]
    PayloadHashMismatch { sequence: u64 },
    #[error(transparent)]
    Merkle(#[from] MerkleError),
}

/// The detected privilege set: short names, bounded in count and length.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Privileges(Vec<String>);

impl Privileges {
    /// Rejects more than [`MAX_PRIVILEGES`] names or any name over [`MAX_PRIVILEGE_LEN`] bytes.
    pub fn new(names: Vec<String>) -> Result<Self, EntryError> {
        let candidate = Self(names);
        candidate.validate()?;
        Ok(candidate)
    }

    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.0
    }

    fn validate(&self) -> Result<(), EntryError> {
        if self.0.len() > MAX_PRIVILEGES {
            return Err(EntryError::TooManyPrivileges {
                count: self.0.len(),
            });
        }
        self.0
            .iter()
            .find(|name| name.len() > MAX_PRIVILEGE_LEN)
            .map_or(Ok(()), |name| {
                Err(EntryError::PrivilegeTooLong { len: name.len() })
            })
    }
}

/// A security-relevant action of procmond. Identifiers and hashes only; never rule text or
/// configuration values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: a new variant needs a new version, and every match must decide"
)]
pub enum Action {
    ProcessStart { pid: u32 },
    CleanStop { pid: u32 },
    PrivilegesDetected { privileges: Privileges },
    ConfigUpdateReceived { config_hash: Hash },
    IntegrityDriftReported { subject: Hash, observed: Hash },
    SigningKeyCreated { key_id: Hash },
    SigningKeyFailed,
}

/// Why commits were missed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: a new variant needs a new version, and every match must decide"
)]
pub enum GapReason {
    CommitFailed,
    LedgerUnavailable,
    /// A WAL file was set aside unread; `missed` counts files, not commits.
    WalFileQuarantined,
}

/// What an entry records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: a new variant needs a new version, and every match must decide"
)]
pub enum Kind {
    /// The events one collection cycle wrote to the WAL.
    Batch {
        first_seq: u64,
        last_seq: u64,
        count: u64,
        batch_root: Hash,
        recovered: bool,
    },
    Action(Action),
    /// Commits that were never made, or WAL files whose events no batch covers.
    Gap {
        missed: u64,
        reason: GapReason,
    },
}

impl Action {
    fn put_canonical(&self, buf: &mut Vec<u8>) {
        match *self {
            Self::ProcessStart { pid } => {
                buf.push(1);
                buf.extend_from_slice(&pid.to_be_bytes());
            }
            Self::CleanStop { pid } => {
                buf.push(2);
                buf.extend_from_slice(&pid.to_be_bytes());
            }
            Self::PrivilegesDetected { ref privileges } => {
                buf.push(3);
                buf.extend_from_slice(
                    &u64::try_from(privileges.0.len())
                        .unwrap_or(u64::MAX)
                        .to_be_bytes(),
                );
                for name in &privileges.0 {
                    put_len_prefixed(buf, name.as_bytes());
                }
            }
            Self::ConfigUpdateReceived { config_hash } => {
                buf.push(4);
                buf.extend_from_slice(&config_hash);
            }
            Self::IntegrityDriftReported { subject, observed } => {
                buf.push(5);
                buf.extend_from_slice(&subject);
                buf.extend_from_slice(&observed);
            }
            Self::SigningKeyCreated { key_id } => {
                buf.push(6);
                buf.extend_from_slice(&key_id);
            }
            Self::SigningKeyFailed => buf.push(7),
        }
    }
}

impl Kind {
    /// Tag byte then fixed-width fields, strings length-prefixed. The payload hash is the BLAKE3
    /// of this encoding, so it covers, per kind: a batch's first and last sequence, count, root
    /// and recovered flag; an action's tag and every identifier, hash and privilege name; a
    /// gap's missed count and reason.
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(64);
        match *self {
            Self::Batch {
                first_seq,
                last_seq,
                count,
                batch_root,
                recovered,
            } => {
                buf.push(1);
                for value in [first_seq, last_seq, count] {
                    buf.extend_from_slice(&value.to_be_bytes());
                }
                buf.extend_from_slice(&batch_root);
                buf.push(u8::from(recovered));
            }
            Self::Action(ref action) => {
                buf.push(2);
                action.put_canonical(&mut buf);
            }
            Self::Gap { missed, reason } => {
                buf.push(3);
                buf.extend_from_slice(&missed.to_be_bytes());
                buf.push(match reason {
                    GapReason::CommitFailed => 1,
                    GapReason::LedgerUnavailable => 2,
                    GapReason::WalFileQuarantined => 3,
                });
            }
        }
        buf
    }

    #[must_use]
    pub fn payload_hash(&self) -> Hash {
        blake3::hash(&self.canonical_bytes()).into()
    }

    fn validate(&self) -> Result<(), EntryError> {
        match *self {
            Self::Action(Action::PrivilegesDetected { ref privileges }) => privileges.validate(),
            Self::Batch { .. } | Self::Action(_) | Self::Gap { .. } => Ok(()),
        }
    }
}

/// One ledger entry. `tree_size` and `root` describe the ledger tree after this entry and are
/// derived from `entry_hash`, so they are not part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub version: u8,
    pub seq: u64,
    pub ts_ms: i64,
    pub kind: Kind,
    pub payload_hash: Hash,
    pub prev_hash: Hash,
    pub entry_hash: Hash,
    pub tree_size: u64,
    pub root: Hash,
}

/// BLAKE3 over: magic, version, sequence, timestamp, the length-prefixed kind encoding, payload
/// hash and previous hash.
fn compute_entry_hash(
    version: u8,
    seq: u64,
    ts_ms: i64,
    kind: &Kind,
    payload: &Hash,
    prev: &Hash,
) -> Hash {
    let mut buf = Vec::with_capacity(160);
    buf.extend_from_slice(ENTRY_MAGIC);
    buf.push(version);
    buf.extend_from_slice(&seq.to_be_bytes());
    buf.extend_from_slice(&ts_ms.to_be_bytes());
    put_len_prefixed(&mut buf, &kind.canonical_bytes());
    buf.extend_from_slice(payload);
    buf.extend_from_slice(prev);
    blake3::hash(&buf).into()
}

impl Entry {
    /// Builds the entry after `prev` (`None` for the first) and returns it with the tree that
    /// includes it. `tree` is the ledger tree before this entry.
    pub fn next(
        prev: Option<&Self>,
        kind: Kind,
        ts_ms: i64,
        tree: &Frontier,
    ) -> Result<(Self, Frontier), EntryError> {
        kind.validate()?;
        let (seq, prev_hash) = match prev {
            None => (0, GENESIS_PREV_HASH),
            Some(last) => (
                last.seq
                    .checked_add(1)
                    .ok_or(EntryError::SequenceOverflow)?,
                last.entry_hash,
            ),
        };
        if tree.leaf_count() != seq {
            return Err(EntryError::TreeSizeMismatch {
                expected: seq,
                found: tree.leaf_count(),
            });
        }
        let payload_hash = kind.payload_hash();
        let entry_hash =
            compute_entry_hash(ENTRY_VERSION, seq, ts_ms, &kind, &payload_hash, &prev_hash);
        let mut after = tree.clone();
        after.append(merkle::leaf_hash(&entry_hash))?;
        let entry = Self {
            version: ENTRY_VERSION,
            seq,
            ts_ms,
            kind,
            payload_hash,
            prev_hash,
            entry_hash,
            tree_size: after.leaf_count(),
            root: after.root(),
        };
        Ok((entry, after))
    }

    /// The ledger tree leaf for this entry; the writer and the verifier both use it.
    #[must_use]
    pub fn ledger_leaf(&self) -> Hash {
        merkle::leaf_hash(&self.entry_hash)
    }

    /// Recomputes the payload hash and entry hash from the entry's fields.
    pub fn verify_self(&self) -> Result<(), EntryError> {
        if self.version != ENTRY_VERSION {
            return Err(EntryError::UnsupportedVersion(self.version));
        }
        self.kind.validate()?;
        if self.kind.payload_hash() != self.payload_hash {
            return Err(EntryError::PayloadHashMismatch { sequence: self.seq });
        }
        let expected = compute_entry_hash(
            self.version,
            self.seq,
            self.ts_ms,
            &self.kind,
            &self.payload_hash,
            &self.prev_hash,
        );
        if expected == self.entry_hash {
            Ok(())
        } else {
            Err(EntryError::HashMismatch { sequence: self.seq })
        }
    }

    /// `[version byte][postcard payload]`.
    pub fn encode(&self) -> Result<Vec<u8>, EntryError> {
        let payload = postcard::to_allocvec(self).map_err(EntryError::Codec)?;
        let mut out = Vec::with_capacity(payload.len().saturating_add(1));
        out.push(ENTRY_VERSION);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Decodes bytes written by [`Self::encode`]; an unknown version byte is an error.
    pub fn decode(bytes: &[u8]) -> Result<Self, EntryError> {
        let (version, payload) = bytes.split_first().ok_or(EntryError::Empty)?;
        if *version != ENTRY_VERSION {
            return Err(EntryError::UnsupportedVersion(*version));
        }
        let (entry, rest) =
            postcard::take_from_bytes::<Self>(payload).map_err(EntryError::Codec)?;
        if !rest.is_empty() {
            return Err(EntryError::TrailingBytes(rest.len()));
        }
        if entry.version != ENTRY_VERSION {
            return Err(EntryError::UnsupportedVersion(entry.version));
        }
        entry.kind.validate()?;
        Ok(entry)
    }
}
