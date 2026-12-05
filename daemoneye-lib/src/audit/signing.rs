//! The checkpoint signing key and the signing state it yields.
//!
//! The key is a 32-byte Ed25519 seed in a file beside the ledger. It is created once, when the
//! ledger is empty, and never regenerated or re-permissioned: a key that is missing from a
//! non-empty ledger, unreadable, too permissive or the wrong length leaves checkpoints unsigned,
//! so a deleted key cannot be silently replaced by one the ledger's history never saw.

use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::Path;

use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use secrecy::{ExposeSecret as _, SecretBox};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize as _;

use super::merkle::Hash;

/// Seed length in bytes.
pub const SEED_LEN: usize = 32;
/// Public key length in bytes.
pub const PUBLIC_KEY_LEN: usize = 32;
/// Signature length in bytes.
pub const SIGNATURE_LEN: usize = 64;

/// Mode bits a key file must not carry: everything except owner read.
#[cfg(unix)]
const FORBIDDEN_MODE_BITS: u32 = 0o377;
#[cfg(unix)]
const KEY_FILE_MODE: u32 = 0o400;

/// The BLAKE3 hash of a public key; names a signing key without carrying it.
pub type KeyId = Hash;

/// How a checkpoint was signed, recorded inside the checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum SigningState {
    /// Signed; carries the public key that verifies the signature.
    Signed {
        public_key: [u8; PUBLIC_KEY_LEN],
        #[serde(with = "signature_bytes")]
        signature: [u8; SIGNATURE_LEN],
    },
    /// Signing is switched off in configuration.
    UnsignedByConfig,
    /// Signing is on but the key could not be used.
    UnsignedKeyFailed,
}

/// Why the key could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum KeyFailure {
    /// No key file, and the ledger already holds entries.
    Missing,
    /// The key file exists but could not be opened or read.
    Unreadable,
    /// The key file allows more than owner read.
    ModeTooWide,
    /// The key file is not exactly one seed long.
    WrongLength,
    /// A new key file could not be created.
    CreateFailed,
}

/// What the writer gets at start.
#[derive(Debug)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum KeyOutcome {
    /// A usable signer. `created` is true when this call generated the key.
    Signer {
        signer: CheckpointSigner,
        created: bool,
    },
    UnsignedByConfig,
    KeyFailed(KeyFailure),
}

/// What a checkpoint is built with.
#[derive(Debug, Clone, Copy)]
#[allow(
    clippy::exhaustive_enums,
    reason = "closed set: every match must decide each case"
)]
pub enum SigningMode<'a> {
    Signed(&'a CheckpointSigner),
    UnsignedByConfig,
    UnsignedKeyFailed,
}

/// An Ed25519 signer. The seed lives in a [`SecretBox`] and the signing key is derived only
/// while signing.
#[derive(Debug)]
pub struct CheckpointSigner {
    seed: SecretBox<[u8; SEED_LEN]>,
    public_key: [u8; PUBLIC_KEY_LEN],
}

impl CheckpointSigner {
    fn from_seed(seed: Box<[u8; SEED_LEN]>) -> Self {
        let public_key = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
        Self {
            seed: SecretBox::new(seed),
            public_key,
        }
    }

    /// The public key that verifies this signer's signatures.
    #[must_use]
    pub const fn public_key(&self) -> &[u8; PUBLIC_KEY_LEN] {
        &self.public_key
    }

    /// The id of this signer's public key.
    #[must_use]
    pub fn key_id(&self) -> KeyId {
        key_id(&self.public_key)
    }

    /// Sign `message` and return the resulting signing state.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> SigningState {
        let key = SigningKey::from_bytes(self.seed.expose_secret());
        SigningState::Signed {
            public_key: self.public_key,
            signature: key.sign(message).to_bytes(),
        }
    }
}

/// The id of a public key.
#[must_use]
pub fn key_id(public_key: &[u8; PUBLIC_KEY_LEN]) -> KeyId {
    blake3::hash(public_key).into()
}

/// Check a signature with `verify_strict`. A malformed public key is a failed check.
#[must_use]
pub fn verify_signature(
    public_key: &[u8; PUBLIC_KEY_LEN],
    message: &[u8],
    signature: &[u8; SIGNATURE_LEN],
) -> bool {
    VerifyingKey::from_bytes(public_key).is_ok_and(|key| {
        key.verify_strict(message, &Signature::from_bytes(signature))
            .is_ok()
    })
}

/// Decide the signing state at start.
///
/// With signing off the key file is not read. With signing on, a key is created only when no key
/// file exists and the ledger is empty; every other failure leaves the filesystem untouched.
#[must_use]
pub fn resolve_key(signing_enabled: bool, key_path: &Path, ledger_is_empty: bool) -> KeyOutcome {
    if !signing_enabled {
        return KeyOutcome::UnsignedByConfig;
    }
    match File::open(key_path) {
        Ok(file) => match load_seed(file) {
            Ok(seed) => KeyOutcome::Signer {
                signer: CheckpointSigner::from_seed(seed),
                created: false,
            },
            Err(failure) => KeyOutcome::KeyFailed(failure),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if ledger_is_empty {
                create_key(key_path)
            } else {
                KeyOutcome::KeyFailed(KeyFailure::Missing)
            }
        }
        Err(_error) => KeyOutcome::KeyFailed(KeyFailure::Unreadable),
    }
}

/// Check the mode of the open file, then read exactly one seed.
fn load_seed(mut file: File) -> Result<Box<[u8; SEED_LEN]>, KeyFailure> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let metadata = file.metadata().map_err(|_error| KeyFailure::Unreadable)?;
        if metadata.permissions().mode() & FORBIDDEN_MODE_BITS != 0 {
            return Err(KeyFailure::ModeTooWide);
        }
    }
    let mut bytes = Vec::with_capacity(SEED_LEN);
    // One byte past the seed length detects an over-long file without reading it all.
    let limit = u64::try_from(SEED_LEN)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let read = (&mut file).take(limit).read_to_end(&mut bytes);
    let seed = match read {
        Ok(_count) => <[u8; SEED_LEN]>::try_from(bytes.as_slice())
            .map(Box::new)
            .map_err(|_error| KeyFailure::WrongLength),
        Err(_error) => Err(KeyFailure::Unreadable),
    };
    bytes.zeroize();
    seed
}

fn create_key(key_path: &Path) -> KeyOutcome {
    let mut seed = Box::new([0_u8; SEED_LEN]);
    if getrandom::fill(seed.as_mut_slice()).is_err() {
        return KeyOutcome::KeyFailed(KeyFailure::CreateFailed);
    }
    if write_new_key_file(key_path, seed.as_slice()).is_err() {
        seed.zeroize();
        return KeyOutcome::KeyFailed(KeyFailure::CreateFailed);
    }
    KeyOutcome::Signer {
        signer: CheckpointSigner::from_seed(seed),
        created: true,
    }
}

#[cfg(unix)]
fn restrict_mode(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt as _;
    options.mode(KEY_FILE_MODE);
}

/// Non-Unix targets rely on the directory's inherited ACL.
#[cfg(not(unix))]
const fn restrict_mode(_options: &mut OpenOptions) {}

/// Create the file exclusively with its final mode in the same `open`, so it is never observable
/// at a wider mode. A partial file left by a failed write is removed so it cannot pose as a key.
fn write_new_key_file(path: &Path, seed: &[u8]) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    restrict_mode(&mut options);
    let mut file = options.open(path)?;
    let written = file.write_all(seed).and_then(|()| file.sync_all());
    if let Err(error) = written {
        drop(file);
        if let Err(remove_error) = fs::remove_file(path) {
            tracing::warn!(%remove_error, "could not remove a partially written audit key file");
        }
        return Err(error);
    }
    Ok(())
}

/// Serde for a 64-byte array, which serde does not implement natively.
mod signature_bytes {
    use std::fmt;

    use serde::de::{Error as _, SeqAccess, Visitor};
    use serde::ser::SerializeTuple as _;
    use serde::{Deserializer, Serializer};

    use super::SIGNATURE_LEN;

    pub(super) fn serialize<S: Serializer>(
        bytes: &[u8; SIGNATURE_LEN],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut tuple = serializer.serialize_tuple(SIGNATURE_LEN)?;
        for byte in bytes {
            tuple.serialize_element(byte)?;
        }
        tuple.end()
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<[u8; SIGNATURE_LEN], D::Error> {
        struct ArrayVisitor;

        impl<'de> Visitor<'de> for ArrayVisitor {
            type Value = [u8; SIGNATURE_LEN];

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "{SIGNATURE_LEN} bytes")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = [0_u8; SIGNATURE_LEN];
                for slot in &mut out {
                    *slot = seq
                        .next_element()?
                        .ok_or_else(|| A::Error::custom("signature too short"))?;
                }
                Ok(out)
            }
        }

        deserializer.deserialize_tuple(SIGNATURE_LEN, ArrayVisitor)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    fn key_path(dir: &tempfile::TempDir) -> std::path::PathBuf {
        dir.path().join("audit.key")
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn expect_signer(outcome: KeyOutcome) -> (CheckpointSigner, bool) {
        match outcome {
            KeyOutcome::Signer { signer, created } => (signer, created),
            KeyOutcome::UnsignedByConfig => panic!("unexpected UnsignedByConfig"),
            KeyOutcome::KeyFailed(failure) => panic!("unexpected key failure {failure:?}"),
        }
    }

    #[test]
    fn creates_a_key_on_an_empty_ledger_then_reloads_the_same_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_path(&dir);

        let (first, created) = expect_signer(resolve_key(true, &path, true));
        assert!(created, "first call must report the key as created");
        assert_eq!(fs::read(&path).unwrap().len(), SEED_LEN);
        #[cfg(unix)]
        assert_eq!(mode_of(&path), 0o400);

        let (second, created_again) = expect_signer(resolve_key(true, &path, false));
        assert!(!created_again, "second call must load, not create");
        assert_eq!(first.key_id(), second.key_id());
    }

    #[test]
    fn missing_key_on_a_non_empty_ledger_fails_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_path(&dir);

        let outcome = resolve_key(true, &path, false);

        assert!(matches!(
            outcome,
            KeyOutcome::KeyFailed(KeyFailure::Missing)
        ));
        assert!(!path.exists(), "a missing key must not be regenerated");
    }

    #[test]
    fn signing_off_does_not_read_the_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_path(&dir);
        fs::write(&path, b"not a key, and not 32 bytes").unwrap();

        assert!(matches!(
            resolve_key(false, &path, true),
            KeyOutcome::UnsignedByConfig
        ));
        assert!(matches!(
            resolve_key(false, &path, false),
            KeyOutcome::UnsignedByConfig
        ));
    }

    #[test]
    fn signing_off_with_a_valid_key_is_still_unsigned_by_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_path(&dir);
        expect_signer(resolve_key(true, &path, true));

        assert!(matches!(
            resolve_key(false, &path, false),
            KeyOutcome::UnsignedByConfig
        ));
    }

    #[test]
    fn wrong_length_key_file_fails_for_short_and_long() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_path(&dir);
        for len in [0_usize, 31, 33, 64] {
            fs::remove_file(&path).ok();
            fs::write(&path, vec![7_u8; len]).unwrap();
            #[cfg(unix)]
            set_mode(&path, 0o400);
            for empty in [true, false] {
                assert!(
                    matches!(
                        resolve_key(true, &path, empty),
                        KeyOutcome::KeyFailed(KeyFailure::WrongLength)
                    ),
                    "length {len}, empty ledger {empty}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn key_file_wider_than_owner_read_fails_and_keeps_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_path(&dir);
        for mode in [0o440, 0o404, 0o600, 0o644] {
            fs::remove_file(&path).ok();
            fs::write(&path, [9_u8; SEED_LEN]).unwrap();
            set_mode(&path, mode);
            for empty in [true, false] {
                assert!(
                    matches!(
                        resolve_key(true, &path, empty),
                        KeyOutcome::KeyFailed(KeyFailure::ModeTooWide)
                    ),
                    "mode {mode:o}, empty ledger {empty}"
                );
                assert_eq!(mode_of(&path), mode);
            }
        }
    }

    #[test]
    fn signature_verifies_and_a_changed_message_or_byte_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let (signer, _created) = expect_signer(resolve_key(true, &key_path(&dir), true));
        let SigningState::Signed {
            public_key,
            signature,
        } = signer.sign(b"message")
        else {
            panic!("a signer must produce Signed");
        };

        assert!(verify_signature(&public_key, b"message", &signature));
        assert!(!verify_signature(&public_key, b"messagE", &signature));
        let mut flipped = signature;
        *flipped.last_mut().unwrap() ^= 1;
        assert!(!verify_signature(&public_key, b"message", &flipped));
        assert_eq!(signer.key_id(), key_id(&public_key));
    }

    #[test]
    fn debug_output_reveals_no_seed_bytes() {
        let seed = [0xA7_u8, 0x3C, 0x91, 0x5E, 0x02, 0xD8, 0x4B, 0xF6]
            .into_iter()
            .cycle()
            .take(SEED_LEN)
            .collect::<Vec<u8>>();
        let boxed: Box<[u8; SEED_LEN]> = Box::new(seed.as_slice().try_into().unwrap());
        let signer = CheckpointSigner::from_seed(boxed);

        let shown = format!("{signer:?} {:#?}", signer.seed);

        let hex = seed.iter().fold(String::new(), |mut out, byte| {
            write!(out, "{byte:02x}").unwrap();
            out
        });
        let decimal = seed
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let hex_head: String = hex.chars().take(16).collect();
        let decimal_head: String = decimal.chars().take(20).collect();
        assert!(
            !shown.to_lowercase().contains(&hex_head),
            "hex leaked: {shown}"
        );
        assert!(!shown.contains(&decimal_head), "decimal leaked: {shown}");
        assert!(shown.contains("REDACTED"), "{shown}");
    }
}
