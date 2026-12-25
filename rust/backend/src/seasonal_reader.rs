use crate::{config, seasonal_wire::PRESTIGE, tarkov_profile_parser};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashMap, env, error::Error, path::Path, time::Duration};
type Result<T> = std::result::Result<T, Box<dyn Error>>;
const LIMIT: usize = 8 * 1024 * 1024;

fn parsed(raw: &Value) -> Option<Value> {
    let raw = raw.as_str()?;
    if raw.len() > LIMIT {
        return None;
    }
    serde_json::from_str(raw).ok()
}
fn list(raw: &Value) -> Option<Vec<Value>> {
    match parsed(raw)? {
        Value::Array(a) => Some(a),
        _ => None,
    }
}
pub(crate) fn unlocks(raw: &Value) -> Option<Vec<(String, Option<i64>)>> {
    let mut out = HashMap::<String, Option<i64>>::new();
    for item in list(raw)? {
        let id = item
            .as_str()
            .or_else(|| item.as_object()?.get("id")?.as_str())
            .map(config::trim)
            .filter(|s| !s.is_empty())?;
        let at = if item.is_object() && !item["unlockedAt"].is_null() {
            let value = tarkov_profile_parser::number(&item["unlockedAt"]).filter(|n| *n > 0.0)?;
            Some(value.trunc() as i64)
        } else {
            None
        };
        out.entry(id.to_owned())
            .and_modify(|prev| {
                if prev.is_none() {
                    *prev = at;
                }
            })
            .or_insert(at);
    }
    let mut result = out.into_iter().collect::<Vec<_>>();
    result.sort_by_cached_key(|(id, _)| (id.to_ascii_lowercase(), id.clone()));
    Some(result)
}
fn common(raw: &Value) -> Option<Vec<Value>> {
    list(raw).filter(|rows| rows.iter().all(Value::is_object))
}
fn mastery(raw: &Value) -> Option<Vec<Value>> {
    Some(
        list(raw)?
            .into_iter()
            .filter_map(|row| {
                if !row.is_object() {
                    return None;
                }
                let id = row["id"]
                    .as_str()
                    .map(config::trim)
                    .filter(|s| !s.is_empty())?;
                let n =
                    tarkov_profile_parser::number(row.get("progress")?).filter(|n| *n >= 0.0)?;
                Some(json!({"id":id,"progress":n}))
            })
            .collect(),
    )
}
fn number(row: &Value, key: &str) -> Option<f64> {
    row.get(key)?.as_f64().filter(|n| n.is_finite())
}
fn ratio(n: Option<f64>, d: Option<f64>) -> Option<f64> {
    n.zip(d).map(|(n, d)| if d > 0.0 { n / d } else { n })
}
fn percent(n: Option<f64>, d: Option<f64>) -> Option<f64> {
    n.zip(d)
        .filter(|(_, d)| *d > 0.0)
        .map(|(n, d)| n / d * 100.0)
}
const SQL:&str="SELECT json_object('mode',p.mode,'cycleId',p.cycle_id,'aid',p.aid,'nickname',p.nickname,
 'profileUpdatedAt',p.profile_updated_at,'lastAccessAt',p.last_access_at,'lifetimePvpHours',p.lifetime_pvp_hours,
 'leaderboardActivityAt',p.leaderboard_activity_at,'pvpStatsVersion',p.pvp_stats_version,'pvpStatsParserVersion',p.pvp_stats_parser_version,
 'counters',json_object('experience',p.experience,'pmcRaids',p.pmc_raids,'scavRaids',p.scav_raids,'pmcSurvived',p.pmc_survived,
  'pmcDeaths',p.pmc_deaths,'pmcKills',p.pmc_kills,'killedPmc',p.killed_pmc,'pmcKilledPmc',p.pmc_killed_pmc),
 'firstSeenAt',p.first_seen_at,'lastSeenAt',p.last_seen_at,'linkedAchievements',p.linked_pvp_achievements,
 'linkedCount',p.linked_pvp_achievement_count,'linkedAt',p.linked_pvp_profile_updated_at,
 'snapshotCount',p.snapshot_count,'confirmedBanned',p.confirmed_banned),
 CASE WHEN s.id IS NOT NULL THEN json_object('side',s.side,'totalRaids',s.total_raids,'survivedRaids',s.survived,
 'totalKills',s.total_kills,'deaths',s.deaths,'runThrough',s.run_through,'prestige',s.prestige,
 'level',s.level,'longestWinStreak',s.longest_win_streak,'achvCount',s.achv_count,
 'perks',CASE WHEN json_valid(s.stats_json) THEN json_extract(s.stats_json,'$.selectedSeasonalPerkIds') END,
 'metadataEnvelope',CASE WHEN json_valid(s.stats_json) THEN CASE
   WHEN json_type(s.stats_json,'$.__tarkovstats_storage')='object' THEN CASE WHEN length(CAST(s.stats_json AS BLOB))<=12582912 THEN s.stats_json ELSE '' END END END,
 'achievements',s.achievements,'skills',s.common_skills,'mastery',s.weapon_mastery) END
 FROM player_profiles p LEFT JOIN progression_snapshots s ON s.id=(
   SELECT p2.id FROM progression_snapshots p2 WHERE p2.mode='seasonal'
    AND p2.cycle_id=p.cycle_id AND p2.aid=p.aid AND p2.profile_updated_at=p.profile_updated_at ORDER BY id DESC LIMIT 1)
 WHERE p.mode='seasonal' AND p.cycle_id=?1 AND p.aid=?2";
pub(crate) fn read(db: &Connection, cycle: &str, aid: i64) -> Result<Option<Value>> {
    let row = db
        .query_row(SQL, params![cycle, aid], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .optional()?;
    let Some((profile, snapshot)) = row else {
        return Ok(None);
    };
    let mut profile: Value = serde_json::from_str(&profile)?;
    let fields = profile
        .as_object_mut()
        .ok_or("invalid Seasonal stored record")?;
    let linked = list(&fields.remove("linkedAchievements").unwrap_or(Value::Null))
        .unwrap_or_default()
        .into_iter()
        .filter(Value::is_string)
        .collect::<Vec<_>>();
    let count = fields.remove("linkedCount").unwrap_or(Value::Null);
    let stamp = fields.remove("linkedAt").unwrap_or(Value::Null);
    let fallback = if stamp.is_null() {
        Value::Null
    } else {
        json!(linked.len())
    };
    let banned = fields.get("confirmedBanned").is_some_and(|v| v == 1);
    let lifetime = fields.get("lifetimePvpHours").cloned().unwrap_or_default();
    fields.insert("confirmedBanned".into(), json!(banned));
    fields.insert(
        "pvpEnrichment".into(),
        json!({"lifetimeHours":lifetime,"achievementIds":linked,
      "achievementCount":if count.is_null(){fallback}else{count},"profileUpdatedAt":stamp}),
    );
    if let Some(s) = snapshot {
        let snapshot: Value = serde_json::from_str(&s)?;
        if let Some(side) = snapshot["side"]
            .as_str()
            .map(config::trim)
            .filter(|s| !s.is_empty())
        {
            profile["side"] = json!(side);
        }
        let achievements = unlocks(&snapshot["achievements"]);
        let ids = achievements
            .iter()
            .flatten()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>();
        let inferred = PRESTIGE
            .iter()
            .rposition(|id| ids.contains(id))
            .map(|i| (i + 1) as f64);
        let prestige = match (number(&snapshot, "prestige"), inferred) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let raids = number(&snapshot, "totalRaids");
        let survived = number(&snapshot, "survivedRaids");
        let kills = number(&snapshot, "totalKills");
        let deaths = number(&snapshot, "deaths");
        let through = number(&snapshot, "runThrough").or_else(|| {
            raids
                .zip(survived.zip(deaths))
                .filter(|(total, (won, lost))| won + lost == *total)
                .map(|_| 0.0)
        });
        let c = &profile["counters"];
        // An older/incomplete stored tuple cannot certify the exact ratio.
        let pmc_kd = (profile["pvpStatsVersion"].as_f64() == Some(1.0))
            .then(|| ratio(number(c, "pmcKilledPmc"), number(c, "pmcDeaths")))
            .flatten();
        profile["seasonalStats"] = json!({"totalRaids":raids,"survivedRaids":survived,"totalKills":kills,"deaths":deaths,
            "runThrough":through,"survivalRate":percent(survived,raids),"kdRatio":ratio(kills,deaths),
            "pmcKdRatio":pmc_kd,"killsPerRaid":ratio(kills,raids),
            "pmcSurvivalRate":percent(number(c,"pmcSurvived"),number(c,"pmcRaids")),
            "level":number(&snapshot,"level"),"prestige":prestige,"longestWinStreak":number(&snapshot,"longestWinStreak"),
            "achievementsCount":number(&snapshot,"achvCount").or_else(||achievements.as_ref().map(|rows|rows.len() as f64))});
        profile["staticSignals"] = json!({"prestige":prestige.unwrap_or(0.0),
          "longestWinStreak":number(&snapshot,"longestWinStreak").unwrap_or(0.0),"achievementIds":ids});
        let envelope = snapshot["metadataEnvelope"]
            .as_str()
            .and_then(crate::progression_timeline::stats_json::decode);
        let perks = if snapshot["metadataEnvelope"].is_string() {
            envelope
                .as_ref()
                .and_then(|stats| stats.get("selectedSeasonalPerkIds"))
        } else {
            snapshot.get("perks")
        };
        if let Some(ids) = perks.and_then(crate::seasonal_wire::perk_ids) {
            profile["selectedSeasonalPerkIds"] = json!(ids);
        }
        let version = profile["profileUpdatedAt"].as_i64().unwrap_or_default();
        crate::seasonal_perks::decorate(db, cycle, aid, version, &mut profile)?;
        profile["commonSkills"] = json!(common(&snapshot["skills"]));
        profile["weaponMastery"] = json!(mastery(&snapshot["mastery"]));
        profile["seasonalAchievements"] = json!(achievements.map(|rows| {
            rows.into_iter()
                .map(|(id, at)| json!({"id":id,"unlockedAt":at}))
                .collect::<Vec<_>>()
        }));
    }
    Ok(Some(profile))
}
pub(crate) fn job(path: &Path, cycle: &str, aid: i64) -> Result<Value> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(read(&db, cycle, aid)?.unwrap_or(Value::Null))
}
pub(crate) fn run() -> i32 {
    let args = env::args_os().skip(2).collect::<Vec<_>>();
    let [path, cycle, aid] = args.as_slice() else {
        eprintln!("usage: tarkov-backend read-seasonal-profile PROGRESSION CYCLE AID");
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
    match job(Path::new(path), &cycle, aid) {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(e) => {
            eprintln!("Seasonal stored profile read failed: {e}");
            1
        }
    }
}
