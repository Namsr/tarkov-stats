use super::normalize::{self, Invalid, MAX_BODY, WEBP};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::io::{self, Read};
pub(crate) fn run() -> i32 {
    let as_bytes = std::env::args_os().nth(2).is_some_and(|s| s == "--bytes");
    let mut raw = Vec::new();
    if io::stdin()
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut raw)
        .is_err()
    {
        eprintln!("invalid_qr");
        return 2;
    }
    if raw.len() > MAX_BODY {
        eprintln!("qr_too_large");
        return 3;
    }
    let normalized = if as_bytes {
        normalize::from_bytes(raw)
    } else {
        let Ok(text) = std::str::from_utf8(&raw) else {
            eprintln!("invalid_qr");
            return 2;
        };
        normalize::from_base64(text)
    };
    match normalized {
        Ok(value) => {
            println!(
                "{}",
                json!({"mime":WEBP,"data":STANDARD.encode(value.bytes),"revision":value.revision})
            );
            0
        }
        Err(Invalid::TooLarge) => {
            eprintln!("qr_too_large");
            3
        }
        Err(Invalid::Data) => {
            eprintln!("invalid_qr");
            2
        }
    }
}
