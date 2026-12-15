//! Shared validation for Arena's content-addressed compressed history format.
use flate2::bufread::GzDecoder;
use rusqlite::{Connection, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;

const MAX_GROUP: usize = 1024 * 1024;
const MAX_ROWS: usize = 64;
pub(crate) const MAX_RAW: usize = 12 * MAX_GROUP;
const MARKER: &str = "__tarkovstats_arena_history";
type Failure = Box<dyn std::error::Error>;

pub(crate) struct Reference {
    pub digest: String,
    pub index: usize,
}
pub(crate) struct Chunk {
    pub values: Vec<String>,
    pub plain_bytes: usize,
}
#[derive(Clone, Copy)]
pub(crate) enum Schema {
    Main,
    Players,
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
pub(crate) fn reference(raw: &Value) -> Result<Option<Reference>, Failure> {
    let Some(parts) = raw[MARKER].as_array() else {
        return Ok(None);
    };
    let meta = (|| {
        if raw.as_object()?.len() != 1 || parts.len() != 4 || parts[0].as_f64() != Some(1.0) {
            return None;
        }
        let digest = parts[1].as_str().filter(|s| hex(s, 64))?;
        let index = parts[2]
            .as_f64()
            .filter(|v| (0.0..MAX_ROWS as f64).contains(v) && v.fract() == 0.0)?
            as usize;
        let checksum = parts[3].as_str().filter(|s| hex(s, 16))?;
        let encoded = format!("{:x}", Sha256::digest(format!("{digest}:{index}")));
        if &encoded[..16] != checksum {
            return None;
        }
        Some(Reference {
            digest: digest.into(),
            index,
        })
    })()
    .ok_or("Arena history reference metadata or checksum is invalid")?;
    Ok(Some(meta))
}
pub(crate) fn chunk(db: &Connection, schema: Schema, digest: &str) -> Result<Chunk, Failure> {
    let schema = match schema {
        Schema::Main => "main",
        Schema::Players => "players_db",
    };
    let sql = format!(
        "SELECT row_count,plain_bytes,payload FROM {schema}.arena_history_payload_chunks
        WHERE sha256=?1 AND row_count BETWEEN 1 AND ?2 AND plain_bytes BETWEEN 2 AND ?3
          AND length(payload)<=?4"
    );
    let (rows, expected, payload): (i64, i64, Vec<u8>) = db
        .prepare_cached(&sql)?
        .query_row(
            params![
                digest,
                MAX_ROWS as i64,
                MAX_GROUP as i64,
                (MAX_GROUP + 1024) as i64
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|_| "Arena history chunk is missing or has incompatible metadata")?;
    let mut remaining = payload.as_slice();
    let mut decoded = Vec::new();
    loop {
        let mut reader = GzDecoder::new(remaining);
        reader
            .by_ref()
            .take((MAX_GROUP + 1 - decoded.len()) as u64)
            .read_to_end(&mut decoded)
            .map_err(|_| "Arena history chunk gzip decode failed")?;
        if decoded.len() > MAX_GROUP {
            return Err("Arena history chunk exceeded its output limit".into());
        }
        remaining = reader.into_inner();
        if remaining.is_empty() || remaining[0] == 0 {
            break;
        }
    }
    if decoded.len() as i64 != expected || format!("{:x}", Sha256::digest(&decoded)) != digest {
        return Err("Arena history chunk checksum or size mismatch".into());
    }
    let values: Vec<String> = serde_json::from_slice(&decoded)
        .map_err(|_| "Arena history chunk is not a UTF-8 string array")?;
    if values.len() as i64 != rows {
        return Err("Arena history chunk row count mismatch".into());
    }
    Ok(Chunk {
        values,
        plain_bytes: decoded.len(),
    })
}
