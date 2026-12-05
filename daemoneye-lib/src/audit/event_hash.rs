//! The canonical hash of a recorded process event, and the check of a batch against it.

use std::borrow::Borrow;

use thiserror::Error;

use super::merkle::{self, Frontier, Hash, MerkleError};

/// Bumped whenever a field is added to, removed from or reordered in the hashed encoding.
pub const EVENT_HASH_VERSION: u8 = 1;

const EVENT_MAGIC: &[u8; 4] = b"DEEV";

/// Failures while building a batch root.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventHashError {
    #[error("WAL sequence {0} appears more than once in one batch")]
    DuplicateSequence(u64),
    #[error(transparent)]
    Merkle(#[from] MerkleError),
}

/// The three event types procmond publishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: a new variant needs a new version, and every match must decide"
)]
pub enum EventType {
    Start,
    Stop,
    Modify,
}

impl EventType {
    const fn tag(self) -> u8 {
        match self {
            Self::Start => 1,
            Self::Stop => 2,
            Self::Modify => 3,
        }
    }
}

/// The fields of one recorded event that the ledger commits to, after command-line sanitisation.
/// Times are integer nanoseconds since the Unix epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventProjection {
    pub wal_sequence: u64,
    pub event_type: EventType,
    pub pid: u32,
    pub ppid: Option<u32>,
    pub name: String,
    pub executable_path: Option<String>,
    pub command_line: Option<String>,
    pub start_time_ns: Option<i64>,
    pub executable_hash: Option<String>,
    pub hash_algorithm: Option<String>,
    pub collection_time_ns: i64,
}

/// Appends `bytes` behind a fixed-width length, so no two field sequences share an encoding.
pub(super) fn put_len_prefixed(buf: &mut Vec<u8>, bytes: &[u8]) {
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(bytes);
}

fn put_opt_fixed<const N: usize>(buf: &mut Vec<u8>, value: Option<[u8; N]>) {
    match value {
        None => buf.push(0),
        Some(bytes) => {
            buf.push(1);
            buf.extend_from_slice(&bytes);
        }
    }
}

impl EventProjection {
    /// Versioned, length-prefixed encoding; every optional field carries a presence byte.
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(EVENT_MAGIC);
        buf.push(EVENT_HASH_VERSION);
        buf.extend_from_slice(&self.wal_sequence.to_be_bytes());
        buf.push(self.event_type.tag());
        buf.extend_from_slice(&self.pid.to_be_bytes());
        put_opt_fixed(&mut buf, self.ppid.map(u32::to_be_bytes));
        put_len_prefixed(&mut buf, self.name.as_bytes());
        for text in [&self.executable_path, &self.command_line] {
            put_opt_text(&mut buf, text.as_deref());
        }
        put_opt_fixed(&mut buf, self.start_time_ns.map(i64::to_be_bytes));
        for text in [&self.executable_hash, &self.hash_algorithm] {
            put_opt_text(&mut buf, text.as_deref());
        }
        buf.extend_from_slice(&self.collection_time_ns.to_be_bytes());
        buf
    }

    /// The event's data hash: BLAKE3 of [`Self::canonical_bytes`].
    #[must_use]
    pub fn data_hash(&self) -> Hash {
        blake3::hash(&self.canonical_bytes()).into()
    }

    /// The batch tree leaf for this event.
    #[must_use]
    pub fn leaf(&self) -> Hash {
        merkle::leaf_hash(&self.data_hash())
    }
}

fn put_opt_text(buf: &mut Vec<u8>, text: Option<&str>) {
    match text {
        None => buf.push(0),
        Some(value) => {
            buf.push(1);
            put_len_prefixed(buf, value.as_bytes());
        }
    }
}

/// The event count and Merkle root of one batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchRoot {
    pub count: u64,
    pub root: Hash,
}

/// Orders events by WAL sequence and returns their count and Merkle root; no events gives the
/// empty root.
pub fn batch_root<I>(events: I) -> Result<BatchRoot, EventHashError>
where
    I: IntoIterator,
    I::Item: Borrow<EventProjection>,
{
    let mut leaves: Vec<(u64, Hash)> = events
        .into_iter()
        .map(|event| (event.borrow().wal_sequence, event.borrow().leaf()))
        .collect();
    leaves.sort_unstable_by_key(|&(sequence, _)| sequence);
    for pair in leaves.windows(2) {
        if let &[(first, _), (second, _)] = pair
            && first == second
        {
            return Err(EventHashError::DuplicateSequence(first));
        }
    }
    let mut tree = Frontier::new();
    for &(_, leaf) in &leaves {
        tree.append(leaf)?;
    }
    Ok(BatchRoot {
        count: tree.leaf_count(),
        root: tree.root(),
    })
}

/// Outcome of checking recorded events against a batch entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: a new variant needs a new version, and every match must decide"
)]
pub enum BatchCheck {
    Match,
    Mismatch,
    CountMismatch,
}

/// Compares `events` with the count and root a batch entry holds; input order does not matter.
pub fn check_batch<I>(
    expected_count: u64,
    expected_root: &Hash,
    events: I,
) -> Result<BatchCheck, EventHashError>
where
    I: IntoIterator,
    I::Item: Borrow<EventProjection>,
{
    let actual = batch_root(events)?;
    Ok(if actual.count != expected_count {
        BatchCheck::CountMismatch
    } else if actual.root == *expected_root {
        BatchCheck::Match
    } else {
        BatchCheck::Mismatch
    })
}
