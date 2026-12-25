use crate::{config, tarkov_profile_parser};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json, value::RawValue};
use std::io::Read;

const MAX_INPUT: u64 = 10 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Portrait<'a> {
    pub(crate) aid: i64,
    pub(crate) mode: &'a str,
    pub(crate) cycle_id: &'a str,
    #[serde(default)]
    pub(crate) profile: ProfileSource,
    pub(crate) stats: Value,
    #[serde(default)]
    pub(crate) achievement_ids: Vec<String>,
    #[serde(default)]
    pub(crate) captured_at: Value,
    // This is the already-public risk DTO, never the moderation record.
    #[serde(default)]
    pub(crate) risk: Value,
}

#[derive(Default)]
pub(crate) struct ProfileSource {
    data: Value,
    ids: Vec<String>,
}

impl ProfileSource {
    // The HTTP source reader has already validated and collected keys in wire
    // order (which serde_json::Value alone would not preserve).
    pub(crate) fn from_wire(raw: &RawValue, ids: &[String]) -> Result<Self, &'static str> {
        let data = serde_json::from_str(raw.get()).map_err(|_| "invalid raw profile")?;
        Ok(Self {
            data,
            ids: ids.to_vec(),
        })
    }

    pub(crate) fn updated(&self) -> Option<f64> {
        tarkov_profile_parser::number(&self.data["updated"])
    }

    pub(crate) fn from_raw(raw: &RawValue) -> Result<Self, &'static str> {
        let data: Value = serde_json::from_str(raw.get()).map_err(|_| "invalid raw profile")?;
        let ids = if data["achievements"].is_object() {
            crate::snapshot_upstream::achievement_ids(raw.get().as_bytes())?
        } else {
            Vec::new()
        };
        Ok(Self { data, ids })
    }
}

impl<'de> Deserialize<'de> for ProfileSource {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        Self::from_raw(&raw).map_err(serde::de::Error::custom)
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}

pub(crate) fn killed_pmc_per_raid(stats: &Value) -> Option<f64> {
    if number(&stats["pvpStatsVersion"]) != Some(1.0) || stats["pvpStatsKnown"] == false {
        return None;
    }
    let kills = number(&stats["pmcKilledPmc"]).filter(|n| *n >= 0.0)?;
    let raids = number(&stats["pmcRaids"]).filter(|n| *n > 0.0)?;
    let result = kills / raids;
    result.is_finite().then_some(result)
}

fn timestamp(value: &Value) -> Option<f64> {
    tarkov_profile_parser::number(value)
        .filter(|n| *n > 0.0)
        .map(|n| if n < 10_000_000_000.0 { n * 1000.0 } else { n })
}

fn either<'a>(value: &'a Value, key: &str, alternate: &str) -> &'a Value {
    value
        .get(key)
        .filter(|v| !v.is_null())
        .unwrap_or(&value[alternate])
}

fn achievement(id: &str, unlocked_at: &Value) -> Value {
    json!({
        "id": id, "unlockedAt": timestamp(unlocked_at), "name": null, "nameRu": null,
        "description": null, "descriptionRu": null, "imageUrl": null, "rarity": null,
        "owners": null, "eligibleN": null, "percentage": null, "officialPercentage": null
    })
}

fn skill_rows(value: &Value) -> Vec<Value> {
    value.as_array().or_else(|| value["Common"].as_array()).into_iter().flatten().filter_map(|row| {
        let id = row["Id"].as_str().or_else(|| row["id"].as_str()).filter(|id| !id.is_empty())?;
        Some(json!({
            "id": id,
            "progress": number(either(row, "Progress", "progress")),
            "pointsEarnedDuringSession": number(either(row, "PointsEarnedDuringSession", "pointsEarnedDuringSession")),
            "lastAccess": timestamp(either(row, "LastAccess", "lastAccess")),
        }))
    }).collect()
}

pub(crate) fn project(input: &Portrait<'_>) -> Value {
    let stats = &input.stats;
    let profile = &input.profile.data;
    let stat = |key: &str| number(&stats[key]);
    let known = stats["pvpStatsKnown"] != false;
    let pmc_kd = known.then(|| stat("pmcKdRatio")).flatten();
    let pmc_kills = known.then(|| stat("pmcKilledPmc")).flatten();
    let pmc_raid = stat("pmcRaids");
    let pmc_survival = stat("pmcSurvivalRate");
    let survival_in_overview = if input.mode == "regular" {
        !stats["regularRiskInputs"]
            .get("survived")
            .is_some_and(Value::is_null)
    } else {
        known
    };
    let hours = stat("hoursPlayed");
    let level = stat("level");
    let prestige = stat("prestige");
    let mut risk = input.risk.clone();
    if risk.is_object() {
        risk["mode"] = json!(input.mode);
        risk["cycleId"] = json!(input.cycle_id);
    } else {
        risk = Value::Null;
    }
    let own = if let Some(raw) = profile["achievements"].as_object() {
        input
            .profile
            .ids
            .iter()
            .filter_map(|id| raw.get(id).map(|ts| achievement(id, ts)))
            .collect::<Vec<_>>()
    } else {
        input
            .achievement_ids
            .iter()
            .map(|id| achievement(id, &stats["achievementUnlocks"][id]))
            .collect()
    };
    let mastering = stats["weaponMastery"].as_array().into_iter().flatten().filter_map(|row| {
        Some(json!({"id": row["id"].as_str()?, "progress": number(&row["progress"])?, "weapon": null, "level": null}))
    }).collect::<Vec<_>>();
    let killed_per_raid = killed_pmc_per_raid(stats);
    let mut comparison = json!({
        "hoursPlayed": hours, "pmcRaids": pmc_raid, "kdRatio": stat("kdRatio"), "pmcKdRatio": pmc_kd,
        "killsPerRaid": stat("killsPerRaid"), "killedPmcPerRaid": killed_per_raid, "pmcSurvivalRate": pmc_survival,
        "longestWinStreak": stat("longestWinStreak"), "level": level
    });
    if let Some(known) = stats.get("pvpStatsKnown") {
        comparison["pvpStatsKnown"] = known.clone();
    }
    let raw_skills = profile
        .get("skills")
        .filter(|v| !v.is_null())
        .unwrap_or(&stats["commonSkills"]);
    json!({
        "comparisonStats": comparison,
        "viewModel": {
            "identity": {"aid": input.aid, "mode": input.mode, "cycleId": input.cycle_id, "nickname": stats["nickname"]},
            "mode": input.mode, "cycleId": input.cycle_id,
            "sectionOrder": ["overview","progression","risk","comparison","statistics","achievements","mastering","skills"],
            "freshness": {"profileUpdatedAt": timestamp(&stats["profileUpdatedAt"]),
                "lastAccessAt": timestamp(&stats["lastPlayedAt"]), "capturedAt": timestamp(&input.captured_at)},
            "overview": {"lifetimePvpHours": hours, "pmcKdRatio": pmc_kd,
                "pmcSurvivalRate": if survival_in_overview { pmc_survival } else { None }, "pmcRaids": pmc_raid},
            "progression": {"level": level, "experience": stat("experience"), "prestige": prestige,
                "achievementsCount": stat("achievementsCount")},
            "risk": risk,
            "comparison": {"lifetimePvpHours": hours, "pmcRaids": pmc_raid,
                "cohortMode": input.mode, "cohortCycleId": input.cycle_id},
            "statistics": {"totalRaids": stat("totalRaids"), "survivedRaids": stat("survivedRaids"),
                "pmcRaids": pmc_raid, "scavRaids": stat("scavRaids"), "survivalRate": stat("survivalRate"),
                "pmcSurvivalRate": pmc_survival, "kdRatio": stat("kdRatio"), "pmcKdRatio": pmc_kd,
                "totalKills": stat("totalKills"), "pmcKills": pmc_kills, "deaths": stat("deaths"),
                "runThrough": stat("runThrough"), "level": level, "prestige": prestige},
            "achievements": {"items": own},
            "skills": {"kind": if input.mode == "pve" { "pve" } else { "pvp" },
                "items": skill_rows(raw_skills), "achievements": own},
            "mastering": {"items": mastering}
        }
    })
}

/// Return the owned original for the HTTP payload after projecting it, so
/// callers never need to decode (or deep-clone) the same profile again.
pub(crate) fn project_and_source(input: Portrait<'_>) -> (Value, Value) {
    (project(&input), input.profile.data)
}

pub(crate) fn run() -> i32 {
    let args = std::env::args_os().skip(2).collect::<Vec<_>>();
    let enrich_local = match args.as_slice() {
        [] => false,
        [flag] if flag == "--enrich-local" => true,
        _ => {
            eprintln!("usage: tarkov-backend render-persistent-profile [--enrich-local]");
            return 2;
        }
    };
    let input = (|| {
        let mut bytes = Vec::new();
        std::io::stdin()
            .lock()
            .take(MAX_INPUT + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() as u64 <= MAX_INPUT).then_some(bytes)
    })();
    let parsed = input
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<Portrait<'_>>(bytes).ok());
    let Some(input) = parsed.filter(|input| {
        matches!(input.mode, "regular" | "pve")
            && (1..=9_007_199_254_740_991).contains(&input.aid)
            && config::cycle(input.cycle_id).as_deref() == Some(input.cycle_id)
            && input.stats["nickname"].is_string()
    }) else {
        eprintln!("invalid persistent profile portrait input");
        return 2;
    };
    let mut result = project(&input);
    if enrich_local {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            eprintln!("profile reference storage unavailable");
            return 1;
        };
        let storage = crate::storage::Storage::start();
        runtime.block_on(crate::profile_enrichment::local_persistent(
            &storage,
            input.mode,
            &mut result["viewModel"],
        ));
    }
    crate::log_json(&result);
    0
}
