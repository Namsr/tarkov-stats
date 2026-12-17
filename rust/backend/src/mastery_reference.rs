use crate::{config, now_ms, pve_feed, tarkov_profile_parser, tracked_pve_http::Source};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    env,
    error::Error,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const FILE_LIMIT: u64 = 2 * 1024 * 1024;
const BODY_LIMIT: u64 = 16 * 1024 * 1024;
const TTL: f64 = 21_600_000.0;
const NAME: &str = "weapon-mastery.json";
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Mastery {
    pub(crate) id: String,
    weapons: Vec<String>,
    pub(crate) level2: f64,
    pub(crate) level3: f64,
}
fn rows(raw: &Value) -> Option<Vec<Mastery>> {
    let mut seen = HashSet::new();
    let rows = raw.as_array().filter(|v| !v.is_empty())?;
    rows.iter()
        .map(|row| {
            let id = config::trim(row["id"].as_str()?);
            let weapons = row["weapons"]
                .as_array()?
                .iter()
                .filter_map(|v| v.as_str().map(config::trim))
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>();
            if id.is_empty() || weapons.is_empty() || !seen.insert(id) {
                return None;
            }
            let level2 = tarkov_profile_parser::number(row.get("level2")?)?;
            let level3 = tarkov_profile_parser::number(row.get("level3")?)?;
            (level2 >= 0.0 && level3 >= level2).then(|| Mastery {
                id: id.to_owned(),
                weapons,
                level2,
                level3,
            })
        })
        .collect()
}
struct Cached {
    saved_at: f64,
    entries: Vec<Mastery>,
}
fn cached(dir: &Path) -> Option<Cached> {
    let file = File::open(dir.join(NAME)).ok()?;
    let bytes = read(file, FILE_LIMIT).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let saved_at = value["savedAt"].as_f64().filter(|v| v.is_finite())?;
    if value["version"] != 1 {
        return None;
    }
    Some(Cached {
        saved_at,
        entries: rows(&value["entries"])?,
    })
}
pub(crate) fn local(dir: &Path) -> Vec<Mastery> {
    cached(dir).map(|v| v.entries).unwrap_or_default()
}
fn read(mut input: impl Read, maximum: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.by_ref().take(maximum + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > maximum {
        return Err("mastery reference is too large".into());
    }
    Ok(bytes)
}
#[derive(Deserialize)]
struct Root {
    data: ItemData,
}
#[derive(Deserialize)]
struct ItemData {
    mastering: Value,
}
fn decode(bytes: &[u8]) -> Result<Vec<Mastery>> {
    let input: Root =
        serde_json::from_slice(bytes).map_err(|_| "invalid mastery reference document")?;
    rows(&input.data.mastering).ok_or("invalid or duplicate mastery entries".into())
}
async fn fetch(source: &Source) -> Result<Vec<Mastery>> {
    let mut res = source
        .client
        .get(source.levels_url())
        .header(reqwest::header::ACCEPT, "application/json")
        .header(
            reqwest::header::CACHE_CONTROL,
            "no-cache, no-store, max-age=0",
        )
        .send()
        .await
        .map_err(|_| "mastery source request failed")?;
    if !res.status().is_success() {
        return Err("mastery source returned an unsuccessful status".into());
    }
    if res.content_length().is_some_and(|n| n > BODY_LIMIT) {
        return Err("mastery reference is too large".into());
    }
    let mut data = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|_| "mastery source read interrupted")?
    {
        if data.len().saturating_add(chunk.len()) as u64 > BODY_LIMIT {
            return Err("mastery reference is too large".into());
        }
        data.extend_from_slice(&chunk);
    }
    decode(&data)
}
fn publish(dir: &Path, entries: &[Mastery], at: i64) -> Result<()> {
    let raw = serde_json::to_vec(&json!({"version":1,"savedAt":at,"entries":entries}))?;
    if raw.len() as u64 > FILE_LIMIT {
        return Err("mastery cache is too large".into());
    }
    fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".{NAME}.{}.tmp", pve_feed::token()?));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // Do not unlink a file we did not create (e.g. an unrelated reset).
    let mut file = options.open(&temp)?;
    let written = (|| -> std::io::Result<()> {
        file.write_all(&raw)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, dir.join(NAME))
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written?;
    Ok(())
}
#[derive(PartialEq)]
enum Input {
    Default,
    Force,
    Stdin,
}
async fn update(dir: &Path, mode: Input) -> Result<Value> {
    let prior = cached(dir);
    if mode == Input::Default
        && let Some(cache) = prior.as_ref()
        && (0.0..TTL).contains(&(now_ms() as f64 - cache.saved_at))
    {
        return Ok(json!({"state":"fresh","entries":cache.entries.len(),"savedAt":cache.saved_at}));
    }
    let requested = if mode == Input::Stdin {
        decode(&read(std::io::stdin().lock(), BODY_LIMIT)?)
    } else {
        match Source::connect() {
            Some(source) => fetch(&source).await,
            None => Err("mastery source unavailable".into()),
        }
    };
    match requested {
        Ok(entries) => {
            let at = now_ms();
            publish(dir, &entries, at)?;
            Ok(json!({"state":"updated","entries":entries.len(),"savedAt":at}))
        }
        Err(error) if mode != Input::Stdin => {
            let Some(cache) = prior else {
                return Err(error);
            };
            Ok(
                json!({"state":"stale","entries":cache.entries.len(),"savedAt":cache.saved_at,"reason":error.to_string()}),
            )
        }
        Err(error) => Err(error),
    }
}
pub(crate) fn run() -> i32 {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let (dir, mode) = match args.as_slice() {
        [path] => (Path::new(path), Input::Default),
        [path, flag] if flag == "--force" => (Path::new(path), Input::Force),
        [path, flag] if flag == "--from-stdin" => (Path::new(path), Input::Stdin),
        _ => {
            eprintln!(
                "usage: tarkov-backend sync-weapon-mastery REFERENCES [--force|--from-stdin]"
            );
            return 2;
        }
    };
    let result = (|| -> Result<Value> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(update(dir, mode))
    })();
    match result {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(e) => {
            eprintln!("Tarkov mastery refresh failed: {e}");
            1
        }
    }
}
