use crate::tarkov_profile_parser::{number, profile_updated_at};
use serde_json::{Map, Value, json};
use std::io::Read;

pub(crate) const PARSER_VERSION: i64 = 5;
const LIMIT: usize = 8 * 1024 * 1024;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
const MODES: [(&str, &str); 5] = [
    ("teamFight", "UnrankedTeamFight"),
    ("lastHero", "UnrankedLastHero"),
    ("checkpoint", "UnrankedCheckPoint"),
    ("blastGang", "UnrankedBlastGang"),
    ("shootOutDuo", "UnrankedShootOutDuo"),
];
const KEYS: [(&str, &str); 16] = [
    ("matches", "GamesCount"),
    ("wins", "ArenaWins"),
    ("losses", "ArenaLoses"),
    ("kills", "Kills"),
    ("deaths", "Deaths"),
    ("assists", "Assists"),
    ("headshots", "Headshots"),
    ("damage", "DamageDealt"),
    ("round_mvp", "RoundMvpCount"),
    ("match_mvp", "MatchMvpCount"),
    ("current_kill_streak", "KillsWithoutDeaths"),
    ("max_kill_streak", "MaxKillsWithoutDeaths"),
    ("current_win_streak", "WinStreak"),
    ("max_win_streak", "LongestWinStreak"),
    ("current_loss_streak", "LoseStreak"),
    ("max_loss_streak", "LongestLoseStreak"),
];
const ADDITIVE: std::ops::Range<usize> = 0..10;
const MAXIMA: [usize; 3] = [11, 13, 15];
type Counters = [Option<f64>; 16];

fn entry<'a>(group: &'a Value, key: &str) -> Option<&'a Value> {
    let source = group.get("Counters")?;
    if let Some(items) = source
        .as_array()
        .or_else(|| source.get("Items")?.as_array())
    {
        return items
            .iter()
            .find(|item| {
                let code = &item["Key"];
                code.as_str() == Some(key)
                    || code
                        .as_array()
                        .is_some_and(|keys| keys.len() == 1 && keys[0].as_str() == Some(key))
            })
            .map(|item| &item["Value"]);
    }
    source.get(key)
}
fn counter(group: &Value, key: &str) -> Option<f64> {
    entry(group, key)?.as_f64().filter(|n| {
        n.is_finite() && *n >= 0.0 && (key == "DamageDealt" || (n.fract() == 0.0 && *n <= MAX_SAFE))
    })
}
fn counters(group: &Value) -> Counters {
    KEYS.map(|(_, key)| counter(group, key))
}
fn mode_counters(group: &Value) -> Counters {
    let mut c = counters(group);
    if let Some(matches) = c[0] {
        match (c[1], c[2]) {
            (Some(wins), None) if wins <= matches && entry(group, "ArenaLoses").is_none() => {
                c[2] = Some(matches - wins)
            }
            (None, Some(losses)) if losses <= matches && entry(group, "ArenaWins").is_none() => {
                c[1] = Some(matches - losses)
            }
            _ => {}
        }
    }
    if c[0].is_none()
        && ADDITIVE.clone().all(|i| {
            c[i].unwrap_or_default() == 0.0
                && (entry(group, KEYS[i].1).is_none() || c[i] == Some(0.0))
        })
    {
        c[0] = Some(0.0);
    }
    c
}
fn complete(modes: &[Counters; 5]) -> Counters {
    let aggregate = |key: usize, maximum: bool| {
        let n = modes
            .iter()
            .filter(|c| c[0] != Some(0.0))
            .try_fold(0.0f64, |acc, c| {
                c[key].map(|n| if maximum { acc.max(n) } else { acc + n })
            })?;
        (n.is_finite() && n >= 0.0 && (key == 7 || (n.fract() == 0.0 && n <= MAX_SAFE)))
            .then_some(n)
    };
    let mut result = [None; 16];
    for key in ADDITIVE {
        result[key] = aggregate(key, false);
    }
    for key in MAXIMA {
        result[key] = aggregate(key, true);
    }
    result
}
fn well_formed(c: &Counters) -> bool {
    if c[0] == Some(0.0) {
        return ADDITIVE.clone().all(|i| c[i].unwrap_or_default() == 0.0);
    }
    matches!((c[0],c[1],c[2],c[3],c[6]),(Some(m),Some(w),Some(l),Some(k),Some(h)) if w+l<=m && h<=k)
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_f64() != Some(0.0),
        Value::String(v) => !v.is_empty(),
        _ => true,
    }
}
fn combined(group: &Value, modes: &[Counters; 5]) -> (Counters, &'static str) {
    let sum = complete(modes);
    let complete = ADDITIVE.clone().all(|i| sum[i].is_some());
    if !truthy(group) {
        return (
            sum,
            if complete {
                "complete_mode_sum"
            } else {
                "unavailable"
            },
        );
    }
    let mut direct = counters(group);
    let replace = matches!((direct[0],sum[0]),(Some(a),Some(b)) if a!=b)
        && ADDITIVE.clone().any(|i| entry(group, KEYS[i].1).is_none())
        && complete
        && modes.iter().all(well_formed);
    if replace {
        direct[..10].copy_from_slice(&sum[..10]);
    }
    (
        std::array::from_fn(|i| direct[i].or(sum[i])),
        if replace {
            "complete_mode_sum"
        } else {
            "upstream"
        },
    )
}
fn rates(c: &Counters) -> Value {
    let rate = |numerator: usize, denominator: usize, percent| {
        let n = c[numerator]?;
        let d = c[denominator]?;
        if d <= 0.0 {
            return None;
        }
        let v = n / d * if percent { 100.0 } else { 1.0 };
        (v.is_finite() && v >= 0.0 && (!percent || v <= 100.0)).then_some(v)
    };
    json!({"kd_ratio":rate(3,4,false),"win_rate":rate(1,0,true),"headshot_rate":rate(6,3,true),
        "kills_per_match":rate(3,0,false),"damage_per_match":rate(7,0,false)})
}
fn wire(c: Counters) -> Map<String, Value> {
    KEYS.into_iter()
        .zip(c)
        .map(|((key, _), value)| (key.to_owned(), json!(value)))
        .collect()
}
fn default<'a>(values: &[&'a Value]) -> Option<&'a Value> {
    values.iter().copied().find(|v| !v.is_null())
}
fn rounded(value: f64, base: f64) -> f64 {
    let value = value * base;
    let floor = value.floor();
    (floor + f64::from(u8::from(value - floor >= 0.5))) / base
}
fn legacy_ratio(kills: f64, deaths: f64) -> f64 {
    rounded(if deaths > 0.0 { kills / deaths } else { kills }, 100.0)
}
pub(crate) fn parse(profile: &Value) -> Result<Value, &'static str> {
    if !profile.is_object() {
        return Err("Arena profile must be an object");
    }
    let info = &profile["info"];
    let groups = &profile["stat"]["arenaOverAllCounters"];
    let direct = &groups["UnrankedOverall"];
    let collected = MODES.map(|(_, key)| mode_counters(&groups[key]));
    let (overall, source) = combined(direct, &collected);
    let nickname = default(&[&info["nickname"], &profile["nickname"]])
        .cloned()
        .unwrap_or_else(|| json!("Unknown"));
    let updated = profile_updated_at(&profile["updated"]).unwrap_or(0);
    let hours = profile["stat"]["totalInGameTime"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n / 3600.0);
    let mut raw = Map::new();
    raw.insert("overall".into(), direct.clone());
    let mut modes = Map::new();
    let mut legacy_modes = Vec::new();
    let mut total_kills = 0.0;
    let mut total_deaths = 0.0;
    for ((name, key), c) in MODES.into_iter().zip(collected) {
        let group = &groups[key];
        raw.insert(name.into(), group.clone());
        modes.insert(
            name.into(),
            json!({"mode":name,"hours":null,"counters":wire(c),"metrics":rates(&c)}),
        );
        let k = c[3].unwrap_or_default();
        let d = c[4].unwrap_or_default();
        total_kills += k;
        total_deaths += d;
        legacy_modes.push(
            json!({"key":name,"kills":k,"deaths":d,"kdRatio":legacy_ratio(k,d),
          "maxKillStreak":c[11].unwrap_or_default(),"roundMvp":c[8].unwrap_or_default(),
          "matchMvp":c[9].unwrap_or_default(),"maxWinStreak":c[13].unwrap_or_default()}),
        );
    }
    let arp = counter(direct, "BestArp");
    let win = counter(direct, "LongestWinStreak").unwrap_or_default();
    let kd = legacy_ratio(total_kills, total_deaths);
    let legacy = json!({"currentKillStreak":counter(direct,"KillsWithoutDeaths").unwrap_or_default(),
        "maxKillStreak":counter(direct,"MaxKillsWithoutDeaths").unwrap_or_default(),"maxWinStreak":win,
        "bestArp":arp,"currentLossStreak":counter(direct,"LoseStreak").unwrap_or_default(),
        "maxLossStreak":counter(direct,"LongestLoseStreak").unwrap_or_default(),
        "totalKills":total_kills,"totalDeaths":total_deaths,"kdRatio":kd,"modes":legacy_modes});
    let public = json!({"aid":number(&profile["aid"]).unwrap_or_default(),"nickname":nickname,"profileUpdatedAt":updated,
        "fetchedAt":null,"parserVersion":PARSER_VERSION,
        "overall":{"hours":hours,"counters":wire(overall),"metrics":rates(&overall),"bestArp":arp,"source":source},
        "modes":modes});
    let mut stats = Map::new();
    for field in [
        "level",
        "totalRaids",
        "pmcRaids",
        "scavRaids",
        "survivedRaids",
        "survivalRate",
        "killedPmc",
        "pvpStatsVersion",
        "pvpStatsParserVersion",
        "killsPerRaid",
        "pmcKdRatio",
        "pmcDeaths",
        "runThrough",
        "pmcSurvived",
        "pmcSurvivalRate",
        "pmcKills",
        "pmcKillsPerRaid",
        "pmcExitKilled",
        "pmcExitLeft",
        "pmcExitTransit",
        "pmcExitMia",
        "achievementsCount",
        "avgLifespan",
        "totalLootValue",
    ] {
        stats.insert(field.into(), json!(0));
    }
    let zero = json!(0);
    stats.extend(json!({"nickname":nickname,"prestige":default(&[&info["prestigeLevel"]]).unwrap_or(&zero),
        "experience":default(&[&info["experience"],&profile["experience"]]).unwrap_or(&zero),
        "side":default(&[&info["side"]]).cloned().unwrap_or_else(||json!("Unknown")),
        "pmcKilledPmc":null,"pvpStatsKnown":false,
        "totalKills":total_kills,"kdRatio":kd,"deaths":total_deaths,"hoursPlayed":rounded(hours.unwrap_or_default(),10.0),
        "longestWinStreak":win,"registrationDate":default(&[&info["registrationDate"]]).unwrap_or(&zero),
        "lastActiveDate":default(&[&info["lastActiveDate"]]).unwrap_or(&zero),
        "profileUpdatedAt":updated,"arena":legacy,"arenaProfile":public
    }).as_object().expect("Arena stats object").clone());
    Ok(json!({"stats":stats,"rawCounters":raw}))
}
pub(crate) fn run() -> i32 {
    if std::env::args_os().nth(2).is_some() {
        eprintln!("usage: tarkov-backend parse-arena-profile < profile.json");
        return 2;
    }
    let mut bytes = Vec::new();
    if std::io::stdin()
        .lock()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > LIMIT
    {
        eprintln!("Arena input could not be read within its size bound");
        return 1;
    }
    let outcome = serde_json::from_slice::<Value>(&bytes)
        .map_err(|_| "invalid Arena profile JSON")
        .and_then(|profile| parse(&profile));
    match outcome {
        Ok(result) => {
            crate::log_json(&result);
            0
        }
        Err(error) => {
            eprintln!("Arena parser failed: {error}");
            1
        }
    }
}
