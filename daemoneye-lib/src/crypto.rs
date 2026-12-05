//! Cryptographic utilities for audit trails and integrity verification.
//!
//! BLAKE3 hashing and the hash-chained audit entry encoding. The Merkle tree lives in
//! [`crate::audit::merkle`].

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Cryptographic operation errors.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CryptoError {
    #[error("Hash computation failed: {0}")]
    Hash(String),

    #[error("Signature verification failed: {0}")]
    Signature(String),

    #[error("Key generation failed: {0}")]
    Key(String),
}

/// Current hash format version.
///
/// Version history:
/// - `1`: Original colon-delimited format (epoch-seconds timestamp). Deprecated.
/// - `2`: Length-prefixed canonical encoding (RFC 3339 timestamp with sub-second precision).
pub const HASH_VERSION: u8 = 2;

/// BLAKE3 hash computation for audit trails.
pub struct Blake3Hasher;

impl Blake3Hasher {
    /// Compute BLAKE3 hash of the input data.
    pub fn hash(data: &[u8]) -> String {
        use blake3::Hasher;
        let mut hasher = Hasher::new();
        hasher.update(data);
        hasher.finalize().to_hex().to_string()
    }

    /// Compute BLAKE3 hash of a string.
    pub fn hash_string(s: &str) -> String {
        Self::hash(s.as_bytes())
    }
}

/// Audit chain entry for tamper-evident logging.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditEntry {
    /// Entry sequence number
    pub sequence: u64,
    /// Entry timestamp
    pub timestamp: chrono::DateTime<chrono::Utc>,
    /// Actor performing the action
    pub actor: String,
    /// Action performed
    pub action: String,
    /// Payload hash
    pub payload_hash: String,
    /// Previous entry hash
    pub previous_hash: Option<String>,
    /// This entry's hash
    pub entry_hash: String,
}

impl AuditEntry {
    /// Encode a single variable-length field using length-prefixed encoding.
    ///
    /// The format is `<decimal-byte-length>:<field-value>`. This is unambiguous
    /// regardless of what characters appear inside the field value, because the
    /// decoder consumes exactly the declared number of bytes and never splits on
    /// the separator character.
    fn encode_field(field: &str) -> String {
        format!("{}:{}", field.len(), field)
    }

    /// Compute the canonical hash-input string for this entry (format version 2).
    ///
    /// Each variable-length field is length-prefixed as `<byte-length>:<value>` so
    /// that fields containing `:` cannot produce collisions. The fixed-width
    /// `sequence` field is written as-is with a trailing `:` separator. The
    /// RFC 3339 timestamp is treated as a variable-length field to preserve
    /// sub-second precision.
    ///
    /// Format: `v2:<seq>:<len(ts)>:<ts><len(actor)>:<actor><len(action)>:<action><len(ph)>:<ph><len(prev)>:<prev>`
    pub fn compute_entry_hash_input(
        sequence: u64,
        timestamp: &chrono::DateTime<chrono::Utc>,
        actor: &str,
        action: &str,
        payload_hash: &str,
        previous_hash: Option<&str>,
    ) -> String {
        let ts = timestamp.to_rfc3339();
        let prev = previous_hash.unwrap_or("");
        format!(
            "v{}:{}:{}{}{}{}{}",
            HASH_VERSION,
            sequence,
            Self::encode_field(&ts),
            Self::encode_field(actor),
            Self::encode_field(action),
            Self::encode_field(payload_hash),
            Self::encode_field(prev),
        )
    }

    /// Create a new audit entry.
    pub fn new(
        sequence: u64,
        actor: String,
        action: String,
        payload: &[u8],
        previous_hash: Option<String>,
    ) -> Self {
        let payload_hash = Blake3Hasher::hash(payload);
        let timestamp = chrono::Utc::now();

        let entry_data = Self::compute_entry_hash_input(
            sequence,
            &timestamp,
            &actor,
            &action,
            &payload_hash,
            previous_hash.as_deref(),
        );
        let entry_hash = Blake3Hasher::hash_string(&entry_data);

        Self {
            sequence,
            timestamp,
            actor,
            action,
            payload_hash,
            previous_hash,
            entry_hash,
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::str_to_string,
    clippy::uninlined_format_args,
    clippy::use_debug,
    clippy::print_stdout,
    clippy::clone_on_ref_ptr,
    clippy::indexing_slicing,
    clippy::shadow_unrelated,
    clippy::shadow_reuse,
    clippy::let_underscore_must_use,
    clippy::items_after_statements,
    clippy::wildcard_enum_match_arm,
    clippy::non_ascii_literal,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_lossless,
    clippy::float_cmp,
    clippy::doc_markdown,
    clippy::missing_const_for_fn,
    clippy::unreadable_literal,
    clippy::unseparated_literal_suffix,
    clippy::semicolon_outside_block,
    clippy::redundant_clone,
    clippy::pattern_type_mismatch,
    clippy::ignore_without_reason,
    clippy::redundant_else,
    clippy::explicit_iter_loop,
    clippy::match_same_arms,
    clippy::significant_drop_tightening,
    clippy::redundant_closure_for_method_calls,
    clippy::equatable_if_let,
    clippy::manual_string_new
)]
mod tests {
    use super::*;

    #[test]
    fn test_blake3_hash() {
        let data = b"test data";
        let hash = Blake3Hasher::hash(data);
        assert_ne!(hash, "");
        assert_eq!(hash.len(), 64); // BLAKE3 produces 32 bytes = 64 hex chars
    }

    #[test]
    fn test_audit_entry_creation() {
        let entry = AuditEntry::new(
            1,
            "test-actor".to_owned(),
            "test-action".to_owned(),
            b"test payload",
            None,
        );

        assert_eq!(entry.sequence, 1);
        assert_eq!(entry.actor, "test-actor");
        assert_eq!(entry.action, "test-action");
    }

    #[test]
    fn test_compute_entry_hash_input_uses_rfc3339() {
        // Use a fixed timestamp with nanosecond sub-second precision.
        let ts = chrono::DateTime::from_timestamp_nanos(1_700_000_000_123_456_789);
        let input = AuditEntry::compute_entry_hash_input(0, &ts, "actor", "action", "phash", None);
        // The RFC 3339 representation of this timestamp includes sub-second digits.
        assert!(
            input.contains('.'),
            "hash input should include sub-second precision"
        );
        // v2 format starts with "v2:<sequence>:".
        assert!(
            input.starts_with("v2:0:"),
            "hash input should start with version and sequence number"
        );
        // All field values appear verbatim in the encoded output.
        assert!(input.contains("actor"), "hash input should contain actor");
        assert!(input.contains("action"), "hash input should contain action");
        assert!(
            input.contains("phash"),
            "hash input should contain payload hash"
        );
    }

    #[test]
    fn test_compute_entry_hash_input_colon_in_field_is_unambiguous() {
        // Fields containing ":" must produce different outputs than the same content
        // split at the colon boundary.
        let ts = chrono::Utc::now();
        // actor = "a:b", action = "c"  vs  actor = "a", action = "b:c"
        let input1 = AuditEntry::compute_entry_hash_input(0, &ts, "a:b", "c", "ph", None);
        let input2 = AuditEntry::compute_entry_hash_input(0, &ts, "a", "b:c", "ph", None);
        assert_ne!(
            input1, input2,
            "colon inside a field must not produce a collision"
        );
    }

    #[test]
    fn test_compute_entry_hash_input_with_previous_hash() {
        let ts = chrono::Utc::now();
        let prev = "abc123";
        let input = AuditEntry::compute_entry_hash_input(1, &ts, "a", "b", "c", Some(prev));
        // The previous hash value must appear verbatim somewhere in the output.
        assert!(
            input.contains(prev),
            "hash input should contain the previous hash value"
        );
    }

    #[test]
    fn test_hash_input_deterministic_for_same_timestamp() {
        // Given the same inputs, the hash input string must be identical.
        let ts = chrono::DateTime::from_timestamp(1_700_000_000, 0).expect("valid timestamp");
        let a = AuditEntry::compute_entry_hash_input(5, &ts, "actor", "action", "ph", None);
        let b = AuditEntry::compute_entry_hash_input(5, &ts, "actor", "action", "ph", None);
        assert_eq!(a, b);
    }
}
