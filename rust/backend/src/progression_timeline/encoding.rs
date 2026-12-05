use axum::{body::Bytes, http::HeaderMap};
use brotli::enc::backward_references::{BrotliEncoderMode, BrotliEncoderParams};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    io,
};

pub const MIN_BYTES: usize = 8192;
pub const MAX_REUSABLE_BYTES: usize = 64 * 1024;
const MAX_WIRE_BYTES: usize = 1024 * 1024;
const MAX_WIRE_ENTRIES: usize = 64;

// Key on the actual uncompressed bytes, so a refreshed or differently shaped
// answer cannot reuse an encoding generated for an older timeline.
#[derive(Default)]
pub(super) struct BrotliCache {
    entries: HashMap<Bytes, Bytes>,
    order: VecDeque<Bytes>,
    bytes: usize,
}

impl BrotliCache {
    pub fn get(&self, input: &[u8]) -> Option<Bytes> {
        self.entries.get(input).cloned()
    }

    pub fn insert(&mut self, input: &[u8], output: Bytes) {
        let size = input.len() + output.len();
        if input.len() > MAX_REUSABLE_BYTES
            || size > MAX_WIRE_BYTES
            || self.entries.contains_key(input)
        {
            return;
        }
        while self.bytes + size > MAX_WIRE_BYTES || self.entries.len() >= MAX_WIRE_ENTRIES {
            let oldest = self.order.pop_front().expect("bounded cache entry");
            let removed = self
                .entries
                .remove(&oldest)
                .expect("cache order matches entries");
            self.bytes -= oldest.len() + removed.len();
        }
        let input = Bytes::copy_from_slice(input);
        self.bytes += size;
        self.order.push_back(input.clone());
        self.entries.insert(input, output);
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
    fn brotli_cache_matches_exact_inputs_and_bounds_total_bytes() {
        let mut cache = BrotliCache::default();
        for index in 0..MAX_WIRE_ENTRIES {
            let input = vec![index as u8; MAX_REUSABLE_BYTES];
            cache.insert(&input, Bytes::from_static(b"encoded"));
        }
        assert!(cache.bytes <= MAX_WIRE_BYTES);
        assert!(cache.get(&[0; MAX_REUSABLE_BYTES]).is_none());
        let last = vec![(MAX_WIRE_ENTRIES - 1) as u8; MAX_REUSABLE_BYTES];
        assert_eq!(cache.get(&last), Some(Bytes::from_static(b"encoded")));
        let mut changed = last;
        changed[MAX_REUSABLE_BYTES - 1] = 0;
        assert!(cache.get(&changed).is_none());
        cache.insert(
            &vec![0; MAX_REUSABLE_BYTES + 1],
            Bytes::from_static(b"oversized"),
        );
        assert!(cache.get(&vec![0; MAX_REUSABLE_BYTES + 1]).is_none());

        let mut small = BrotliCache::default();
        for index in 0..=MAX_WIRE_ENTRIES {
            small.insert(&[index as u8], Bytes::from_static(b"encoded"));
        }
        assert_eq!(small.entries.len(), MAX_WIRE_ENTRIES);
        assert!(small.get(&[0]).is_none());
        assert_eq!(
            small.get(&[MAX_WIRE_ENTRIES as u8]),
            Some(Bytes::from_static(b"encoded"))
        );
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
