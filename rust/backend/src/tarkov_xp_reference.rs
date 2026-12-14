use crate::tarkov_profile_parser::Level;
use serde::Deserialize;
use std::{collections::HashSet, io::Read, sync::OnceLock, time::Duration};

pub(crate) const URL: &str = "https://json.tarkov.dev/regular/items";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const FALLBACK: &str = include_str!("../../shared/player-levels-2026-07-22.json");

#[derive(Deserialize)]
struct Root {
    data: Data,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    player_levels: Vec<RawLevel>,
}
#[derive(Deserialize)]
struct RawLevel {
    level: f64,
    exp: f64,
}
fn validate(mut rows: Vec<Level>) -> Result<Vec<Level>, &'static str> {
    if rows.is_empty() || rows.len() > 4096 {
        return Err("invalid player level table size");
    }
    let mut seen = HashSet::with_capacity(rows.len());
    if !rows
        .iter()
        .all(|row| row.level > 0 && row.exp.is_finite() && row.exp >= 0.0 && seen.insert(row.level))
    {
        return Err("invalid or duplicate player level reference");
    }
    rows.sort_unstable_by_key(|row| row.level);
    Ok(rows)
}
fn parse(bytes: &[u8]) -> Result<Vec<Level>, &'static str> {
    let value: Root =
        serde_json::from_slice(bytes).map_err(|_| "invalid player level reference JSON")?;
    let rows = value
        .data
        .player_levels
        .into_iter()
        .map(|row| {
            if row.level.fract() != 0.0 || !(1.0..=u32::MAX as f64).contains(&row.level) {
                return Err("invalid or duplicate player level reference");
            }
            Ok(Level {
                level: row.level as u32,
                exp: row.exp,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    validate(rows)
}
pub(crate) fn fallback() -> &'static [Level] {
    static DATA: OnceLock<Vec<Level>> = OnceLock::new();
    DATA.get_or_init(|| {
        validate(serde_json::from_str(FALLBACK).expect("bundled level table"))
            .expect("valid bundled level table")
    })
}
pub(crate) async fn load_at(
    client: &reqwest::Client,
    url: &str,
) -> Result<Vec<Level>, &'static str> {
    let mut response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| "XP reference request failed")?;
    if !response.status().is_success() {
        return Err("XP reference HTTP status was not successful");
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err("XP reference is too large");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "XP reference response interrupted")?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_BYTES {
            return Err("XP reference is too large");
        }
        bytes.extend_from_slice(&chunk);
    }
    parse(&bytes)
}
pub(crate) fn client() -> Result<reqwest::Client, reqwest::Error> {
    static PROVIDER: OnceLock<()> = OnceLock::new();
    PROVIDER.get_or_init(|| {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
    });
    reqwest::Client::builder()
        .https_only(true)
        .user_agent("tarkovstats.ru")
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
}
pub(crate) async fn load(client: &reqwest::Client) -> Vec<Level> {
    match load_at(client, URL).await {
        Ok(rows) => rows,
        Err(message) => {
            eprintln!("player levels: {message}; using bundled 2026-07-22 reference");
            fallback().to_vec()
        }
    }
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = std::env::args().skip(2).collect();
    let result = match &args[..] {
        [] => {
            let selected = client().ok().zip(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .ok(),
            );
            Ok(selected.map_or_else(
                || fallback().to_vec(),
                |(client, runtime)| runtime.block_on(load(&client)),
            ))
        }
        [flag] if flag == "--offline" => Ok(fallback().to_vec()),
        [flag] if flag == "--from-stdin" => {
            let mut bytes = Vec::new();
            if std::io::stdin()
                .lock()
                .take((MAX_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .is_err()
                || bytes.len() > MAX_BYTES
            {
                Err("XP reference input is unavailable or too large")
            } else {
                parse(&bytes)
            }
        }
        _ => {
            eprintln!("usage: tarkov-backend profile-levels [--offline|--from-stdin]");
            return 2;
        }
    };
    match result {
        Ok(rows) => {
            println!(
                "{}",
                serde_json::to_string(&rows).expect("finite player level reference")
            );
            0
        }
        Err(message) => {
            eprintln!("player levels: {message}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    async fn local(body: Vec<u8>, headers: &'static str) -> (String, tokio::task::JoinHandle<()>) {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = socket.accept().await.unwrap();
            let mut request = [0; 4096];
            let got = stream.read(&mut request).await.unwrap();
            assert!(String::from_utf8_lossy(&request[..got]).starts_with("GET /levels HTTP/1.1"));
            let hdr = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n{headers}\r\n");
            let _ = stream.write_all(hdr.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        });
        (format!("http://{addr}/levels"), handle)
    }
    #[tokio::test]
    async fn reference_uses_bounded_bodies_and_rejects_bad_upstream_schema() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let valid =
            br#"{"data":{"playerLevels":[{"level":2,"exp":1000},{"level":1,"exp":0}]}}"#.to_vec();
        let (url, server) = local(valid, "Content-Type: application/json\r\n").await;
        let got = load_at(&client, &url).await.unwrap();
        assert_eq!(got.iter().map(|row| row.level).collect::<Vec<_>>(), [1, 2]);
        server.await.unwrap();
        let (url, server) = local(
            b"{\"data\":{\"playerLevels\":[]}}".to_vec(),
            "Content-Type: application/json\r\n",
        )
        .await;
        assert!(load_at(&client, &url).await.is_err());
        server.await.unwrap();
        let (url, server) = local(Vec::new(), "Content-Length: 17000000\r\n").await;
        assert_eq!(
            load_at(&client, &url).await.err(),
            Some("XP reference is too large")
        );
        server.await.unwrap();
    }
}
