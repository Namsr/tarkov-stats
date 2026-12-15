//! Transactional edits to public support-page metadata. This code does not
//! charge cards, transfer money, or contact any payment processor.
use super::{
    DEFAULT, config_from,
    normalize::{Qr, WEBP},
};
use crate::{config, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::path::Path;
use url::Url;

const SCHEMA: &str = include_str!("edit.sql");
const BAD: &str = "Invalid support payment request";
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

#[derive(Debug)]
pub(crate) enum Failure {
    Invalid(String),
    Store,
}
impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Store
    }
}
type Result<T> = std::result::Result<T, Failure>;
fn invalid(message: &str) -> Failure {
    Failure::Invalid(message.to_owned())
}
fn id(body: &Value) -> Result<i64> {
    let value = body["id"]
        .as_f64()
        .filter(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE)
        .ok_or_else(|| invalid(BAD))?;
    if value <= 0.0 {
        return Err(invalid("invalid id"));
    }
    Ok(value as i64)
}
fn text(body: &Value, field: &str, label: &str, max: usize) -> Result<Option<String>> {
    let Some(value) = body.get(field) else {
        return Ok(None);
    };
    let raw = value.as_str().ok_or_else(|| invalid(BAD))?;
    let trimmed = config::trim(raw);
    if trimmed.is_empty() {
        return Err(invalid(&format!("{label} is required")));
    }
    if trimmed.encode_utf16().count() > max {
        return Err(invalid(&format!("{label} is too long")));
    }
    Ok(Some(trimmed.into()))
}
fn link(body: &Value) -> Result<Option<String>> {
    let val = text(body, "href", "link", 300)?;
    let Some(text) = val.as_deref() else {
        return Ok(None);
    };
    if text.bytes().any(|b| b.is_ascii_control())
        || text.starts_with("//")
        || text.starts_with("/\\")
    {
        return Err(invalid("invalid link"));
    }
    if !text.starts_with('/') {
        if !text.starts_with("https://") {
            return Err(invalid("link must be a path or an https URL"));
        }
        let parsed = Url::parse(text).map_err(|_| invalid("invalid link"))?;
        if parsed.host().is_none() || !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(invalid("invalid link"));
        }
    }
    Ok(val)
}
fn mark(tx: &Connection, key: &str, value: &str, at: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO support_settings(key,value,updated_at) VALUES(?1,?2,?3)
        ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
        params![key, value, at],
    )?;
    Ok(())
}
fn seed(tx: &Connection, defaults: &Value, at: i64) -> Result<()> {
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM support_settings WHERE key='payment_seeded')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    if let Some(donations) = defaults["donations"].as_array() {
        let mut insert=tx.prepare_cached("INSERT INTO support_donation_links(name,href,sort_order,updated_at) VALUES(?1,?2,?3,?4)")?;
        for (i, item) in donations.iter().enumerate() {
            insert.execute(params![
                item["name"].as_str(),
                item["href"].as_str(),
                i as i64 + 1,
                at
            ])?;
        }
    }
    tx.execute(
        "INSERT OR IGNORE INTO support_bank_card(id,number,details,updated_at) VALUES(1,?1,?2,?3)",
        params![
            defaults["bank"]["number"].as_str(),
            defaults["bank"]["details"].as_str(),
            at
        ],
    )?;
    if let Some(crypto) = defaults["crypto"].as_array() {
        let mut insert=tx.prepare_cached("INSERT INTO support_crypto_methods(asset,network,address,qr_src,sort_order,updated_at) VALUES(?1,?2,?3,?4,?5,?6)")?;
        for (i, item) in crypto.iter().enumerate() {
            insert.execute(params![
                item["asset"].as_str(),
                item["network"].as_str(),
                item["address"].as_str(),
                item["qrSrc"].as_str(),
                i as i64 + 1,
                at
            ])?;
        }
    }
    mark(tx, "payment_seeded", "1", at)
}
fn change(
    tx: &Connection,
    body: &Value,
    defaults: &Value,
    at: i64,
    image: Option<&Qr>,
) -> Result<()> {
    let count = |table: &str, max: i64, error: &str| -> Result<()> {
        if tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| {
            r.get::<_, i64>(0)
        })? >= max
        {
            return Err(invalid(error));
        }
        Ok(())
    };
    let changed = match body["action"].as_str() {
        Some("create_donation") => {
            count("support_donation_links", 12, "too many donation services")?;
            let name = text(body, "name", "name", 60)?.ok_or_else(|| invalid(BAD))?;
            let href = link(body)?.ok_or_else(|| invalid(BAD))?;
            tx.execute(
                "INSERT INTO support_donation_links(name,href,sort_order,updated_at)
                SELECT ?1,?2,COALESCE(MAX(sort_order),0)+1,?3 FROM support_donation_links",
                params![name, href, at],
            )?
        }
        Some("update_donation") => {
            let aid = id(body)?;
            let name = text(body, "name", "name", 60)?;
            let href = link(body)?;
            let n=tx.execute("UPDATE support_donation_links SET name=COALESCE(?2,name),href=COALESCE(?3,href),updated_at=?4 WHERE id=?1",params![aid,name,href,at])?;
            if n == 0 {
                return Err(invalid("donation service not found"));
            }
            n
        }
        Some("delete_donation") => {
            let n = tx.execute(
                "DELETE FROM support_donation_links WHERE id=?1",
                [id(body)?],
            )?;
            if n == 0 {
                return Err(invalid("donation service not found"));
            }
            n
        }
        Some("update_bank") => {
            let number = text(body, "number", "card number", 64)?;
            let details = text(body, "details", "card details", 160)?;
            let active = tx
                .query_row(
                    "SELECT number,details FROM support_bank_card WHERE id=1",
                    [],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            let n = number
                .as_deref()
                .or_else(|| active.as_ref().map(|v| v.0.as_str()))
                .or(defaults["bank"]["number"].as_str());
            let d = details
                .as_deref()
                .or_else(|| active.as_ref().map(|v| v.1.as_str()))
                .or(defaults["bank"]["details"].as_str());
            tx.execute("INSERT INTO support_bank_card(id,number,details,updated_at) VALUES(1,?1,?2,?3)
                ON CONFLICT(id) DO UPDATE SET number=excluded.number,details=excluded.details,updated_at=excluded.updated_at",
                params![n,d,at])?
        }
        Some("set_section_visibility") => {
            let name = body["section"]
                .as_str()
                .filter(|v| matches!(*v, "donations" | "bank" | "crypto"))
                .ok_or_else(|| invalid(BAD))?;
            let visible = body["visible"].as_bool().ok_or_else(|| invalid(BAD))?;
            let mut active =
                config_from(tx, defaults, false)?.ok_or(Failure::Store)?["sections"].clone();
            active[name] = Value::Bool(visible);
            mark(tx, "payment_sections", &active.to_string(), at)?;
            1
        }
        Some(action @ ("create_crypto" | "update_crypto")) => {
            if body.get("qr").is_some() && image.is_none() {
                return Err(invalid("invalid_qr"));
            }
            let asset = text(body, "asset", "asset", 16)?;
            let network = text(body, "network", "network", 60)?;
            let address = text(body, "address", "address", 200)?;
            if action == "create_crypto" {
                let (Some(asset), Some(network), Some(address)) = (asset, network, address) else {
                    return Err(invalid(BAD));
                };
                count("support_crypto_methods", 16, "too many crypto methods")?;
                tx.execute("INSERT INTO support_crypto_methods(asset,network,address,sort_order,updated_at,qr_mime,qr_data,qr_revision)
                    SELECT ?1,?2,?3,COALESCE(MAX(sort_order),0)+1,?4,?5,?6,?7 FROM support_crypto_methods",
                    params![asset,network,address,at,image.map(|_|WEBP),image.map(|qr|qr.bytes.as_slice()),image.map(|qr|qr.revision.as_str())])?
            } else {
                let aid = id(body)?;
                let clear = body
                    .get("removeQr")
                    .map(|v| v.as_bool().ok_or_else(|| invalid(BAD)))
                    .transpose()?
                    .unwrap_or(false);
                if clear && image.is_some() {
                    return Err(invalid(BAD));
                }
                if let Some(qr) = image {
                    let n=tx.execute("UPDATE support_crypto_methods SET asset=COALESCE(?2,asset),network=COALESCE(?3,network),
                        address=COALESCE(?4,address),updated_at=?5,qr_mime=?6,qr_data=?7,qr_revision=?8 WHERE id=?1",
                      params![aid,asset,network,address,at,WEBP,qr.bytes,qr.revision])?;
                    if n == 0 {
                        return Err(invalid("crypto method not found"));
                    }
                    return Ok(());
                }
                let sql = if clear {
                    "UPDATE support_crypto_methods SET asset=COALESCE(?2,asset),network=COALESCE(?3,network),
                    address=COALESCE(?4,address),qr_src=NULL,qr_mime=NULL,qr_data=NULL,qr_revision=NULL,
                    updated_at=?5 WHERE id=?1"
                } else {
                    "UPDATE support_crypto_methods SET asset=COALESCE(?2,asset),
                    network=COALESCE(?3,network),address=COALESCE(?4,address),updated_at=?5 WHERE id=?1"
                };
                let n = tx.execute(sql, params![aid, asset, network, address, at])?;
                if n == 0 {
                    return Err(invalid("crypto method not found"));
                }
                n
            }
        }
        Some("delete_crypto") => {
            let n = tx.execute(
                "DELETE FROM support_crypto_methods WHERE id=?1",
                [id(body)?],
            )?;
            if n == 0 {
                return Err(invalid("crypto method not found"));
            }
            n
        }
        _ => return Err(invalid(BAD)),
    };
    if changed == 0 {
        return Err(Failure::Store);
    }
    Ok(())
}
pub(super) fn apply(path: &Path, body: &Value, image: Option<&Qr>) -> Result<Value> {
    let defaults = serde_json::from_str(DEFAULT).map_err(|_| Failure::Store)?;
    let mut db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    let at = now_ms();
    seed(&tx, &defaults, at)?;
    change(&tx, body, &defaults, at, image)?;
    let result = config_from(&tx, &defaults, false)?.ok_or(Failure::Store)?;
    tx.commit()?;
    Ok(result)
}
#[cfg(debug_assertions)]
pub(crate) fn run_fixture() -> i32 {
    use std::io::{self, Read};
    let Some(path) = std::env::args_os().nth(2) else {
        eprintln!("Missing test database path");
        return 2;
    };
    let path = Path::new(&path);
    if !path.is_file() {
        eprintln!("Expected an explicit existing fixture database");
        return 2;
    }
    let mut input = Vec::new();
    if io::stdin().take(65_537).read_to_end(&mut input).is_err() || input.len() > 65_536 {
        eprintln!("{BAD}");
        return 2;
    }
    let Ok(body) = serde_json::from_slice(&input) else {
        eprintln!("{BAD}");
        return 2;
    };
    match apply(path, &body, None) {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(Failure::Invalid(message)) => {
            eprintln!("{message}");
            2
        }
        Err(Failure::Store) => {
            eprintln!("Support content failed");
            1
        }
    }
}
