use axum::{body::Bytes, http::HeaderMap};
use brotli::enc::backward_references::{BrotliEncoderMode, BrotliEncoderParams};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::{Arc, Mutex, Weak},
};

pub const MIN_BYTES: usize = 8192;

const MAX_COMPRESSED_BODIES: usize = 32;
const MAX_COMPRESSED_BYTES: usize = 4 * 1024 * 1024;

/// Cache only the compressed bytes of an immutable value, never its JSON or
/// headers. A different generation has a different allocation even when the
/// revisions or stale header allow a response with the same request key.
#[derive(Default)]
pub struct CompressedBodies(Mutex<VecDeque<(Weak<Value>, Bytes)>>);

impl CompressedBodies {
    pub fn get(&self, payload: &Arc<Value>) -> Option<Bytes> {
        let mut entries = self.0.lock().expect("compressed body cache");
        let index = entries
            .iter()
            .position(|(key, _)| std::ptr::eq(key.as_ptr(), Arc::as_ptr(payload)))?;
        let entry = entries.remove(index)?;
        let result = entry.1.clone();
        entries.push_back(entry);
        Some(result)
    }

    pub fn put(&self, payload: &Arc<Value>, body: Bytes) {
        if body.len() > MAX_COMPRESSED_BYTES {
            return;
        }
        let mut entries = self.0.lock().expect("compressed body cache");
        entries.retain(|(key, _)| {
            key.strong_count() != 0 && !std::ptr::eq(key.as_ptr(), Arc::as_ptr(payload))
        });
        let mut used: usize = entries.iter().map(|(_, body)| body.len()).sum();
        while entries.len() >= MAX_COMPRESSED_BODIES || used + body.len() > MAX_COMPRESSED_BYTES {
            if let Some((_, old)) = entries.pop_front() {
                used -= old.len();
            }
        }
        entries.push_back((Arc::downgrade(payload), body));
    }
}

fn quality(raw: &str) -> f64 {
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return 0.0;
    }
    match whole {
        "0" => raw.parse().unwrap_or(0.0),
        "1" if fraction.bytes().all(|b| b == b'0') => 1.0,
        _ => 0.0,
    }
}

pub fn prefers_brotli(headers: &HeaderMap) -> bool {
    let mut encodings = HashMap::new();
    for header in headers.get_all("accept-encoding") {
        let Ok(header) = header.to_str() else {
            continue;
        };
        for entry in header.split(',') {
            let coding = entry.trim().to_ascii_lowercase();
            let mut fields = coding.split(';');
            let name = fields.next().unwrap_or("").trim();
            if !matches!(name, "br" | "gzip" | "identity" | "*") {
                continue;
            }
            let weight = fields
                .find_map(|field| field.trim().strip_prefix("q="))
                .map_or(1.0, quality);
            encodings.insert(name.to_owned(), weight);
        }
    }
    let wildcard = encodings.get("*").copied().unwrap_or(0.0);
    let br = encodings.get("br").copied().unwrap_or(wildcard);
    br > 0.0
        && br >= encodings.get("gzip").copied().unwrap_or(wildcard)
        && br >= encodings.get("identity").copied().unwrap_or(0.0)
}

struct JsNumber;

impl serde_json::ser::Formatter for JsNumber {
    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(ryu_js::Buffer::new().format_finite(value).as_bytes())
    }
}

pub fn json_bytes(value: &Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    value
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut bytes, JsNumber,
        ))
        .expect("valid timeline JSON");
    bytes
}

pub fn compress(input: &[u8]) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let params = BrotliEncoderParams {
        quality: 4,
        mode: BrotliEncoderMode::BROTLI_MODE_TEXT,
        size_hint: input.len(),
        ..BrotliEncoderParams::default()
    };
    let mut input = input;
    brotli::BrotliCompress(&mut input, &mut output, &params)?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use serde_json::json;

    #[test]
    fn compressed_cache_is_bound_to_the_immutable_payload_and_evicts_old_bytes() {
        let cache = CompressedBodies::default();
        let first = Arc::new(json!({"timeline": 1}));
        let another = Arc::new(json!({"timeline": 1}));
        cache.put(&first, Bytes::from(vec![1; MAX_COMPRESSED_BYTES / 2 + 1]));
        assert_eq!(cache.get(&first).unwrap()[0], 1);
        assert!(cache.get(&another).is_none());
        cache.put(&another, Bytes::from(vec![2; MAX_COMPRESSED_BYTES / 2 + 1]));
        assert!(cache.get(&first).is_none());
        assert_eq!(cache.get(&another).unwrap()[0], 2);
        assert_eq!(Arc::strong_count(&another), 1);
        cache.put(&another, Bytes::from(vec![3; MAX_COMPRESSED_BYTES + 1]));
        assert_eq!(cache.get(&another).unwrap()[0], 2);
    }

    #[test]
    fn negotiation_honors_weights_wildcard_and_last_duplicate() {
        for (raw, expected) in [
            ("br", true),
            ("br, gzip", true),
            ("gzip", false),
            ("br;q=0, *", false),
            ("br;q=0.1, gzip;q=0.2", false),
            ("br;q=0.123, gzip;q=0.123", true),
            ("br;q=1.001", false),
            ("br;q=.5", false),
            ("br;q=1.", true),
            ("br;q=0.75, identity", false),
            ("br;q=0.5, br;q=0", false),
            ("*;q=0.4", true),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert("accept-encoding", HeaderValue::from_static(raw));
            assert_eq!(prefers_brotli(&headers), expected, "{raw}");
        }
    }

    #[test]
    fn payload_size_uses_json_stringify_number_spelling_and_brotli_roundtrips() {
        let bytes = json_bytes(&json!([0.0, 1.0, 1e-6, 1e-7, 1e20, 1e21]));
        assert_eq!(bytes, b"[0,1,0.000001,1e-7,100000000000000000000,1e+21]");
        let compressed = compress(&bytes).unwrap();
        let mut decoded = Vec::new();
        brotli::BrotliDecompress(&mut compressed.as_slice(), &mut decoded).unwrap();
        assert_eq!(decoded, bytes);
    }
}
