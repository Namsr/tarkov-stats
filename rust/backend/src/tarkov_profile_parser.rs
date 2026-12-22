use crate::{arena, config};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Read;

pub(crate) const PARSER: u8 = 2;
const PVE_SKILL_CUTOFF: f64 = 1_763_154_000.0;
const MAX_INPUT: usize = 8 * 1024 * 1024;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Level {
    pub(crate) level: u32,
    pub(crate) exp: f64,
}
#[derive(Deserialize)]
struct Input {
    profile: Value,
    #[serde(default)]
    levels: Vec<Level>,
}

pub(crate) fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Null => Some(0.0),
        Value::Bool(v) => Some(f64::from(u8::from(*v))),
        Value::Number(v) => v.as_f64(),
        Value::String(v) => arena::number(v),
        Value::Array(values) if values.is_empty() => Some(0.0),
        Value::Array(values) if values.len() == 1 => match &values[0] {
            Value::Null | Value::String(_) | Value::Number(_) | Value::Array(_) => {
                number(&values[0])
            }
            _ => None,
        },
        _ => None,
    }
    .filter(|n| n.is_finite())
}
fn exact(value: &Value) -> Option<i64> {
    value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && (0.0..=MAX_SAFE).contains(n))
        .map(|n| n as i64)
}
fn defined<'a>(values: impl IntoIterator<Item = &'a Value>) -> Option<&'a Value> {
    values.into_iter().find(|value| !value.is_null())
}
fn has_entries(value: &Value) -> bool {
    value.is_null() || value.is_object()
}
fn round(n: f64, base: f64) -> f64 {
    let n = n * base;
    let floor = n.floor();
    let result = (floor + f64::from(u8::from(n - floor >= 0.5))) / base;
    if result == 0.0 { 0.0 } else { result }
}
fn quotient(n: f64, d: f64, fallback: f64) -> f64 {
    if d > 0.0 { n / d } else { fallback }
}
struct Counters<'a>(&'a [Value]);
impl<'a> Counters<'a> {
    fn new(raw: &'a Value) -> Result<Self, &'static str> {
        if raw.is_null() {
            return Ok(Self(&[]));
        }
        let array = raw.as_array().ok_or("invalid profile counters")?;
        if array
            .iter()
            .any(|entry| entry.get("Key").is_none_or(|key| !key.is_array()))
        {
            return Err("invalid profile counter key");
        }
        Ok(Self(array))
    }
    fn value(&self, keys: &[&str]) -> Option<&'a Value> {
        self.0
            .iter()
            .find(|entry| {
                entry["Key"].as_array().is_some_and(|got| {
                    got.len() == keys.len()
                        && got
                            .iter()
                            .zip(keys)
                            .all(|(item, key)| item.as_str() == Some(*key))
                })
            })
            .and_then(|entry| entry.get("Value"))
    }
    fn get(&self, keys: &[&str]) -> f64 {
        self.value(keys).and_then(number).unwrap_or(0.0)
    }
    fn exact(&self, keys: &[&str]) -> Option<i64> {
        self.value(keys).and_then(exact)
    }
}
fn last_skill_access(skills: &[Value]) -> Option<f64> {
    skills
        .iter()
        .filter(|skill| number(&skill["Progress"]).is_some_and(|n| n > 0.0))
        .filter_map(|skill| number(&skill["LastAccess"]))
        .filter(|value| *value > 0.0)
        .reduce(f64::max)
}
fn pve_decision(seen: Option<f64>) -> Value {
    let state = match seen {
        None => "skipped_missing_skill_date",
        Some(at) if at < PVE_SKILL_CUTOFF => "skipped_before_cutoff",
        Some(_) => "store",
    };
    json!({"state":state,"lastSkillAccess":seen})
}
pub(crate) fn level(xp: &Value, levels: &[Level]) -> u32 {
    let Some(xp) = number(xp) else {
        return 0;
    };
    let mut list = levels.iter().collect::<Vec<_>>();
    list.sort_by_key(|row| row.level);
    let mut sum = 0.0;
    let mut winner = 0;
    for row in list {
        sum += row.exp;
        if xp < sum {
            break;
        }
        winner = row.level;
    }
    winner
}
pub(crate) fn mastery(value: &Value) -> Vec<Value> {
    let mut seen = HashSet::new();
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = config::trim(entry["Id"].as_str().or_else(|| entry["id"].as_str())?);
            let progress = defined([&entry["Progress"], &entry["progress"]])
                .or(entry.get("progress"))
                .and_then(number)?;
            (!id.is_empty() && progress >= 0.0 && seen.insert(id))
                .then(|| json!({"id":id,"progress":progress}))
        })
        .collect()
}
fn risk(pmc: &Counters<'_>, raids: Option<i64>, prestige: Option<i64>) -> Value {
    let mut deaths = None;
    let mut survived = None;
    let mut kills = None;
    let mut killed_pmc = None;
    let mut streak = None;
    if let Some(raids) = raids {
        deaths = pmc.exact(&["Deaths"]).filter(|n| *n <= raids);
        survived = pmc
            .exact(&["ExitStatus", "Survived", "Pmc"])
            .filter(|n| *n <= raids);
        if deaths.zip(survived).is_some_and(|(d, s)| d + s > raids) {
            deaths = None;
            survived = None;
        }
        let valid_kills = |count: &i64| *count < 2_000_000_000 && (raids > 0 || *count == 0);
        kills = pmc.exact(&["Kills"]).filter(valid_kills);
        killed_pmc = pmc
            .exact(&["KilledPmc"])
            .filter(valid_kills)
            .filter(|count| kills.is_none_or(|all| *count <= all));
        streak = pmc
            .exact(&["LongestWinStreak", "Pmc"])
            .filter(|n| *n <= raids);
    }
    json!({"raids":raids,"deaths":deaths,"survived":survived,"kills":kills,"killedPmc":killed_pmc,"streak":streak,"prestige":prestige})
}
pub(crate) fn profile_updated_at(value: &Value) -> Option<i64> {
    number(value)
        .filter(|n| n.fract() == 0.0 && (1.0..=MAX_SAFE).contains(n))
        .map(|t| {
            if t < 1_000_000_000_000.0 {
                (t * 1000.0) as i64
            } else {
                t as i64
            }
        })
}

pub(crate) fn parse(profile: &Value, levels: &[Level]) -> Result<Value, &'static str> {
    if !profile.is_object()
        || !has_entries(&profile["info"])
        || !has_entries(&profile["skills"])
        || !(has_entries(&profile["achievements"])
            || profile["achievements"]
                .as_array()
                .is_some_and(Vec::is_empty))
    {
        return Err("invalid public profile structure");
    }
    if levels
        .iter()
        .any(|row| !row.exp.is_finite() || row.exp < 0.0)
        || levels.len() > 4096
    {
        return Err("invalid level reference");
    }
    let skills = &profile["skills"];
    let common = match &skills["Common"] {
        Value::Null => &[][..],
        Value::Array(array) => array,
        _ => return Err("invalid common skills"),
    };
    let pmc_eft = &profile["pmcStats"]["eft"];
    let scav_eft = &profile["scavStats"]["eft"];
    let pmc = Counters::new(&pmc_eft["overAllCounters"]["Items"])?;
    let scav = Counters::new(&scav_eft["overAllCounters"]["Items"])?;
    let pmc_raids = pmc.exact(&["Sessions", "Pmc"]);
    let pmc_deaths = pmc.exact(&["Deaths"]);
    let exact_kills = pmc.exact(&["KilledPmc"]);
    let raids = pmc_raids.unwrap_or(0) as f64;
    let deaths = pmc_deaths.unwrap_or(0) as f64;
    let killed_pmc = exact_kills.unwrap_or(0) as f64;
    let scav_raids = scav.get(&["Sessions", "Scav"]);
    let survived = pmc.get(&["ExitStatus", "Survived", "Pmc"]);
    let total_raids = raids + scav_raids;
    let total_survived = survived + scav.get(&["ExitStatus", "Survived", "Scav"]);
    let kills = pmc.get(&["Kills"]);
    let total_kills = kills + scav.get(&["Kills"]);
    let total_deaths = deaths + scav.get(&["Deaths"]);
    let seconds = defined([&pmc_eft["totalInGameTime"], &scav_eft["totalInGameTime"]])
        .and_then(number)
        .unwrap_or(0.0);
    let last_seen = last_skill_access(common);
    let updated = profile_updated_at(&profile["updated"]).unwrap_or(0);
    let info = &profile["info"];
    let zero = json!(0);
    let unknown = json!("Unknown");
    let xp = defined([&info["experience"], &profile["experience"]]).unwrap_or(&zero);
    let display = defined([&info["nickname"], &profile["nickname"]]).unwrap_or(&unknown);
    let mut achievements = serde_json::Map::new();
    if let Some(awards) = profile["achievements"].as_object() {
        for (id, value) in awards {
            if !config::trim(id).is_empty()
                && let Some(date) = number(value).filter(|n| *n > 0.0)
            {
                achievements.insert(id.clone(), json!(date));
            }
        }
    }
    // Keep the stable stored shape and use risk inputs only after validating
    // the joint tuple; missing exact evidence is null, never an invented zero.
    let mut stats = json!({
        "nickname":display,
        "regularRiskInputs":risk(&pmc,pmc_raids,exact(&info["prestigeLevel"])),
        "level":level(xp,levels), "prestige":defined([&info["prestigeLevel"]]).unwrap_or(&zero),
        "experience":xp,"side":defined([&info["side"]]).unwrap_or(&unknown),
        "totalRaids":total_raids,"pmcRaids":raids,"scavRaids":scav_raids,
        "survivedRaids":total_survived,"survivalRate":round(quotient(total_survived,total_raids,0.0)*100.0,10.0),
        "totalKills":total_kills,"pmcKilledPmc":exact_kills,"killedPmc":killed_pmc+scav.get(&["KilledPmc"]),
        "pvpStatsKnown":exact_kills.is_some(),"pvpStatsVersion":u8::from(pmc_raids.is_some()&&pmc_deaths.is_some()&&exact_kills.is_some()),
        "pvpStatsParserVersion":PARSER,
        "killsPerRaid":round(quotient(total_kills,total_raids,0.0),100.0),
        "kdRatio":round(quotient(total_kills,total_deaths,total_kills),100.0),
        "pmcKdRatio":round(quotient(killed_pmc,deaths,killed_pmc),100.0),
    });
    let Value::Object(mut details) = json!({
        "deaths":total_deaths,"pmcDeaths":deaths,"runThrough":pmc.get(&["ExitStatus","Runner","Pmc"]),
        "pmcSurvived":survived,"pmcSurvivalRate":round(quotient(survived,raids,0.0)*100.0,10.0),
        "pmcKills":kills,"pmcKillsPerRaid":round(quotient(kills,raids,0.0),100.0),
        "pmcExitKilled":pmc.get(&["ExitStatus","Killed","Pmc"]), "pmcExitLeft":pmc.get(&["ExitStatus","Left","Pmc"]),
        "pmcExitTransit":pmc.get(&["ExitStatus","Transit","Pmc"]), "pmcExitMia":pmc.get(&["ExitStatus","MissingInAction","Pmc"]),
        "hoursPlayed":round(seconds/3600.0,10.0), "longestWinStreak":pmc.get(&["LongestWinStreak","Pmc"]),
        "achievementsCount":profile["achievements"].as_object().map_or(0,serde_json::Map::len),
        "registrationDate":defined([&info["registrationDate"]]).unwrap_or(&zero),
        "lastActiveDate":defined([&info["lastActiveDate"]]).unwrap_or(&zero),
        "profileUpdatedAt":updated, "lastPlayedAt":last_seen.map(|t|t*1000.0),
        "avgLifespan":round(quotient(seconds,total_raids,0.0)/60.0,10.0),"totalLootValue":0,
        "weaponMastery":mastery(&skills["Mastering"]),"commonSkills":common,"achievementUnlocks":achievements,
    }) else {
        unreachable!("literal profile details");
    };
    stats
        .as_object_mut()
        .expect("literal profile stats")
        .append(&mut details);
    Ok(json!({"stats":stats,"pveDecision":pve_decision(last_seen)}))
}
pub(crate) fn run() -> i32 {
    if std::env::args_os().nth(2).is_some() {
        eprintln!("usage: tarkov-backend parse-persistent-profile < source.json");
        return 2;
    }
    let mut bytes = Vec::new();
    if std::io::stdin()
        .lock()
        .take((MAX_INPUT + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > MAX_INPUT
    {
        eprintln!("raw profile parser: input unavailable or too large");
        return 1;
    }
    let Ok(input) = serde_json::from_slice::<Input>(&bytes) else {
        eprintln!("raw profile parser: invalid input JSON");
        return 1;
    };
    match parse(&input.profile, &input.levels) {
        Ok(data) => {
            println!("{data}");
            0
        }
        Err(message) => {
            eprintln!("raw profile parser: {message}");
            1
        }
    }
}
