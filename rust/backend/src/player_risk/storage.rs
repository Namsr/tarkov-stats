//! Poll already published verdicts only. No moderation migrations, attached
//! writable stores, recomputation or reply cache. Reopen to observe DB swaps.
use crate::{arena, progression_timeline::stats_json};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{
    env,
    path::Path,
    time::{Duration, Instant},
};

const TTL: i64 = 5 * 60 * 60 * 1000;
const FACTORS: &[&str] = &[
    "key",
    "points",
    "available",
    "value",
    "cohortMean",
    "cohortN",
    "p90",
    "p99",
    "ratio",
    "hoursMultiplier",
    "evidencePoints",
    "group",
    "reason",
    "achievementId",
    "ownerHoursP20",
    "cohortPercent",
];
const COUNTERS: &[&str] = &[
    "experience",
    "hoursPlayed",
    "totalRaids",
    "pmcRaids",
    "scavRaids",
    "survivedRaids",
    "deaths",
    "pmcDeaths",
    "totalKills",
    "killedPmc",
    "runThrough",
    "achievementsCount",
    "pmcSurvived",
    "pmcKills",
];

pub type Verdict = Result<Value, &'static str>;

fn open(path: &str) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(db)
}
fn path(name: &str, default: &str) -> String {
    env::var(name)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.into())
}

fn check_snapshot(aid: i64, updated: i64, parser: i64) -> rusqlite::Result<Option<&'static str>> {
    let db = open(&path(
        "PROGRESSION_SQLITE_PATH",
        &path("PROGRESSION_DB_PATH", "/data/progression.db"),
    ))?;
    let mut statement = db.prepare(
        "SELECT stats_json,achievements
        FROM progression_snapshots INDEXED BY idx_progression_snapshots_identity_time
        WHERE mode='regular' AND cycle_id='persistent' AND aid=? ORDER BY profile_updated_at DESC LIMIT 17")?;
    let mut rows = statement.query([aid])?;
    // Follow latestSnapshot's corrupt-row recovery, but fail closed rather than
    // scan unbounded broken history or let an oversized row bypass freshness.
    for index in 0..=16 {
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let (Ok(raw), Ok(achievements)) = (row.get_ref(0)?.as_str(), row.get_ref(1)?.as_str())
        else {
            continue;
        };
        if index == 16 || raw.len() > 12 * 1024 * 1024 || achievements.len() > 1024 * 1024 {
            return Ok(Some("snapshot_read_error"));
        }
        let Some(stats) = stats_json::decode(raw) else {
            continue;
        };
        if serde_json::from_str::<Vec<String>>(achievements).is_err()
            || COUNTERS.iter().any(|key| {
                stats.get(*key).is_some_and(|v| {
                    !v.is_null() && !v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)
                })
            })
        {
            continue;
        }
        let num = |key: &str| {
            stats
                .get(key)
                .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(arena::number)))
                .unwrap_or_default()
        };
        return Ok(if num("profileUpdatedAt") > updated as f64 {
            Some("profile_stale")
        } else if num("pvpStatsParserVersion") > parser as f64 {
            Some("parser_stale")
        } else {
            None
        });
    }
    Ok(Some("snapshot_read_error"))
}

pub fn read(aid: i64, mode: &str, cycle: &str, profile_ms: &mut u64) -> Verdict {
    read_with_fence(aid, mode, cycle, profile_ms, None, None).map(|result| result.0)
}
pub(crate) fn read_regular_profile(aid: i64, updated: i64, parser: i64) -> Verdict {
    read_with_fence(
        aid,
        "regular",
        "persistent",
        &mut 0,
        Some((updated, parser)),
        None,
    )
    .map(|result| result.0)
}
pub(crate) fn read_pve_profile(
    aid: i64,
    updated: i64,
    allow_stale: bool,
) -> Result<(Value, bool), &'static str> {
    read_with_fence(
        aid,
        "pve",
        "persistent",
        &mut 0,
        None,
        Some((updated, allow_stale)),
    )
}
pub(crate) fn read_seasonal_profile(
    aid: i64,
    cycle: &str,
    updated: i64,
    allow_stale: bool,
) -> Result<(Value, bool), &'static str> {
    read_with_fence(
        aid,
        "seasonal",
        cycle,
        &mut 0,
        None,
        Some((updated, allow_stale)),
    )
}
fn read_with_fence(
    aid: i64,
    mode: &str,
    cycle: &str,
    profile_ms: &mut u64,
    regular_fence: Option<(i64, i64)>,
    display: Option<(i64, bool)>,
) -> Result<(Value, bool), &'static str> {
    if mode == "arena" {
        return arena_risk(aid)
            .map(|result| (result, true))
            .ok_or("missing");
    }
    let path = path("ADMIN_ANALYTICS_SQLITE_PATH", "/data/admin-analytics.db");
    if Path::new(&path)
        .metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Err("missing");
    }
    let db = open(&path).map_err(|_| "read_error")?;
    let mut statement = db
        .prepare("SELECT * FROM risk_evaluations WHERE aid=? AND mode=? AND cycle_id=?")
        .map_err(|_| "read_error")?;
    let mut rows = statement
        .query(params![aid, mode, cycle])
        .map_err(|_| "read_error")?;
    let row = rows.next().map_err(|_| "read_error")?.ok_or("missing")?;
    let raw = row
        .get_ref("factors_json")
        .ok()
        .and_then(|v| v.as_str().ok())
        .filter(|s| s.len() <= 1024 * 1024)
        .ok_or("read_error")?;
    let mut factors: Vec<Value> = serde_json::from_str(raw).map_err(|_| "read_error")?;
    for factor in &mut factors {
        factor
            .as_object_mut()
            .ok_or("read_error")?
            .retain(|key, value| {
                FACTORS.contains(&key.as_str()) && !value.is_object() && !value.is_array()
            });
    }
    let integer = |name: &str| row.get::<_, i64>(name).map_err(|_| "read_error");
    let optional = |name: &str| row.get::<_, Option<i64>>(name).ok().flatten();
    let version = if mode == "regular" { 4 } else { 2 };
    let current_version = integer("score_version")? == version;
    if !current_version && !display.is_some_and(|(_, allow)| allow) {
        return Err("version_stale");
    }
    let evaluated = integer("evaluated_at")?;
    let updated = integer("profile_updated_at")?;
    let availability = row
        .get::<_, String>("availability")
        .ok()
        .filter(|s| matches!(s.as_str(), "available" | "partial" | "unavailable"));
    let available = availability.as_deref() != Some("unavailable");
    let mut risk = json!({
        "score":available.then_some(integer("score")?),"tier":available.then_some(row.get::<_,String>("tier").map_err(|_|"read_error")?),
        "confidence":row.get::<_,Option<f64>>("confidence").ok().flatten(),"sampleN":optional("sample_n"),
        "freshnessAt":optional("freshness_at").unwrap_or(evaluated),"profileUpdatedAt":updated,
        "available":available,"factors":factors,"mode":mode,"cycleId":cycle
    });
    if let Some(value) = availability {
        risk["availability"] = json!(value);
    }
    if mode == "regular" {
        if crate::now_ms().saturating_sub(evaluated) >= TTL {
            return Err("expired");
        }
        let parser = optional("profile_parser_version").unwrap_or_default();
        if let Some((updated_at, parser_version)) = regular_fence {
            if updated < updated_at {
                return Err("profile_stale");
            }
            if parser < parser_version {
                return Err("parser_stale");
            }
        }
        drop(rows);
        drop(statement);
        drop(db);
        let started = Instant::now();
        let status = check_snapshot(aid, updated, parser);
        *profile_ms = started.elapsed().as_millis() as u64;
        if let Some(status) = status.map_err(|_| "snapshot_read_error")? {
            return Err(status);
        }
    }
    let fresh = display.is_none_or(|(profile, _)| {
        current_version && updated >= profile && crate::now_ms().saturating_sub(evaluated) < TTL
    });
    Ok((risk, fresh))
}

fn arena_risk(aid: i64) -> Option<Value> {
    let db = open(&path("SQLITE_PATH", "/data/players.db")).ok()?;
    // A single SQLite snapshot covers completeness, exclusion and the verdict.
    let (version, raw): (i64, String) = db.query_row(
        "SELECT COALESCE(s.upstream_version,0),r.risk_json
        FROM arena_mode_stats s
        JOIN arena_risk_evaluations r ON r.aid=s.aid WHERE s.aid=? AND s.arena_mode='overall'
        AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=s.aid)
        AND (SELECT COUNT(DISTINCT m.arena_mode) FROM arena_mode_stats m WHERE m.aid=s.aid AND m.arena_mode IN (?,?,?,?,?))=5
        AND length(CAST(r.risk_json AS BLOB))<=1048576",
        params![aid,arena::MODES[0],arena::MODES[1],arena::MODES[2],arena::MODES[3],arena::MODES[4]],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).ok()?;
    let mut risk: Value = serde_json::from_str(&raw).ok()?;
    let upstream = risk["version"]["upstream"]
        .as_i64()
        .or_else(|| risk["freshness"]["profileUpdatedAt"].as_i64())?;
    if risk["aid"].as_i64() != Some(aid)
        || risk["version"]["parser"].as_u64() != Some(arena::PARSER_VERSION)
        || risk["version"]["calculation"].as_u64() != Some(4)
        || upstream < version
        || crate::now_ms().saturating_sub(risk["freshness"]["evaluatedAt"].as_i64()?) >= TTL
    {
        return None;
    }
    // Arena uses its own public schema rather than moderation factors.
    if !(risk["score"].is_number() || risk["score"].is_null())
        || !(risk["tier"].is_string() || risk["tier"].is_null())
    {
        return None;
    }
    risk.as_object_mut()?.retain(|k, _| {
        matches!(
            k.as_str(),
            "aid" | "score" | "tier" | "overall" | "modes" | "freshness" | "version"
        )
    });
    keep_scalars(
        &mut risk["freshness"],
        &["profileUpdatedAt", "fetchedAt", "evaluatedAt"],
    )?;
    keep_scalars(&mut risk["version"], &["calculation", "parser", "upstream"])?;
    project_scope(&mut risk["overall"])?;
    for scope in risk["modes"].as_array_mut()? {
        project_scope(scope)?;
    }
    Some(risk)
}

fn keep_scalars(object: &mut Value, fields: &[&str]) -> Option<()> {
    object
        .as_object_mut()?
        .retain(|k, v| fields.contains(&k.as_str()) && !v.is_object() && !v.is_array());
    Some(())
}
fn project_scope(scope: &mut Value) -> Option<()> {
    scope.as_object_mut()?.retain(|k, v| {
        matches!(k.as_str(), "metrics" | "reasons")
            || (matches!(k.as_str(), "mode" | "score" | "peerCount" | "percent")
                && !v.is_object()
                && !v.is_array())
    });
    scope["reasons"].as_array_mut()?.retain(Value::is_string);
    let metrics = scope["metrics"].as_object_mut()?;
    metrics.retain(|name, _| {
        matches!(
            name.as_str(),
            "kd_ratio" | "win_rate" | "kills_per_match" | "damage_per_match"
        )
    });
    for row in metrics.values_mut() {
        keep_scalars(
            row,
            &[
                "value",
                "count",
                "mean",
                "std",
                "z",
                "points",
                "available",
                "reason",
            ],
        )?;
    }
    Some(())
}
