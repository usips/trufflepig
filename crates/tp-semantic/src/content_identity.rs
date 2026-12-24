//! Content keys bind source text to every input that can change its vector.
//! Preparation computes them in every build and the embedding cache stores
//! vectors under them, so one definition keeps both in agreement.
use super::{DIMENSIONS, INPUT_VERSION, MODEL_REVISION};
use crate::semantic_error::{Result, SemanticError};
use sha2::{Digest, Sha256};

/// The exact pooling and normalization contract used by the pinned model.
pub(super) const NORMALIZATION: &str = "l2";
/// The pinned model and tokenizer manifest.
pub(super) const MODEL_MANIFEST: &[u8] =
    include_bytes!("../../../evaluation/semantic_gate/model.json");

/// A content key as stored: the digest [`content_key`] spells in hexadecimal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentKey([u8; 32]);

impl ContentKey {
    pub fn of(text: &str) -> Self {
        Self(digest(text).into())
    }

    /// Reads the form [`content_key`] returns.
    pub fn parse(hex: &str) -> Result<Self> {
        let malformed = || SemanticError::msg("malformed content key");
        let (digits, []) = hex.as_bytes().as_chunks::<2>() else {
            return Err(malformed());
        };
        let digits: &[[u8; 2]; 32] = digits.try_into().map_err(|_| malformed())?;
        let mut bytes = [0; 32];
        for (byte, [high, low]) in bytes.iter_mut().zip(digits) {
            let value = |digit: u8| char::from(digit).to_digit(16).ok_or_else(malformed);
            *byte = (value(*high)? * 16 + value(*low)?) as u8;
        }
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        bytes.try_into().ok().map(Self)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The form [`content_key`] returns.
    pub fn to_hex(self) -> String {
        blake3::Hash::from_bytes(self.0).to_hex().to_string()
    }
}

/// Lowercase SHA-256 of `bytes`, the form asset manifests use.
pub fn sha256_hex(bytes: &[u8]) -> String {
    blake3::Hash::from_bytes(Sha256::digest(bytes).into())
        .to_hex()
        .to_string()
}

/// Keys bind source content to every input that can change its vector.
pub fn content_key(text: &str) -> String {
    ContentKey::of(text).to_hex()
}

/// Identifies those inputs apart from the text. Stored keys are valid only while
/// it holds.
pub fn key_contract() -> String {
    content_key("")
}

fn digest(text: &str) -> sha2::digest::Output<Sha256> {
    let dimensions = DIMENSIONS.to_le_bytes();
    let parts: [(&[u8], &[u8]); 6] = [
        (b"manifest", MODEL_MANIFEST),
        (b"model_revision", MODEL_REVISION.as_bytes()),
        (b"input_version", INPUT_VERSION.as_bytes()),
        (b"dimensions", &dimensions),
        (b"normalization", NORMALIZATION.as_bytes()),
        (b"content", text.as_bytes()),
    ];
    let mut digest = Sha256::new();
    for (label, value) in parts {
        digest.update((label.len() as u64).to_le_bytes());
        digest.update(label);
        digest.update((value.len() as u64).to_le_bytes());
        digest.update(value);
    }
    digest.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_and_spelled_keys_name_the_same_digest() {
        let key = ContentKey::of("fn a() {}");
        assert_eq!(key.to_hex(), content_key("fn a() {}"));
        assert_eq!(key.to_hex().len(), 64);
        assert_eq!(ContentKey::from_bytes(key.as_bytes()), Some(key));
        assert_eq!(ContentKey::from_bytes(&key.as_bytes()[1..]), None);
        assert_ne!(key, ContentKey::of("fn b() {}"));
    }

    #[test]
    fn parsed_content_keys_equal_the_digest_they_spell() {
        let key = content_key("fn a() {}");
        assert_eq!(
            ContentKey::parse(&key).unwrap(),
            ContentKey::of("fn a() {}")
        );
        for malformed in ["", "zz", &key[..62], &format!("{key}00")] {
            assert!(ContentKey::parse(malformed).is_err(), "{malformed}");
        }
    }
}
