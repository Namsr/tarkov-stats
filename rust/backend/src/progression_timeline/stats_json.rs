//! Decode the profile JSON envelope before calculating cumulative K/D.
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::bufread::GzDecoder;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::io::Read;

const LIMIT: u64 = 8 * 1024 * 1024;
const ENVELOPE_LIMIT: usize = 12 * 1024 * 1024;
const KEYS: &[&str] = &[
    "pmcKilledPmc",
    "pmcKdRatio",
    "pvpStatsKnown",
    "pvpStatsVersion",
    "pvpStatsParserVersion",
    "pmcSurvived",
    "pmcKills",
    "lastPlayedAt",
    "raidsOrMatches",
    "leaderboardActivityAt",
];

fn decode(raw: &str) -> Option<Map<String, Value>> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let object = value.as_object()?;
    if object
        .get("__tarkovstats_arena_history")
        .is_some_and(Value::is_array)
    {
        return None;
    }
    let marker = object
        .get("__tarkovstats_storage")
        .and_then(Value::as_object);
    let candidate = marker.is_some_and(|m| {
        m.get("magic").and_then(Value::as_str) == Some("tarkovstats-json")
            || ["version", "codec", "sha256", "data"]
                .iter()
                .all(|k| m.contains_key(*k))
    });
    if !candidate {
        return Some(object.clone());
    }
    let marker = marker?;
    if marker.get("magic")?.as_str()? != "tarkovstats-json"
        || marker.get("version")?.as_f64()? != 1.0
        || marker.get("codec")?.as_str()? != "gzip-base64"
    {
        return None;
    }
    let hash = marker.get("sha256")?.as_str()?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let data = marker.get("data")?.as_str()?;
    if data.is_empty() || data.len() > ENVELOPE_LIMIT {
        return None;
    }
    let bytes = STANDARD.decode(data).ok()?;
    if STANDARD.encode(&bytes) != data {
        return None;
    }
    let mut remaining = bytes.as_slice();
    let mut decoded = Vec::new();
    loop {
        // Node gunzip accepts concatenated gzip members and stops at zero padding.
        let mut decoder = GzDecoder::new(remaining);
        decoder
            .by_ref()
            .take(LIMIT + 1 - decoded.len() as u64)
            .read_to_end(&mut decoded)
            .ok()?;
        if decoded.len() as u64 > LIMIT {
            return None;
        }
        remaining = decoder.into_inner();
        if remaining.is_empty() || remaining[0] == 0 {
            break;
        }
    }
    if format!("{:x}", Sha256::digest(&decoded)) != hash {
        return None;
    }
    let decoded: Value = serde_json::from_str(&String::from_utf8_lossy(&decoded)).ok()?;
    let result = decoded.as_object()?;
    if result
        .get("__tarkovstats_arena_history")
        .is_some_and(Value::is_array)
    {
        return None;
    }
    if KEYS
        .iter()
        .any(|key| match (object.get(*key), result.get(*key)) {
            (Some(Value::Number(left)), Some(Value::Number(right))) => {
                left.as_f64() != right.as_f64()
            }
            (left, right) => left != right,
        })
    {
        return None;
    }
    Some(result.clone())
}

// TypeScript catches malformed, corrupt or non-object stored stats and uses {}.
pub fn snapshot_stats(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_str)
        .and_then(decode)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;
    #[test]
    fn compressed_projection_and_corruption_are_guarded() {
        let raw = br#"{"pmcKilledPmc":7,"pvpStatsKnown":true,"extra":"hello"}"#;
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw).unwrap();
        let mut value = serde_json::json!({"__tarkovstats_storage": {"magic":"tarkovstats-json", "version":1,
            "codec":"gzip-base64", "sha256":format!("{:x}", Sha256::digest(raw)),
            "data":STANDARD.encode(encoder.finish().unwrap())}, "pmcKilledPmc":7, "pvpStatsKnown":true});
        assert_eq!(
            snapshot_stats(Some(&Value::String(value.to_string())))["pmcKilledPmc"],
            7
        );
        let mut corrupted = value.clone();
        corrupted["__tarkovstats_storage"]["sha256"] = Value::String("0".repeat(64));
        assert!(snapshot_stats(Some(&Value::String(corrupted.to_string()))).is_empty());
        value["pmcKilledPmc"] = Value::from(8);
        assert!(snapshot_stats(Some(&Value::String(value.to_string()))).is_empty());
    }
}
