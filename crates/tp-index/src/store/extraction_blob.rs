//! The `extraction_cache.facts` encoding: one zstd frame of the extraction's
//! JSON. Compression is deterministic, so equal facts stay equal blobs.
use crate::index_error::Result;
use tp_extract::Extraction;

/// Facts JSON repeats its keys heavily; higher levels gain little and cost time.
const LEVEL: i32 = 3;

pub(crate) fn encode_extraction(extraction: &Extraction) -> Result<Vec<u8>> {
    Ok(zstd::bulk::compress(
        &serde_json::to_vec(extraction)?,
        LEVEL,
    )?)
}

pub(crate) fn decode_extraction(facts: &[u8]) -> Result<Extraction> {
    Ok(serde_json::from_slice(&zstd::stream::decode_all(facts)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extraction_blob_round_trips_and_rejects_plain_json() {
        let extraction = tp_extract::extract("lib.rs", b"fn alpha() { beta(); }\nfn beta() {}\n");
        assert!(!extraction.definitions.is_empty());
        let blob = encode_extraction(&extraction).unwrap();
        assert_eq!(
            serde_json::to_value(decode_extraction(&blob).unwrap()).unwrap(),
            serde_json::to_value(&extraction).unwrap()
        );
        assert_eq!(blob, encode_extraction(&extraction).unwrap());
        assert!(decode_extraction(b"{}").is_err());
    }
}
