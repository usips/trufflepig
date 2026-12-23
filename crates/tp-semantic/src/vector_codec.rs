//! Stored form of a vector: 768 little-endian `f32` values of unit length. The model,
//! its input version, and normalization are part of the content key, not of each row.
use super::{DIMENSIONS, Embedding};
use crate::semantic_error::{Result, SemanticError};

const NORM_TOLERANCE: f64 = 0.001;
pub(crate) const VECTOR_BYTES: usize = DIMENSIONS * 4;

pub(crate) fn encode(vector: &Embedding) -> Result<Box<[u8; VECTOR_BYTES]>> {
    // Model callers may provide an unnormalized finite output. Normalize only
    // at the write boundary; reads validate persisted bytes before returning.
    let normalized = Embedding::from_values(vector.as_slice())?;
    let mut bytes = Vec::with_capacity(VECTOR_BYTES);
    for value in normalized.iter() {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.into_boxed_slice().try_into().map_err(|_| {
        SemanticError::from(coded!(InvalidEmbedding, "encoded vector length mismatch"))
    })
}

/// `None` for bytes that are not a finite unit vector.
pub(crate) fn decode(bytes: &[u8]) -> Option<Embedding> {
    if bytes.len() != VECTOR_BYTES {
        return None;
    }
    let values: Box<[f32; DIMENSIONS]> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect::<Box<[f32]>>()
        .try_into()
        .ok()?;
    let norm = values
        .iter()
        .map(|value| f64::from(*value).powi(2))
        .sum::<f64>()
        .sqrt();
    // A non-finite value makes the norm non-finite, which fails this comparison.
    ((norm - 1.0).abs() <= NORM_TOLERANCE).then(|| Embedding::from_box(values))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_codec_round_trips_and_rejects_invalid_bytes() {
        let mut values = vec![0.0_f32; DIMENSIONS];
        values[3] = 2.0;
        let vector = Embedding::from_box(values.into_boxed_slice().try_into().unwrap());
        let bytes = encode(&vector).unwrap();
        assert_eq!(decode(bytes.as_slice()).unwrap()[3], 1.0);
        assert!(decode(&bytes[..VECTOR_BYTES - 1]).is_none());
        assert!(decode(&[0; VECTOR_BYTES]).is_none());
        let mut wrong = *bytes;
        wrong[..4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(decode(&wrong).is_none());
        wrong[..4].copy_from_slice(&2.0_f32.to_le_bytes());
        assert!(decode(&wrong).is_none());
    }
}
