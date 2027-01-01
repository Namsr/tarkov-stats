use crate::{
    config,
    mastery_reference::{self, Mastery},
    progression, reference, seasonal_portrait, seasonal_reader,
    storage::Storage,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    error::Error,
    fs::File,
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

const FILE_LIMIT: u64 = 2 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn Error>>;
fn bounded(path: &Path) -> Option<Value> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > FILE_LIMIT {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}
fn metadata_file(dir: &Path, db: &Connection, cycle: &str) -> Value {
    if cycle == reference::scoped::ACTIVE {
        return reference::scoped::read(db).map(|p| p.0).unwrap_or_default();
    }
    bounded(&dir.join("achievements-seasonal.json"))
        .as_ref()
        .and_then(|v| reference::scoped::legacy(v, cycle))
        .unwrap_or(Value::Null)
}
fn from(meta: &Value, keys: &[&str]) -> Value {
    keys.iter()
        .filter_map(|key| meta.get(key))
        .find(|v| !v.is_null())
        .cloned()
        .unwrap_or(Value::Null)
}
pub(crate) fn enrich(view: &mut Value, baseline: &Value, metadata: &Value, master: &[Mastery]) {
    let reference: HashMap<_, _> = metadata
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p[0].as_str()?, &p[1])))
        .collect();
    let counts: HashMap<_, _> = baseline["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r["id"].as_str()?, r)))
        .collect();
    let eligible = baseline["total"].as_f64();
    let seasonal = view["mode"] == "seasonal";
    let source = if seasonal {
        &view["seasonalAchievements"]
    } else {
        &view["achievements"]["items"]
    };
    let mut list = source.as_array().cloned().unwrap_or_default();
    for achievement in &mut list {
        let Some(id) = achievement["id"].as_str().map(str::to_owned) else {
            continue;
        };
        let metadata = reference.get(id.as_str()).copied().unwrap_or(&Value::Null);
        let row = counts.get(id.as_str()).copied().unwrap_or(&Value::Null);
        achievement["name"] = from(metadata, &["nameEn", "name"]).as_str().map_or_else(
            || json!(achievement["name"].as_str().unwrap_or(&id)),
            |s| json!(s),
        );
        for (key, field) in [
            ("nameRu", "nameRu"),
            ("rarity", "rarity"),
            ("description", "descriptionEn"),
            ("descriptionRu", "descriptionRu"),
        ] {
            if !metadata[field].is_null() {
                achievement[key] = metadata[field].clone();
            }
        }
        if view["cycleId"] == reference::scoped::ACTIVE {
            achievement["side"] = metadata["side"].clone();
            achievement["rarity"] = metadata["rarity"].clone();
        } else if achievement["rarity"].is_null() {
            achievement["rarity"] = json!("common");
        }
        achievement["imageUrl"] = reference::image(
            metadata
                .get("imageUrl")
                .filter(|v| !v.is_null())
                .or(achievement.get("imageUrl")),
        );
        achievement["owners"] = row["owners"].clone();
        achievement["eligibleN"] = json!(eligible);
        achievement["percentage"] = if eligible.is_some_and(|n| n >= 30.0) {
            row["samplePct"].clone()
        } else {
            Value::Null
        };
        achievement["officialPercentage"] = from(
            metadata,
            &["adjustedPlayersCompletedPercent", "playersCompletedPercent"],
        );
    }
    view["achievements"]["items"] = json!(list);
    view["skills"]["achievements"] = json!(list);
    if seasonal {
        view["seasonalAchievements"] = json!(list);
    }
    let exact = master
        .iter()
        .map(|r| (r.id.as_str(), r))
        .collect::<HashMap<_, _>>();
    let folded = master
        .iter()
        .map(|r| (r.id.to_lowercase(), r))
        .collect::<HashMap<_, _>>();
    let list = view["mastering"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item["id"].as_str()?;
            let progress = item["progress"]
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)?;
            let master = exact.get(id).or_else(|| folded.get(&id.to_lowercase()))?;
            let level = if progress >= master.level3 {
                3
            } else if progress >= master.level2 {
                2
            } else {
                1
            };
            Some(json!({"id":id,"progress":progress,"weapon":master.id,"level":level}))
        })
        .collect::<Vec<_>>();
    view["mastering"]["items"] = json!(list);
}
pub(crate) async fn local_persistent(storage: &Storage, mode: &str, view: &mut Value) {
    persistent(storage, None, mode, view).await;
}
#[derive(Default)]
pub(crate) struct EnrichmentPhases {
    pub(crate) baseline: Option<u64>,
    pub(crate) metadata: Option<u64>,
    pub(crate) mastery: Option<u64>,
}
pub(crate) async fn persistent(
    storage: &Storage,
    source: Option<&reference::Reference>,
    mode: &str,
    view: &mut Value,
) -> EnrichmentPhases {
    let mut phases = EnrichmentPhases::default();
    // There is nothing to decorate in this snapshot. In particular, do not
    // wait on a cold reference fetch just to produce empty collection arrays.
    let empty = |items: &Value| items.as_array().is_some_and(Vec::is_empty);
    if empty(&view["achievements"]["items"]) && empty(&view["mastering"]["items"]) {
        enrich(view, &Value::Null, &Value::Null, &[]);
        return phases;
    }
    let get_reference = async {
        if let Some(source) = source {
            return source.get_shared(reference::Mode::Regular).await;
        }
        storage
            .read_reference(reference::Mode::Regular)
            .await
            .as_ref()
            .and_then(|value| reference::parse_persisted(value, reference::Mode::Regular))
            .map(|(entries, _)| std::sync::Arc::new(entries))
            .unwrap_or_default()
    };
    // Mastery reference is independent of achievement counts/catalogue. A
    // mastery-only profile must not wait on a cold achievements network fetch.
    let (baseline, metadata) = if empty(&view["achievements"]["items"]) {
        (Value::Null, std::sync::Arc::default())
    } else {
        let ((baseline, baseline_ms), (metadata, metadata_ms)) = tokio::join!(
            async {
                let started = Instant::now();
                let value = storage
                    .achievement_baseline(mode.into(), crate::now_ms())
                    .await;
                (value, started.elapsed().as_millis() as u64)
            },
            async {
                let started = Instant::now();
                let value = get_reference.await;
                (value, started.elapsed().as_millis() as u64)
            }
        );
        phases.baseline = Some(baseline_ms);
        phases.metadata = Some(metadata_ms);
        (
            baseline.and_then(|result| result.value).unwrap_or_default(),
            metadata,
        )
    };
    let master = if view["mastering"]["items"]
        .as_array()
        .is_some_and(|items| !items.is_empty())
    {
        let path = crate::tracked_pve_http::configured_path(&["ACHIEVEMENTS_CACHE_DIR"], "/data");
        let started = Instant::now();
        let result = tokio::task::spawn_blocking(move || mastery_reference::local(&path))
            .await
            .unwrap_or_default();
        phases.mastery = Some(started.elapsed().as_millis() as u64);
        result
    } else {
        Vec::new()
    };
    enrich(view, &baseline, &metadata, &master);
    phases
}

pub(crate) async fn seasonal(
    storage: &Storage,
    reference: &reference::Reference,
    cycle: &str,
    view: &mut Value,
) {
    let (baseline, metadata) = tokio::join!(
        storage.seasonal_achievement_baseline(cycle.into(), crate::now_ms()),
        reference.seasonal(cycle)
    );
    let baseline = baseline.and_then(|result| result.value).unwrap_or_default();
    let master = if view["mastering"]["items"]
        .as_array()
        .is_some_and(|items| !items.is_empty())
    {
        let path = crate::tracked_pve_http::configured_path(&["ACHIEVEMENTS_CACHE_DIR"], "/data");
        tokio::task::spawn_blocking(move || mastery_reference::local(&path))
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    enrich(view, &baseline, &metadata.0, &master);
}
fn job(path: &Path, references: &Path, cycle: &str, aid: i64) -> Result<Value> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let Some(profile) = seasonal_reader::read(&db, cycle, aid)? else {
        return Ok(Value::Null);
    };
    let baseline = progression::read_achievement_baseline_from(&db, cycle, crate::now_ms())
        .unwrap_or(Value::Null);
    let metadata = metadata_file(references, &db, cycle);
    let master = mastery_reference::local(references);
    let mut result = seasonal_portrait::project(&profile);
    enrich(&mut result["viewModel"], &baseline, &metadata, &master);
    Ok(result)
}
pub(crate) fn run_seasonal() -> i32 {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let [path, reference, cycle, aid] = args.as_slice() else {
        eprintln!(
            "usage: tarkov-backend render-seasonal-enriched PROGRESSION REFERENCES CYCLE AID"
        );
        return 2;
    };
    let cycle = cycle
        .to_str()
        .and_then(config::cycle)
        .filter(|c| c != "persistent");
    let aid = aid
        .to_str()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|aid| (1..=9_007_199_254_740_991).contains(aid));
    let Some((cycle, aid)) = cycle.zip(aid) else {
        eprintln!("invalid Seasonal stored identity");
        return 2;
    };
    match job(Path::new(path), Path::new(reference), &cycle, aid) {
        Ok(result) => {
            crate::log_json(&result);
            0
        }
        Err(e) => {
            eprintln!("Seasonal enriched profile read failed: {e}");
            1
        }
    }
}
