// Offline stage input seam for a future public-wave archive publisher.
// No DB opening, path inputs, network access, configuration, or publication.
use flate2::read::MultiGzDecoder;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;

const MAX_PROFILE_BYTES: usize = 8 * 1024 * 1024;
// Allow ordinary gzip overhead on an incompressible 8 MiB legacy payload,
// but bound decoder work spent on metadata and empty concatenated members.
const MAX_COMPRESSED_BYTES: usize = MAX_PROFILE_BYTES + 64 * 1024;
const MAX_JS_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StageError {
    UnsupportedMode,
    Payload,
    Checksum,
    Identity,
    Version,
    Counters,
}

pub(crate) fn decode_profile(
    mode: &str,
    aid: i64,
    compressed: &[u8],
    stored_sha256: &str,
) -> Result<Value, StageError> {
    if !matches!(mode, "regular" | "pve" | "arena") {
        return Err(StageError::UnsupportedMode);
    }
    if compressed.len() > MAX_COMPRESSED_BYTES {
        return Err(StageError::Payload);
    }
    let mut decompressed = Vec::new();
    MultiGzDecoder::new(compressed)
        .take((MAX_PROFILE_BYTES + 1) as u64)
        .read_to_end(&mut decompressed)
        .map_err(|_| StageError::Payload)?;
    if decompressed.len() > MAX_PROFILE_BYTES {
        return Err(StageError::Payload);
    }
    // A real stage was written from Node's UTF-8 JSON string, not arbitrary bytes.
    // Reject invalid encodings rather than attempting to repair a modified stage.
    let text = std::str::from_utf8(&decompressed).map_err(|_| StageError::Payload)?;
    if format!("{:x}", Sha256::digest(text.as_bytes())) != stored_sha256 {
        return Err(StageError::Checksum);
    }
    let profile: Value = serde_json::from_str(text).map_err(|_| StageError::Payload)?;
    let actual_aid = profile["aid"].as_f64().or_else(|| {
        profile["aid"]
            .as_str()
            .and_then(|value| value.trim_ascii().parse::<f64>().ok())
    });
    if !(1..=MAX_JS_INTEGER).contains(&aid)
        || actual_aid != Some(aid as f64)
        || !profile["info"]["nickname"].is_string()
    {
        return Err(StageError::Identity);
    }
    if !profile["updated"].as_f64().is_some_and(|updated| {
        updated.fract() == 0.0 && (1.0..=MAX_JS_INTEGER as f64).contains(&updated)
    }) {
        return Err(StageError::Version);
    }
    let counters = if mode == "arena" {
        profile["stat"]["arenaOverAllCounters"].is_object()
            || profile["stat"]["arenaOverAllCounters"].is_array()
    } else {
        profile["pmcStats"]["eft"]["overAllCounters"]
            .get("Items")
            .is_some_and(|items| items.is_array() || items.is_null())
    };
    if !counters {
        return Err(StageError::Counters);
    }
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    mod legacy_stage_vectors {
        include!("ban_archive_stage_legacy_vectors.rs");
    }

    #[test]
    fn reads_actual_legacy_archive_bytes_in_every_publication_mode() {
        for (mode, gzip, sha256) in legacy_stage_vectors::LEGACY {
            let profile = decode_profile(mode, 42, gzip, sha256).unwrap();
            assert_eq!(profile["aid"], "42");
            assert_eq!(profile["info"]["nickname"], "Player");
            assert_eq!(profile["updated"], 1766100000000_i64);
            if mode == "regular" {
                assert_eq!(
                    profile["pmcStats"]["eft"]["overAllCounters"]["unknown_counter"],
                    7,
                );
            }
        }
    }

    fn compress(raw: &[u8]) -> Vec<u8> {
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        gzip.write_all(raw).unwrap();
        gzip.finish().unwrap()
    }

    #[test]
    fn verifies_known_stage_bytes_before_decoding_every_stat() {
        let raw = br#"{"aid":"42","info":{"nickname":"Player"},"updated":1766100000000,"pmcStats":{"eft":{"overAllCounters":{"Items":null,"unknown":7}}},"stat":{"arenaOverAllCounters":{}}}"#;
        let sha = format!("{:x}", Sha256::digest(raw));
        let blob = compress(raw);
        let value = decode_profile("regular", 42, &blob, &sha).unwrap();
        assert_eq!(value["pmcStats"]["eft"]["overAllCounters"]["unknown"], 7);
        assert!(decode_profile("pve", 42, &blob, &sha).is_ok());
        assert!(decode_profile("arena", 42, &blob, &sha).is_ok());
        assert_eq!(
            decode_profile("seasonal", 42, &blob, &sha),
            Err(StageError::UnsupportedMode),
        );
        assert_eq!(
            decode_profile("regular", 43, &blob, &sha),
            Err(StageError::Identity),
        );
        assert_eq!(
            decode_profile("regular", 42, &blob, "bad"),
            Err(StageError::Checksum),
        );
        assert_eq!(
            decode_profile("regular", 42, &blob[..blob.len() - 1], &sha),
            Err(StageError::Payload),
        );
    }

    #[test]
    fn rejects_non_js_whitespace_and_invalid_stage_fields() {
        for (raw, expected) in [
            (
                r#"{"aid":"\u008542","info":{"nickname":"Player"},"updated":1}"#,
                StageError::Identity,
            ),
            (
                r#"{"aid":42,"info":{"nickname":"Player"},"updated":"1"}"#,
                StageError::Version,
            ),
            (
                r#"{"aid":42,"info":{"nickname":"Player"},"updated":1}"#,
                StageError::Counters,
            ),
        ] {
            let hash = format!("{:x}", Sha256::digest(raw));
            assert_eq!(
                decode_profile("regular", 42, &compress(raw.as_bytes()), &hash),
                Err(expected),
            );
        }
    }

    #[test]
    fn caps_encoded_bytes_even_with_zero_inflated_bytes() {
        let empty = compress(b"");
        let oversized = empty.repeat(MAX_COMPRESSED_BYTES / empty.len() + 1);
        assert!(oversized.len() > MAX_COMPRESSED_BYTES);
        // An invalid checksum would otherwise be returned after inflation.
        assert_eq!(
            decode_profile("regular", 42, &oversized, "bad"),
            Err(StageError::Payload),
        );
    }

    #[test]
    fn rejects_beyond_legacy_decompression_bound() {
        let oversized = compress(&vec![b'a'; MAX_PROFILE_BYTES + 1]);
        assert_eq!(
            decode_profile("regular", 42, &oversized, "bad"),
            Err(StageError::Payload),
        );
    }
}

#[cfg(test)]
#[path = "ban_archive_transaction_tests.rs"]
mod transaction_tests;
