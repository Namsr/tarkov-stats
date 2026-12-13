use crate::{
    config, progression, reference, seasonal_portrait, seasonal_reader, tarkov_profile_parser,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    error::Error,
    fs::File,
    io::Read,
    path::Path,
    time::Duration,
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
#[derive(Debug)]
pub(crate) struct Mastery {
    id: String,
    level2: f64,
    level3: f64,
}
fn mastery(root: &Value) -> Option<Vec<Mastery>> {
    if root["version"] != 1 || root["savedAt"].as_f64().is_none_or(|n| !n.is_finite()) {
        return None;
    }
    let mut seen = HashSet::new();
    let rows = root["entries"].as_array().filter(|v| !v.is_empty())?;
    rows.iter()
        .map(|row| {
            let id = config::trim(row["id"].as_str()?);
            let valid_weapon = row["weapons"]
                .as_array()?
                .iter()
                .any(|v| v.as_str().is_some_and(|s| !config::trim(s).is_empty()));
            if id.is_empty() || !valid_weapon || !seen.insert(id) {
                return None;
            }
            let level2 = tarkov_profile_parser::number(row.get("level2")?)?;
            let level3 = tarkov_profile_parser::number(row.get("level3")?)?;
            (level2 >= 0.0 && level3 >= level2).then(|| Mastery {
                id: id.to_owned(),
                level2,
                level3,
            })
        })
        .collect()
}
pub(crate) fn mastery_file(dir: &Path) -> Vec<Mastery> {
    bounded(&dir.join("weapon-mastery.json"))
        .as_ref()
        .and_then(mastery)
        .unwrap_or_default()
}
fn metadata_file(dir: &Path) -> Value {
    bounded(&dir.join("achievements-seasonal.json"))
        .as_ref()
        .and_then(|v| reference::parse_persisted(v, reference::Mode::Seasonal))
        .map(|(entries, _)| entries)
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
    let mut list = view["seasonalAchievements"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for achievement in &mut list {
        let Some(id) = achievement["id"].as_str().map(str::to_owned) else {
            continue;
        };
        let metadata = reference.get(id.as_str()).copied().unwrap_or(&Value::Null);
        let row = counts.get(id.as_str()).copied().unwrap_or(&Value::Null);
        achievement["name"] = from(metadata, &["nameEn", "name"])
            .as_str()
            .map_or_else(|| achievement["name"].clone(), |s| json!(s));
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
    view["seasonalAchievements"] = json!(list);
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
            let progress = item["progress"].as_f64()?;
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
    let metadata = metadata_file(references);
    let master = mastery_file(references);
    let mut result = seasonal_portrait::project(&profile);
    enrich(&mut result["viewModel"], &baseline, &metadata, &master);
    Ok(result)
}
pub(crate) fn run() -> i32 {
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
