//! Ledger checkpoints: the tree root at a given size, with its signing state.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::merkle::{Frontier, Hash};
use super::signing::{KeyId, SigningMode, SigningState, key_id, verify_signature};

/// Format version of a stored checkpoint and of its signed message.
pub const CHECKPOINT_VERSION_V1: u8 = 1;
/// Format version of an export blob.
pub const EXPORT_VERSION_V1: u8 = 1;
/// Entries between checkpoints. Fixed: verification and recovery read checkpoints at multiples of
/// it, so changing it needs a new format version.
pub const CHECKPOINT_INTERVAL: u64 = 64;

/// Domain tag so a checkpoint signature cannot be replayed as any other signed message.
const SIGNED_MESSAGE_TAG: &[u8] = b"daemoneye.audit.checkpoint";

/// Whether a checkpoint is due once the tree holds `tree_size` entries.
#[must_use]
pub const fn is_checkpoint_due(tree_size: u64) -> bool {
    tree_size != 0 && tree_size.is_multiple_of(CHECKPOINT_INTERVAL)
}

/// Why a checkpoint or export blob could not be encoded or decoded.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CheckpointError {
    #[error("unknown checkpoint format version {0}")]
    UnknownVersion(u8),
    #[error("checkpoint bytes are empty")]
    Empty,
    #[error("checkpoint encoding failed: {0}")]
    Codec(#[from] postcard::Error),
}

/// A checkpoint with the frontier needed to resume the tree from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// Format version byte, covered by the signature.
    pub version: u8,
    /// Entries the checkpoint covers, covered by the signature.
    pub tree_size: u64,
    /// Merkle root at `tree_size`, covered by the signature.
    pub root: Hash,
    /// Creation time in milliseconds since the Unix epoch, covered by the signature.
    pub created_ms: i64,
    /// The tree frontier at `tree_size`, to resume appending from.
    pub frontier: Frontier,
    /// The signature state of this checkpoint.
    pub signing: SigningState,
}

/// The outcome of checking a signing state against its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum SignatureVerdict {
    /// A valid signature from this key.
    ValidSigned { key_id: KeyId },
    /// Signing was off. Not a valid signature.
    UnsignedByConfig,
    /// Signing was on but the key failed to load. Not a valid signature.
    UnsignedKeyFailed,
    /// A signature is present and does not verify.
    BadSignature,
}

/// The outcome of verifying a stored checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum CheckpointVerdict {
    /// The checkpoint is self-consistent; this is its signature outcome.
    Signature(SignatureVerdict),
    /// The stored root or size disagrees with the stored frontier.
    Inconsistent,
}

/// What an export blob carries: enough to check the signature offline, without the frontier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportBlob {
    /// Format version byte, covered by the signature.
    pub version: u8,
    /// Entries the checkpoint covers, covered by the signature.
    pub tree_size: u64,
    /// Merkle root at `tree_size`, covered by the signature.
    pub root: Hash,
    /// Creation time in milliseconds since the Unix epoch, covered by the signature.
    pub created_ms: i64,
    /// The signature state of this checkpoint.
    pub signing: SigningState,
}

/// Length-prefix a field so adjacent fields cannot be shifted into one another.
fn push_field(out: &mut Vec<u8>, field: &[u8]) {
    let length = u32::try_from(field.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(field);
}

fn signed_message(version: u8, tree_size: u64, root: &Hash, created_ms: i64) -> Vec<u8> {
    let mut out = vec![version];
    push_field(&mut out, SIGNED_MESSAGE_TAG);
    push_field(&mut out, &tree_size.to_be_bytes());
    push_field(&mut out, root);
    push_field(&mut out, &created_ms.to_be_bytes());
    out
}

fn check_signing(state: &SigningState, message: &[u8]) -> SignatureVerdict {
    match *state {
        SigningState::Signed {
            ref public_key,
            ref signature,
        } => {
            if verify_signature(public_key, message, signature) {
                SignatureVerdict::ValidSigned {
                    key_id: key_id(public_key),
                }
            } else {
                SignatureVerdict::BadSignature
            }
        }
        SigningState::UnsignedByConfig => SignatureVerdict::UnsignedByConfig,
        SigningState::UnsignedKeyFailed => SignatureVerdict::UnsignedKeyFailed,
    }
}

/// Prefix `payload` with the version byte, mirroring the event store's value layout.
fn with_version_byte<T: Serialize>(version: u8, value: &T) -> Result<Vec<u8>, CheckpointError> {
    let payload = postcard::to_allocvec(value)?;
    let mut out = Vec::with_capacity(payload.len().saturating_add(1));
    out.push(version);
    out.extend_from_slice(&payload);
    Ok(out)
}

fn split_version(bytes: &[u8], expected: u8) -> Result<&[u8], CheckpointError> {
    let (version, payload) = bytes.split_first().ok_or(CheckpointError::Empty)?;
    if *version == expected {
        Ok(payload)
    } else {
        Err(CheckpointError::UnknownVersion(*version))
    }
}

impl Checkpoint {
    /// Build a checkpoint at the frontier's size, signing it when `signing` carries a signer.
    #[must_use]
    pub fn build(frontier: &Frontier, created_ms: i64, signing: SigningMode<'_>) -> Self {
        let tree_size = frontier.leaf_count();
        let root = frontier.root();
        let state = match signing {
            SigningMode::Signed(signer) => signer.sign(&signed_message(
                CHECKPOINT_VERSION_V1,
                tree_size,
                &root,
                created_ms,
            )),
            SigningMode::UnsignedByConfig => SigningState::UnsignedByConfig,
            SigningMode::UnsignedKeyFailed => SigningState::UnsignedKeyFailed,
        };
        Self {
            version: CHECKPOINT_VERSION_V1,
            tree_size,
            root,
            created_ms,
            frontier: frontier.clone(),
            signing: state,
        }
    }

    /// Check the signature, then that the root and size agree with the frontier. A forged field
    /// is reported as a bad signature before any consistency question arises.
    #[must_use]
    pub fn verify(&self) -> CheckpointVerdict {
        let message = signed_message(self.version, self.tree_size, &self.root, self.created_ms);
        let verdict = check_signing(&self.signing, &message);
        if verdict == SignatureVerdict::BadSignature {
            return CheckpointVerdict::Signature(verdict);
        }
        if self.root != self.frontier.root() || self.tree_size != self.frontier.leaf_count() {
            return CheckpointVerdict::Inconsistent;
        }
        CheckpointVerdict::Signature(verdict)
    }

    /// Encode for storage: a version byte, then postcard.
    ///
    /// # Errors
    ///
    /// Returns [`CheckpointError::Codec`] if serialisation fails.
    pub fn encode(&self) -> Result<Vec<u8>, CheckpointError> {
        with_version_byte(CHECKPOINT_VERSION_V1, self)
    }

    /// Decode bytes written by [`Checkpoint::encode`].
    ///
    /// # Errors
    ///
    /// Returns [`CheckpointError::UnknownVersion`] for any other leading version byte or inner
    /// version, [`CheckpointError::Codec`] for malformed bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, CheckpointError> {
        let decoded: Self = postcard::from_bytes(split_version(bytes, CHECKPOINT_VERSION_V1)?)?;
        if decoded.version == CHECKPOINT_VERSION_V1 {
            Ok(decoded)
        } else {
            Err(CheckpointError::UnknownVersion(decoded.version))
        }
    }

    /// The offline-verifiable form, without the frontier.
    #[must_use]
    pub fn export(&self) -> ExportBlob {
        ExportBlob {
            version: EXPORT_VERSION_V1,
            tree_size: self.tree_size,
            root: self.root,
            created_ms: self.created_ms,
            signing: self.signing.clone(),
        }
    }
}

impl ExportBlob {
    /// Check the signature from the blob alone. The signed message uses the checkpoint format
    /// version, which is the only one this blob version can carry.
    #[must_use]
    pub fn verify(&self) -> SignatureVerdict {
        let message = signed_message(
            CHECKPOINT_VERSION_V1,
            self.tree_size,
            &self.root,
            self.created_ms,
        );
        check_signing(&self.signing, &message)
    }

    /// Encode as one self-contained value: a version byte, then postcard.
    ///
    /// # Errors
    ///
    /// Returns [`CheckpointError::Codec`] if serialisation fails.
    pub fn encode(&self) -> Result<Vec<u8>, CheckpointError> {
        with_version_byte(EXPORT_VERSION_V1, self)
    }

    /// Decode bytes written by [`ExportBlob::encode`].
    ///
    /// # Errors
    ///
    /// Returns [`CheckpointError::UnknownVersion`] for any other leading version byte or inner
    /// version, [`CheckpointError::Codec`] for malformed bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, CheckpointError> {
        let decoded: Self = postcard::from_bytes(split_version(bytes, EXPORT_VERSION_V1)?)?;
        if decoded.version == EXPORT_VERSION_V1 {
            Ok(decoded)
        } else {
            Err(CheckpointError::UnknownVersion(decoded.version))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::audit::merkle::leaf_hash;
    use crate::audit::signing::{CheckpointSigner, KeyOutcome, resolve_key};

    fn frontier(count: u8) -> Frontier {
        let mut frontier = Frontier::new();
        for index in 0..count {
            frontier.append(leaf_hash(&[index])).unwrap();
        }
        frontier
    }

    fn signer(dir: &tempfile::TempDir) -> CheckpointSigner {
        match resolve_key(true, &dir.path().join("k"), true) {
            KeyOutcome::Signer { signer, .. } => signer,
            KeyOutcome::UnsignedByConfig | KeyOutcome::KeyFailed(_) => panic!("no signer"),
        }
    }

    fn signed(dir: &tempfile::TempDir) -> Checkpoint {
        let signer = signer(dir);
        Checkpoint::build(&frontier(5), 1_000, SigningMode::Signed(&signer))
    }

    #[test]
    fn signed_checkpoint_verifies_with_its_key_id() {
        let dir = tempfile::tempdir().unwrap();
        let signer = signer(&dir);
        let checkpoint = Checkpoint::build(&frontier(5), 1_000, SigningMode::Signed(&signer));

        assert_eq!(
            checkpoint.verify(),
            CheckpointVerdict::Signature(SignatureVerdict::ValidSigned {
                key_id: signer.key_id()
            })
        );
    }

    #[test]
    fn changing_size_root_or_time_is_a_bad_signature() {
        let dir = tempfile::tempdir().unwrap();
        let original = signed(&dir);
        let bad = CheckpointVerdict::Signature(SignatureVerdict::BadSignature);

        let mut size = original.clone();
        size.tree_size += 1;
        assert_eq!(size.verify(), bad);

        let mut root = original.clone();
        *root.root.first_mut().unwrap() ^= 1;
        assert_eq!(root.verify(), bad);

        let mut time = original;
        time.created_ms += 1;
        assert_eq!(time.verify(), bad);
    }

    #[test]
    fn changing_one_signature_byte_is_a_bad_signature() {
        let dir = tempfile::tempdir().unwrap();
        let mut checkpoint = signed(&dir);
        let SigningState::Signed {
            ref mut signature, ..
        } = checkpoint.signing
        else {
            panic!("expected signed");
        };
        *signature.first_mut().unwrap() ^= 1;

        assert_eq!(
            checkpoint.verify(),
            CheckpointVerdict::Signature(SignatureVerdict::BadSignature)
        );
    }

    #[test]
    fn root_disagreeing_with_the_frontier_is_inconsistent() {
        let dir = tempfile::tempdir().unwrap();
        let signer = signer(&dir);
        let mut checkpoint = Checkpoint::build(&frontier(5), 1, SigningMode::Signed(&signer));
        // Same size, different content: the signed root is the original, the frontier is not.
        checkpoint.frontier = {
            let mut other = Frontier::new();
            for index in 10..15_u8 {
                other.append(leaf_hash(&[index])).unwrap();
            }
            other
        };

        assert_eq!(checkpoint.verify(), CheckpointVerdict::Inconsistent);
    }

    #[test]
    fn unsigned_states_are_reported_and_still_checked_for_consistency() {
        let unsigned = Checkpoint::build(&frontier(3), 1, SigningMode::UnsignedByConfig);
        assert_eq!(
            unsigned.verify(),
            CheckpointVerdict::Signature(SignatureVerdict::UnsignedByConfig)
        );
        let mut failed = Checkpoint::build(&frontier(3), 1, SigningMode::UnsignedKeyFailed);
        assert_eq!(
            failed.verify(),
            CheckpointVerdict::Signature(SignatureVerdict::UnsignedKeyFailed)
        );
        failed.tree_size = 99;
        assert_eq!(failed.verify(), CheckpointVerdict::Inconsistent);
    }

    #[test]
    fn stored_checkpoint_round_trips_and_rejects_unknown_versions() {
        let dir = tempfile::tempdir().unwrap();
        let checkpoint = signed(&dir);
        let bytes = checkpoint.encode().unwrap();

        assert_eq!(bytes.first(), Some(&CHECKPOINT_VERSION_V1));
        assert_eq!(Checkpoint::decode(&bytes).unwrap(), checkpoint);

        let mut unknown = bytes;
        unknown.splice(0..1, [9]);
        assert!(matches!(
            Checkpoint::decode(&unknown),
            Err(CheckpointError::UnknownVersion(9))
        ));
        assert!(matches!(
            Checkpoint::decode(&[]),
            Err(CheckpointError::Empty)
        ));
    }

    #[test]
    fn export_blob_round_trips_and_verifies_alone() {
        let dir = tempfile::tempdir().unwrap();
        let checkpoint = signed(&dir);
        let bytes = checkpoint.export().encode().unwrap();

        let blob = ExportBlob::decode(&bytes).unwrap();

        assert!(matches!(
            blob.verify(),
            SignatureVerdict::ValidSigned { .. }
        ));

        let mut tampered = blob;
        tampered.tree_size += 1;
        assert_eq!(tampered.verify(), SignatureVerdict::BadSignature);
    }

    #[test]
    fn export_blob_with_unknown_version_is_a_typed_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = signed(&dir).export().encode().unwrap();
        bytes.splice(0..1, [2]);

        assert!(matches!(
            ExportBlob::decode(&bytes),
            Err(CheckpointError::UnknownVersion(2))
        ));
    }

    #[test]
    fn checkpoint_is_due_exactly_at_multiples_of_the_interval() {
        assert!(!is_checkpoint_due(0));
        assert!(!is_checkpoint_due(1));
        assert!(!is_checkpoint_due(CHECKPOINT_INTERVAL - 1));
        assert!(is_checkpoint_due(CHECKPOINT_INTERVAL));
        assert!(!is_checkpoint_due(CHECKPOINT_INTERVAL + 1));
        assert!(is_checkpoint_due(CHECKPOINT_INTERVAL * 3));
    }
}
