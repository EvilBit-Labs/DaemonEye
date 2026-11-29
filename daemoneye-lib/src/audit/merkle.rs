//! RFC 6962 Merkle tree over BLAKE3 with logarithmic append state.
//!
//! A leaf hashes as `H(0x00 || data)` and an interior node as `H(0x01 || left || right)`, so a
//! leaf can never be passed off as a node. The tree over `n` leaves splits at the largest power
//! of two strictly below `n`, which makes the root a fold over the peaks of a [`Frontier`].

use std::cmp::Reverse;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A 32-byte BLAKE3 digest.
pub type Hash = [u8; 32];

const LEAF_PREFIX: u8 = 0x00;
const NODE_PREFIX: u8 = 0x01;

/// Failures from frontier handling and proof generation.
#[derive(Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum MerkleError {
    #[error("the tree has no leaves")]
    EmptyTree,
    #[error("leaf index {index} is outside a tree of {total} leaves")]
    IndexOutOfRange { index: u64, total: u64 },
    #[error("leaf source ended before the {total} leaves the tree holds")]
    ShortLeafSource { total: u64 },
    #[error("{peaks} peaks cannot describe a frontier of {leaf_count} leaves")]
    InvalidFrontier { leaf_count: u64, peaks: usize },
    #[error("the frontier already holds the maximum number of leaves")]
    LeafCountOverflow,
}

fn digest(prefix: u8, parts: &[&[u8]]) -> Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[prefix]);
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// Hash of a leaf's data: `H(0x00 || data)`.
#[must_use]
pub fn leaf_hash(data: &[u8]) -> Hash {
    digest(LEAF_PREFIX, &[data])
}

/// Hash of an interior node: `H(0x01 || left || right)`.
#[must_use]
pub fn node_hash(left: &Hash, right: &Hash) -> Hash {
    digest(NODE_PREFIX, &[left, right])
}

/// Root of a tree with no leaves: the BLAKE3 hash of empty input.
#[must_use]
pub fn empty_root() -> Hash {
    blake3::hash(&[]).into()
}

/// Largest power of two strictly below `n`, for `n >= 2`.
fn split_point(n: u64) -> u64 {
    let bits = n.saturating_sub(1).checked_ilog2().unwrap_or(0);
    1_u64.checked_shl(bits).unwrap_or(1)
}

/// The complete-subtree roots of a tree, largest first, plus the leaf count.
///
/// The heights of the peaks are the set bits of the leaf count, so only the hashes are kept.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "RawFrontier")]
pub struct Frontier {
    leaf_count: u64,
    peaks: Vec<Hash>,
}

#[derive(Deserialize)]
struct RawFrontier {
    leaf_count: u64,
    peaks: Vec<Hash>,
}

impl TryFrom<RawFrontier> for Frontier {
    type Error = MerkleError;

    fn try_from(raw: RawFrontier) -> Result<Self, Self::Error> {
        Self::from_parts(raw.leaf_count, raw.peaks)
    }
}

impl Frontier {
    /// An empty frontier.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            leaf_count: 0,
            peaks: Vec::new(),
        }
    }

    /// Rebuild a frontier from persisted parts, rejecting a peak list that does not have one
    /// peak per set bit of `leaf_count`.
    pub fn from_parts(leaf_count: u64, peaks: Vec<Hash>) -> Result<Self, MerkleError> {
        let expected = usize::try_from(leaf_count.count_ones()).ok();
        if expected != Some(peaks.len()) {
            return Err(MerkleError::InvalidFrontier {
                leaf_count,
                peaks: peaks.len(),
            });
        }
        Ok(Self { leaf_count, peaks })
    }

    /// Number of leaves appended so far.
    #[must_use]
    pub const fn leaf_count(&self) -> u64 {
        self.leaf_count
    }

    /// The peaks, largest subtree first.
    #[must_use]
    pub fn peaks(&self) -> &[Hash] {
        &self.peaks
    }

    /// Append an already-hashed leaf, merging peaks of equal height.
    pub fn append(&mut self, leaf: Hash) -> Result<(), MerkleError> {
        let new_count = self
            .leaf_count
            .checked_add(1)
            .ok_or(MerkleError::LeafCountOverflow)?;
        self.peaks.push(leaf);
        for _ in 0..new_count.trailing_zeros() {
            if let (Some(right), Some(left)) = (self.peaks.pop(), self.peaks.pop()) {
                self.peaks.push(node_hash(&left, &right));
            }
        }
        self.leaf_count = new_count;
        Ok(())
    }

    /// The tree root: the peaks folded right to left.
    #[must_use]
    pub fn root(&self) -> Hash {
        let mut peaks = self.peaks.iter().rev();
        let Some(last) = peaks.next() else {
            return empty_root();
        };
        peaks.fold(*last, |acc, peak| node_hash(peak, &acc))
    }
}

/// The audit path for leaf `index` of `total`, in RFC 6962 order (deepest sibling first).
///
/// Reads `leaves` once and holds O(log n) hashes, never the leaves themselves.
pub fn inclusion_path<I>(index: u64, total: u64, leaves: I) -> Result<Vec<Hash>, MerkleError>
where
    I: IntoIterator<Item = Hash>,
{
    if total == 0 {
        return Err(MerkleError::EmptyTree);
    }
    if index >= total {
        return Err(MerkleError::IndexOutOfRange { index, total });
    }

    // Sibling ranges as (start, len), top-down; together with `index` they tile [0, total).
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let (mut lo, mut n) = (0_u64, total);
    while n > 1 {
        let k = split_point(n);
        if index.saturating_sub(lo) < k {
            ranges.push((lo.saturating_add(k), n.saturating_sub(k)));
            n = k;
        } else {
            ranges.push((lo, k));
            lo = lo.saturating_add(k);
            n = n.saturating_sub(k);
        }
    }

    let mut order: Vec<(usize, (u64, u64))> = ranges.into_iter().enumerate().collect();
    order.sort_by_key(|&(_, (start, _))| start);

    let mut source = leaves.into_iter();
    let mut cursor = 0_u64;
    let mut hashed: Vec<(usize, Hash)> = Vec::with_capacity(order.len());
    for (slot, (start, len)) in order {
        for _ in 0..start.saturating_sub(cursor) {
            source
                .next()
                .ok_or(MerkleError::ShortLeafSource { total })?;
        }
        let mut subtree = Frontier::new();
        for _ in 0..len {
            let leaf = source
                .next()
                .ok_or(MerkleError::ShortLeafSource { total })?;
            subtree.append(leaf)?;
        }
        cursor = start.saturating_add(len);
        hashed.push((slot, subtree.root()));
    }

    hashed.sort_by_key(|&(slot, _)| Reverse(slot));
    Ok(hashed.into_iter().map(|(_, hash)| hash).collect())
}

/// An inclusion proof that carries everything needed to check it offline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proof {
    pub root: Hash,
    pub index: u64,
    pub total: u64,
    pub leaf_hash: Hash,
    pub siblings: Vec<Hash>,
}

impl Proof {
    /// True when the siblings fold the leaf up to `root` along the path `(index, total)` fixes.
    /// A sibling count that does not match the path, or `index >= total`, fails.
    #[must_use]
    pub fn verify(&self) -> bool {
        if self.index >= self.total {
            return false;
        }
        let mut node = self.index;
        let mut last = self.total.saturating_sub(1);
        let mut acc = self.leaf_hash;
        for sibling in &self.siblings {
            if last == 0 {
                return false;
            }
            if node & 1 == 1 || node == last {
                acc = node_hash(sibling, &acc);
                while node & 1 == 0 && node != 0 {
                    node >>= 1;
                    last >>= 1;
                }
            } else {
                acc = node_hash(&acc, sibling);
            }
            node >>= 1;
            last >>= 1;
        }
        last == 0 && acc == self.root
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::as_conversions,
    clippy::indexing_slicing,
    clippy::pattern_type_mismatch,
    clippy::shadow_unrelated,
    clippy::shadow_reuse,
    clippy::redundant_clone,
    clippy::arithmetic_side_effects
)]
mod tests {
    use proptest::prelude::*;
    use rs_merkle::{Hasher, MerkleTree};

    use super::*;

    fn leaves(n: u64) -> Vec<Hash> {
        (0..n).map(|i| leaf_hash(&i.to_le_bytes())).collect()
    }

    fn frontier_of(hashes: &[Hash]) -> Frontier {
        let mut frontier = Frontier::new();
        for hash in hashes {
            frontier.append(*hash).unwrap();
        }
        frontier
    }

    /// RFC 6962 MTH, straight from the definition.
    fn reference_root(hashes: &[Hash]) -> Hash {
        match hashes {
            [] => empty_root(),
            [only] => *only,
            _ => {
                let (left, right) =
                    hashes.split_at(usize::try_from(split_point(hashes.len() as u64)).unwrap());
                node_hash(&reference_root(left), &reference_root(right))
            }
        }
    }

    #[derive(Clone)]
    struct Oracle;

    impl Hasher for Oracle {
        type Hash = Hash;

        fn hash(data: &[u8]) -> Hash {
            blake3::hash(data).into()
        }

        fn concat_and_hash(left: &Hash, right: Option<&Hash>) -> Hash {
            right.map_or(*left, |right| node_hash(left, right))
        }
    }

    fn proof_for(hashes: &[Hash], index: u64) -> Proof {
        let total = hashes.len() as u64;
        Proof {
            root: frontier_of(hashes).root(),
            index,
            total,
            leaf_hash: hashes[usize::try_from(index).unwrap()],
            siblings: inclusion_path(index, total, hashes.iter().copied()).unwrap(),
        }
    }

    #[test]
    fn frontier_root_matches_rfc_6962_definition_for_1_to_65_leaves() {
        for n in 1..=65 {
            let hashes = leaves(n);
            assert_eq!(
                frontier_of(&hashes).root(),
                reference_root(&hashes),
                "n={n}"
            );
        }
    }

    #[test]
    fn root_matches_rs_merkle_oracle_for_1_to_65_leaves() {
        for n in 1..=65 {
            let hashes = leaves(n);
            let oracle = MerkleTree::<Oracle>::from_leaves(&hashes).root().unwrap();
            assert_eq!(frontier_of(&hashes).root(), oracle, "n={n}");
        }
    }

    #[test]
    fn every_proof_verifies_and_every_single_mutation_fails() {
        for n in 1..=33_u64 {
            let hashes = leaves(n);
            for index in 0..n {
                let proof = proof_for(&hashes, index);
                assert!(proof.verify(), "n={n} index={index}");

                for byte in 0..32 {
                    let mut bad = proof.clone();
                    bad.leaf_hash[byte] ^= 1;
                    assert!(!bad.verify(), "leaf byte {byte} n={n} i={index}");
                    let mut bad = proof.clone();
                    bad.root[byte] ^= 1;
                    assert!(!bad.verify(), "root byte {byte} n={n} i={index}");
                    for s in 0..proof.siblings.len() {
                        let mut bad = proof.clone();
                        bad.siblings[s][byte] ^= 1;
                        assert!(!bad.verify(), "sibling {s} byte {byte} n={n} i={index}");
                    }
                }
                let mut bad = proof.clone();
                bad.index = index + 1;
                assert!(!bad.verify(), "index+1 n={n} i={index}");
                // A total with the same path length for this index is indistinguishable from
                // the real one (the sibling just names a subtree), so only a different path
                // length must fail.
                for total in [n + 1, n - 1] {
                    if total <= index {
                        continue;
                    }
                    let dummy = std::iter::repeat_n([0_u8; 32], usize::try_from(total).unwrap());
                    let len = inclusion_path(index, total, dummy).unwrap().len();
                    if len != proof.siblings.len() {
                        let bad = Proof {
                            total,
                            ..proof.clone()
                        };
                        assert!(!bad.verify(), "total {total} n={n} i={index}");
                    }
                }
                let mut bad = proof.clone();
                bad.siblings.push([0; 32]);
                assert!(!bad.verify(), "extra sibling n={n} i={index}");
                if !proof.siblings.is_empty() {
                    let mut bad = proof.clone();
                    bad.siblings.pop();
                    assert!(!bad.verify(), "missing sibling n={n} i={index}");
                }
            }
        }
    }

    #[test]
    fn proof_for_index_3_of_8_does_not_verify_as_index_3_of_9() {
        let proof = proof_for(&leaves(8), 3);
        assert!(proof.verify());
        let as_nine = Proof { total: 9, ..proof };
        assert!(!as_nine.verify());
    }

    #[test]
    fn index_at_or_past_total_never_verifies() {
        let proof = proof_for(&leaves(4), 3);
        assert!(
            !Proof {
                index: 4,
                ..proof.clone()
            }
            .verify()
        );
        assert!(
            !Proof {
                index: u64::MAX,
                total: u64::MAX,
                ..proof
            }
            .verify()
        );
    }

    #[test]
    fn leaf_data_shaped_like_two_nodes_does_not_hash_to_their_parent() {
        let (a, b) = (leaf_hash(b"a"), leaf_hash(b"b"));
        let parent = node_hash(&a, &b);
        let forged = leaf_hash(&[a.as_slice(), b.as_slice()].concat());
        assert_ne!(forged, parent);
    }

    #[test]
    fn frontier_rebuilt_from_parts_equals_appended_frontier() {
        let hashes = leaves(77);
        let built = frontier_of(&hashes);
        let rebuilt = Frontier::from_parts(built.leaf_count(), built.peaks().to_vec()).unwrap();
        assert_eq!(built, rebuilt);
    }

    #[test]
    fn million_appends_keep_at_most_20_peaks() {
        let mut frontier = Frontier::new();
        let leaf = leaf_hash(b"x");
        for _ in 0..1_000_000 {
            frontier.append(leaf).unwrap();
        }
        assert_eq!(frontier.leaf_count(), 1_000_000);
        assert!(
            frontier.peaks().len() <= 20,
            "peaks={}",
            frontier.peaks().len()
        );
    }

    #[test]
    fn frontier_with_mismatched_peak_list_is_rejected() {
        let built = frontier_of(&leaves(6));
        let mut extra = built.peaks().to_vec();
        extra.push([0; 32]);
        assert_eq!(
            Frontier::from_parts(6, extra),
            Err(MerkleError::InvalidFrontier {
                leaf_count: 6,
                peaks: 3
            })
        );
        assert_eq!(
            Frontier::from_parts(6, Vec::new()),
            Err(MerkleError::InvalidFrontier {
                leaf_count: 6,
                peaks: 0
            })
        );
        assert_eq!(
            Frontier::from_parts(0, vec![[0; 32]]),
            Err(MerkleError::InvalidFrontier {
                leaf_count: 0,
                peaks: 1
            })
        );
        let json = r#"{"leaf_count":3,"peaks":[]}"#;
        assert!(serde_json::from_str::<Frontier>(json).is_err());
    }

    #[test]
    fn serde_round_trip_preserves_frontier_and_proof() {
        let frontier = frontier_of(&leaves(11));
        let json = serde_json::to_string(&frontier).unwrap();
        assert_eq!(serde_json::from_str::<Frontier>(&json).unwrap(), frontier);

        let proof = proof_for(&leaves(11), 6);
        let json = serde_json::to_string(&proof).unwrap();
        let back: Proof = serde_json::from_str(&json).unwrap();
        assert_eq!(back, proof);
        assert!(back.verify());
    }

    #[test]
    fn empty_tree_root_is_blake3_of_empty_input_and_has_no_proofs() {
        assert_eq!(Frontier::new().root(), <[u8; 32]>::from(blake3::hash(b"")));
        for index in [0, 1, u64::MAX] {
            assert_eq!(
                inclusion_path(index, 0, std::iter::empty()),
                Err(MerkleError::EmptyTree)
            );
        }
    }

    #[test]
    fn proof_generation_rejects_bad_index_and_short_source() {
        assert_eq!(
            inclusion_path(5, 5, leaves(5)),
            Err(MerkleError::IndexOutOfRange { index: 5, total: 5 })
        );
        assert_eq!(
            inclusion_path(2, 5, leaves(4)),
            Err(MerkleError::ShortLeafSource { total: 5 })
        );
    }

    proptest! {
        #[test]
        fn rebuilt_frontier_equals_appended_and_streamed_proof_verifies(
            n in 1_u64..200,
            pick in any::<u64>(),
        ) {
            let hashes = leaves(n);
            let built = frontier_of(&hashes);
            let rebuilt = Frontier::from_parts(built.leaf_count(), built.peaks().to_vec()).unwrap();
            prop_assert_eq!(&built, &rebuilt);

            let proof = proof_for(&hashes, pick % n);
            prop_assert!(proof.verify());
            prop_assert_eq!(proof.root, rebuilt.root());
        }
    }
}
