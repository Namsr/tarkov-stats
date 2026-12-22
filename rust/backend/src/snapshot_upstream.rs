use crate::{
    snapshot_capture::{self, Input},
    snapshot_normalization::Mode,
    tarkov_profile_parser::{self, Level},
};
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

const MAX_BODY: u64 = 8 * 1024 * 1024;
const MAX_SAFE: i64 = 9_007_199_254_740_991;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    profile: Value,
    #[serde(default)]
    levels: Option<Vec<Level>>,
    captured_at: Option<i64>,
}
#[derive(Deserialize)]
struct ProfileKeys {
    profile: AchievementKeys,
}
#[derive(Deserialize)]
struct AchievementKeys {
    achievements: Option<OrderedKeys>,
}
pub(crate) fn achievement_ids(json: &[u8]) -> Result<Vec<String>, &'static str> {
    let keys = serde_json::from_slice::<AchievementKeys>(json)
        .map_err(|_| "invalid profile achievement map")?;
    Ok(keys.achievements.map(|keys| keys.0).unwrap_or_default())
}
struct OrderedKeys(Vec<String>);
impl<'de> Deserialize<'de> for OrderedKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> Visitor<'de> for Keys {
            type Value = OrderedKeys;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("achievement map or empty array")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<OrderedKeys, A::Error> {
                // players.tarkov.dev can encode an empty dictionary as [].
                if seq.next_element::<IgnoredAny>()?.is_some() {
                    return Err(serde::de::Error::custom("unexpected achievement list"));
                }
                Ok(OrderedKeys(Vec::new()))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<OrderedKeys, A::Error> {
                let mut keys = vec![];
                let mut seen = HashSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    map.next_value::<IgnoredAny>()?;
                    if seen.insert(key.clone()) {
                        keys.push(key);
                    }
                }
                // Object.keys lists canonical numeric keys first. Retain the
                // original order for all other achievement identifiers.
                keys.sort_by_key(|key| {
                    key.parse::<u32>()
                        .ok()
                        .filter(|n| *n != u32::MAX && n.to_string() == *key)
                        .unwrap_or(u32::MAX)
                });
                Ok(OrderedKeys(keys))
            }
        }
        deserializer.deserialize_any(Keys)
    }
}
#[test]
fn achievement_map_accepts_only_empty_lists_and_preserves_key_order() {
    for value in ["[]", "{}", "null"] {
        let payload = json!({"achievements":serde_json::from_str::<Value>(value).unwrap()});
        assert!(
            achievement_ids(payload.to_string().as_bytes())
                .unwrap()
                .is_empty()
        );
    }
    let nested: ProfileKeys = serde_json::from_str(r#"{"profile":{"achievements":[]}}"#).unwrap();
    assert!(nested.profile.achievements.unwrap().0.is_empty());
    assert_eq!(
        achievement_ids(br#"{"achievements":{"z":1,"2":3,"1":4,"a":5}}"#).unwrap(),
        ["1", "2", "z", "a"]
    );
    assert!(achievement_ids(br#"{"achievements":[null]}"#).is_err());
    assert!(achievement_ids(br#"{"achievements":false}"#).is_err());
}

pub(crate) enum Prepared {
    Snapshot(Input),
    Unchanged(Value),
}

#[test]
fn empty_achievement_arrays_reach_snapshot_preparation() {
    let profile = |awards: Value| {
        json!({"profile":{
            "aid":1,"updated":1790000000_i64,"info":{},"achievements":awards,
            "skills":{"Common":[{"Id":"Endurance","Progress":1,"LastAccess":1780000000}]},
            "pmcStats":{"eft":{}}
        }})
        .to_string()
    };
    for mode in [Mode::Regular, Mode::Pve] {
        let run = |awards| prepare(profile(awards).as_bytes(), 1, mode, 1700000000000);
        match (run(json!([])).unwrap(), run(json!({})).unwrap()) {
            (Prepared::Snapshot(a), Prepared::Snapshot(b)) => {
                assert!(a.achievement_ids.is_empty());
                assert_eq!(a.stats, b.stats);
            }
            _ => panic!("empty achievements changed snapshot eligibility"),
        }
        assert!(run(json!([1])).is_err());
    }
}

pub(crate) fn prepare(
    bytes: &[u8],
    aid: i64,
    mode: Mode,
    expected_ms: i64,
) -> Result<Prepared, &'static str> {
    prepare_with_levels(bytes, aid, mode, expected_ms, &[])
}

pub(crate) fn prepare_with_levels(
    bytes: &[u8],
    aid: i64,
    mode: Mode,
    expected_ms: i64,
    default_levels: &[Level],
) -> Result<Prepared, &'static str> {
    let Raw {
        mut profile,
        levels,
        captured_at,
    } = serde_json::from_slice(bytes).map_err(|_| "invalid raw profile input JSON")?;
    let actual_aid = tarkov_profile_parser::number(&profile["aid"])
        .filter(|value| value.fract() == 0.0 && *value > 0.0 && *value <= MAX_SAFE as f64)
        .map(|value| value as i64);
    if actual_aid != Some(aid) || !profile["info"].is_object() {
        return Err("public profile identity mismatch");
    }
    if matches!(mode, Mode::Pve)
        && (!profile["pmcStats"]["eft"].is_object() || !profile["skills"]["Common"].is_array())
    {
        return Err("public PvE profile schema mismatch");
    }
    let actual = tarkov_profile_parser::profile_updated_at(&profile["updated"]);
    let Some(actual) = actual.filter(|actual| *actual >= expected_ms - 1000) else {
        return Ok(Prepared::Unchanged(
            json!({"state":"stale","actualUpdatedAt":actual}),
        ));
    };
    let version = actual.max(expected_ms);
    profile["updated"] = json!(version);
    let parsed =
        tarkov_profile_parser::parse(&profile, levels.as_deref().unwrap_or(default_levels))?;
    let decision = &parsed["pveDecision"];
    if matches!(mode, Mode::Pve) && decision["state"] != "store" {
        return Ok(Prepared::Unchanged(
            json!({"state":decision["state"],"profileUpdatedAt":version,
            "lastSkillAccess":decision["lastSkillAccess"]}),
        ));
    }
    let ProfileKeys { profile: keys } =
        serde_json::from_slice(bytes).map_err(|_| "invalid achievement key map")?;
    let input = Input {
        aid,
        stats: parsed["stats"]
            .as_object()
            .ok_or("missing normalized stats")?
            .clone(),
        achievement_ids: keys.achievements.map_or_else(Vec::new, |keys| keys.0),
        upstream_updated_at: version,
        captured_at: captured_at.unwrap_or_else(crate::now_ms),
    };
    Ok(Prepared::Snapshot(input))
}
fn ingest(
    path: &Path,
    mode: Mode,
    aid: i64,
    expected: i64,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_BODY + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BODY {
        return Err("raw profile input too large".into());
    }
    match prepare(&bytes, aid, mode, expected)? {
        Prepared::Unchanged(result) => Ok(result),
        Prepared::Snapshot(input) => {
            let saved = snapshot_capture::run_input(path, mode, &input)?;
            let state = if saved["inserted"] == true {
                json!("updated")
            } else {
                saved["status"].clone()
            };
            Ok(json!({"state":state,"profileUpdatedAt":input.upstream_updated_at}))
        }
    }
}
pub(crate) fn run() -> i32 {
    let args: Vec<_> = std::env::args_os().skip(2).collect();
    let positive = |arg: &std::ffi::OsStr| {
        arg.to_str()?
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_SAFE).contains(n))
    };
    if let [path, mode, aid, expected] = args.as_slice()
        && let Some(mode) = mode.to_str().and_then(Mode::parse)
        && let (Some(aid), Some(expected)) = (positive(aid), positive(expected))
        && let Some(expected) = tarkov_profile_parser::profile_updated_at(&json!(expected))
    {
        return match ingest(Path::new(path), mode, aid, expected) {
            Ok(result) => {
                println!("{result}");
                0
            }
            Err(error) => {
                eprintln!("public profile capture: {error}");
                if error.downcast_ref::<rusqlite::Error>().is_some_and(|e| {
                    matches!(
                        e.sqlite_error_code(),
                        Some(
                            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                        )
                    )
                }) {
                    75
                } else {
                    1
                }
            }
        };
    }
    eprintln!(
        "usage: tarkov-backend capture-public-profile PATH regular|pve AID EXPECTED_VERSION < source.json"
    );
    2
}
