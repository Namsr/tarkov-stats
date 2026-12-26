pub(crate) mod candidate;
pub(crate) mod full_writer;
pub(crate) mod preview;
pub(crate) use preview::router as preview_router;
mod rank;
mod source;
mod top_cache;
pub use rank::get as rank;

use axum::{
    Json,
    extract::{RawQuery, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    env,
    sync::{Arc, OnceLock, mpsc},
};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
// Same scan boundary as ARENA_PVE_SCAN_CUTOFF_MS in lib/leaderboard/config.ts.
const ARENA_PVE_SCAN_CUTOFF_MS: i64 = 1_796_904_000_000;

fn arena_scope(mode: &str, arp_id: &str, period: &str) -> String {
    let mut scope = if mode == "blastGang" {
        format!("arena:blastGang:{arp_id}")
    } else {
        format!("arena:{mode}")
    };
    if period == "after-pve" {
        scope.push_str(":after-pve");
    }
    scope
}

pub(crate) fn arena_boards(
    arp_id: &str,
) -> impl Iterator<Item = (&'static str, &'static str, String)> + '_ {
    source::arena_source::MODES
        .into_iter()
        .flat_map(move |mode| {
            ["before-pve", "after-pve"]
                .into_iter()
                .map(move |period| (mode, period, arena_scope(mode, arp_id, period)))
        })
}

pub(crate) fn arena_rank_scopes(arp_id: &str) -> impl Iterator<Item = String> + '_ {
    arena_boards(arp_id).map(|(_, _, key)| key)
}

pub(crate) fn configured_arp_season() -> String {
    let value = env::var("LEADERBOARD_ARP_SEASON_ID")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "initial".into());
    crate::config::trim(&value).to_owned()
}

struct Scope {
    scope: String,
    mode: String,
    arena: Option<String>,
    period: Option<&'static str>,
    cycle: Option<String>,
    primary: &'static str,
    minimum: i64,
    cutoff: i64,
    arp_season_id: String,
    confirmed: bool,
}
fn int_env(name: &str, default: i64) -> Result<i64, String> {
    match env::var(name) {
        Err(_) => Ok(default),
        Ok(s) if s.is_empty() => Ok(default),
        Ok(s) => {
            let value = crate::config::trim(&s);
            let n = if value.is_empty() {
                0.0
            } else if let Some((radix, digits)) = [("0x", 16), ("0b", 2), ("0o", 8)]
                .into_iter()
                .find_map(|(prefix, radix)| {
                    value
                        .strip_prefix(prefix)
                        .or_else(|| value.strip_prefix(prefix.to_ascii_uppercase().as_str()))
                        .map(|digits| (radix, digits))
                })
            {
                if digits.is_empty() {
                    return Err(format!("{name} must be a non-negative integer"));
                }
                digits
                    .chars()
                    .try_fold(0.0, |n, digit| {
                        digit
                            .to_digit(radix)
                            .map(|v| n * f64::from(radix) + f64::from(v))
                    })
                    .ok_or_else(|| format!("{name} must be a non-negative integer"))?
            } else {
                value
                    .parse::<f64>()
                    .map_err(|_| format!("{name} must be a non-negative integer"))?
            };
            if !n.is_finite() || n < 0. || n.fract() != 0. || n > MAX_SAFE_INTEGER {
                return Err(format!("{name} must be a non-negative integer"));
            }
            Ok(n as i64)
        }
    }
}
fn parse(
    raw: &str,
    seasonal: &crate::config::Config,
) -> Result<(Scope, String, bool, usize), String> {
    parse_subject(raw, seasonal, false)
        .map(|(scope, sort, ascending, limit, _)| (scope, sort, ascending, limit))
}

type ParsedQuery = (Scope, String, bool, usize, Option<i64>);
fn parse_subject(
    raw: &str,
    seasonal: &crate::config::Config,
    rank: bool,
) -> Result<ParsedQuery, String> {
    let q = crate::config::query(raw);
    let mode = q.get("mode").map(String::as_str).unwrap_or("regular");
    if !["regular", "pve", "arena", "pvp-season"].contains(&mode) {
        return Err("invalid mode".into());
    }
    let arena = if mode == "arena" {
        let a = q
            .get("arenaMode")
            .map(String::as_str)
            .unwrap_or("blastGang");
        if ![
            "teamFight",
            "lastHero",
            "checkpoint",
            "blastGang",
            "shootOutDuo",
        ]
        .contains(&a)
        {
            return Err("arenaMode is required only for Arena".into());
        }
        Some(a.to_string())
    } else {
        None
    };
    let period = match (mode, q.get("arenaPeriod").map(String::as_str)) {
        ("arena", Some("before-pve")) => Some("before-pve"),
        ("arena", None | Some("after-pve")) => Some("after-pve"),
        (_, None) => None,
        _ => return Err("invalid arena period".into()),
    };
    let cutoff = int_env("LEADERBOARD_ACTIVITY_CUTOFF_MS", 1763154000000)?;
    let arena_cutoff = int_env("LEADERBOARD_ARENA_ACTIVITY_CUTOFF_MS", 1763154000000)?;
    let regular = int_env("LEADERBOARD_REGULAR_MINIMUM_RAIDS", 6)?;
    let pve = int_env("LEADERBOARD_PVE_MINIMUM_RAIDS", 6)?;
    let arena_min = int_env("LEADERBOARD_ARENA_MINIMUM_MATCHES", 6)?;
    let last_hero = int_env("LEADERBOARD_LAST_HERO_MINIMUM_MATCHES", arena_min)?;
    let configured_arp = configured_arp_season();
    let arp_id = configured_arp.as_str();
    let confirmed = arp_id == "initial"
        || env::var("LEADERBOARD_ARP_SEASON_CONFIRMED").as_deref() == Ok("true");
    let seasonal_min = if seasonal.leaderboard_cycle().is_some() {
        Some(int_env("LEADERBOARD_SEASONAL_MINIMUM_RAIDS", 6)?)
    } else {
        None
    };
    let requested = q.get("cycle").map(String::as_str);
    if requested.is_some_and(|id| crate::config::canonical_cycle(id).is_none()) {
        return Err("invalid cycle".into());
    }
    let cycle = if mode == "pvp-season" {
        let active = seasonal
            .leaderboard_cycle()
            .ok_or("unsupported leaderboard scope")?;
        let id = requested.unwrap_or(active);
        if id != active && seasonal.archive_end(id, crate::now_ms()).is_none() {
            return Err("cycle does not match the active leaderboard".into());
        }
        Some(id.to_owned())
    } else if requested.is_some() {
        return Err("cycle does not match the active leaderboard".into());
    } else {
        None
    };
    let sort = q.get("sort").map(String::as_str).unwrap_or("primary");
    if !["primary", "score", "kd", "killsPerMatch", "kills", "hours"].contains(&sort) {
        return Err("invalid sort".into());
    }
    let aid = match q.get("aid") {
        Some(_) if !rank => return Err("unsupported leaderboard subject".into()),
        Some(raw) => Some(
            raw.parse::<i64>()
                .ok()
                .filter(|n| {
                    (1..=MAX_SAFE_INTEGER as i64).contains(n)
                        && !raw.starts_with('0')
                        && raw.bytes().all(|n| n.is_ascii_digit())
                })
                .ok_or("invalid aid")?,
        ),
        None => None,
    };
    let dir = q.get("dir").map(String::as_str).unwrap_or("desc");
    if dir != "asc" && dir != "desc" {
        return Err("invalid direction".into());
    }
    let limit = if let Some(s) = q.get("limit") {
        if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid limit".into());
        }
        s.parse::<usize>()
            .ok()
            .filter(|n| *n <= 500)
            .ok_or("invalid limit")?
    } else if aid.is_some() {
        100
    } else {
        500
    };
    if rank && aid.is_none() {
        return Err("aid is required".into());
    }
    let blast = arena.as_deref() == Some("blastGang");
    let (scope, primary, minimum, cutoff, confirmed) = match mode {
        "regular" => ("regular".to_string(), "performance", regular, cutoff, false),
        "pve" => ("pve".to_string(), "performance", pve, cutoff, false),
        "arena" => (
            arena_scope(arena.as_deref().unwrap(), arp_id, period.unwrap()),
            if blast {
                "arp"
            } else if arena.as_deref() == Some("lastHero") {
                "killsPerMatch"
            } else {
                "performance"
            },
            if arena.as_deref() == Some("lastHero") {
                last_hero
            } else {
                arena_min
            },
            arena_cutoff,
            blast && confirmed,
        ),
        _ => (
            format!("seasonal:{}", cycle.as_deref().unwrap()),
            "performance",
            seasonal_min.expect("enabled seasonal scope"),
            cutoff.max(seasonal.cycle_starts_at(cycle.as_deref().unwrap()).unwrap()),
            false,
        ),
    };
    Ok((
        Scope {
            scope,
            mode: mode.into(),
            arena,
            period,
            cycle,
            primary,
            minimum,
            cutoff,
            arp_season_id: arp_id.into(),
            confirmed,
        },
        sort.into(),
        dir == "asc",
        limit,
        aid,
    ))
}
fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let mut r = (status, Json(json!({"code":code,"error":message}))).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
    if status == StatusCode::SERVICE_UNAVAILABLE {
        r.headers_mut()
            .insert(header::RETRY_AFTER, "300".parse().unwrap());
    }
    r
}
fn unavailable(message: &str) -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "leaderboard_unavailable",
        message,
    )
}
fn read(
    config: &Scope,
    sort: &str,
    ascending: bool,
    limit: usize,
) -> Result<Option<Value>, ReadError> {
    let db = open(config).map_err(|_| ReadError::Runtime)?;
    read_after_movement(|| read_db(&db, config, sort, ascending, limit, None)).map_err(|error| {
        eprintln!("leaderboard read failed: {error}");
        ReadError::Read
    })
}

#[derive(Debug)]
enum ReadError {
    Runtime,
    Read,
}
fn leaderboard_path() -> String {
    env::var("LEADERBOARD_SQLITE_PATH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or("/data/leaderboards.db".into())
}
fn players_path() -> String {
    env::var("SQLITE_PATH").unwrap_or_default()
}
fn open(config: &Scope) -> rusqlite::Result<Connection> {
    let path = leaderboard_path();
    let players = players_path();
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    // Next initializes its publication schema before a read. A new empty
    // database therefore reports an unpublished leaderboard, not a read error.
    let tables: i64 = db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('leaderboard_current','leaderboard_generations','leaderboard_members','leaderboard_order','leaderboard_state')", [], |r| r.get(0))?;
    if tables != 5 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    db.execute("ATTACH DATABASE ? AS players_db", [&players])?;
    if config.mode == "pvp-season" {
        let p = env::var("PROGRESSION_SQLITE_PATH")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                env::var("PROGRESSION_DB_PATH")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("/data/progression.db".into());
        db.execute("ATTACH DATABASE ? AS progression_db", [p])?;
    }
    Ok(db)
}
struct Publication {
    generation: i64,
    generated: i64,
    version: i64,
    ranked: i64,
    group: i64,
    params_json: String,
    meta_json: String,
    started: Option<i64>,
    completed: Option<i64>,
    last_error: Option<String>,
}

type DbError = Box<dyn std::error::Error + Send + Sync>;

fn snapshot(db: &Connection, config: &Scope) -> Result<Option<(Publication, Value)>, DbError> {
    let snapshot = db
        .query_row(
            "SELECT c.generation,c.generated_at,g.formula_version,g.ranked_count,g.group_count,
                g.params_json,g.meta_json,s.last_started_at,s.last_completed_at,s.last_error
             FROM leaderboard_current c
             JOIN leaderboard_generations g ON g.scope=c.scope AND g.generation=c.generation
             LEFT JOIN leaderboard_state s ON s.scope=c.scope WHERE c.scope=?",
            [&config.scope],
            |row| {
                Ok(Publication {
                    generation: row.get(0)?,
                    generated: row.get(1)?,
                    version: row.get(2)?,
                    ranked: row.get(3)?,
                    group: row.get(4)?,
                    params_json: row.get(5)?,
                    meta_json: row.get(6)?,
                    started: row.get(7)?,
                    completed: row.get(8)?,
                    last_error: row.get(9)?,
                })
            },
        )
        .optional()?;
    let Some(publication) = snapshot else {
        return Ok(None);
    };
    let saved: Value = serde_json::from_str(&publication.params_json)?;
    if saved.is_null() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing leaderboard parameters",
        )
        .into());
    }
    let arp = (config.arena.as_deref() == Some("blastGang")).then_some(&config.arp_season_id);
    if [
        "mode",
        "arenaMode",
        "cycleId",
        "minimumSample",
        "activityCutoffMs",
        "arpSeasonId",
        "arpSourceConfirmed",
    ]
    .iter()
    .any(|key| saved.get(*key).is_none())
        || saved["mode"] != json!(config.mode)
        || saved["arenaMode"] != json!(config.arena)
        || saved.get("arenaPeriod") != config.period.map(Value::from).as_ref()
        || saved.get("arenaScanCutoffMs")
            != config
                .period
                .map(|_| json!(ARENA_PVE_SCAN_CUTOFF_MS))
                .as_ref()
        || saved["cycleId"] != json!(config.cycle)
        || saved["minimumSample"].as_f64() != Some(config.minimum as f64)
        || saved["activityCutoffMs"].as_f64() != Some(config.cutoff as f64)
        || saved["arpSeasonId"] != json!(arp)
        || saved["arpSourceConfirmed"] != config.confirmed
    {
        return Ok(None);
    }
    Ok(Some((publication, saved)))
}

fn exclusions(config: &Scope) -> &'static str {
    if config.mode == "pvp-season" {
        "SELECT aid FROM players_db.excluded_players
         UNION SELECT aid FROM progression_db.excluded_players
         UNION SELECT aid FROM progression_db.player_profiles
           WHERE mode='seasonal' AND cycle_id=?3 AND confirmed_banned=1"
    } else {
        "SELECT aid FROM players_db.excluded_players WHERE ?3 IS ?3"
    }
}

// Single-account membership does not need to materialize the union of every
// banned account. Keep exclusions() for the deduplicated aggregate queries.
fn excluded_predicate(config: &Scope, aid: &str) -> String {
    if config.mode == "pvp-season" {
        format!(
            "(EXISTS (SELECT 1 FROM players_db.excluded_players WHERE aid={aid})
            OR EXISTS (SELECT 1 FROM progression_db.excluded_players WHERE aid={aid})
            OR EXISTS (SELECT 1 FROM progression_db.player_profiles
                WHERE mode='seasonal' AND cycle_id=?3 AND confirmed_banned=1 AND aid={aid}))"
        )
    } else {
        format!("EXISTS (SELECT 1 FROM players_db.excluded_players WHERE aid={aid} AND ?3 IS ?3)")
    }
}

fn live_counts(
    db: &Connection,
    config: &Scope,
    generation: i64,
    exclusions: &str,
) -> rusqlite::Result<(i64, i64)> {
    let banned_sql = format!(
        "SELECT COALESCE(SUM(m.status='ranked'),0), COALESCE(SUM(m.status='insufficient_sample'),0)
         FROM ({exclusions}) x
         CROSS JOIN leaderboard_members m ON m.scope=?1 AND m.generation=?2 AND m.aid=x.aid"
    );
    let (removed_ranked, removed_group): (i64, i64) = db.query_row(
        &banned_sql,
        params![config.scope, generation, config.cycle],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((removed_ranked, removed_group))
}

struct Counts {
    ranked: i64,
    group: i64,
}

fn prepare_metadata(
    db: &Connection,
    config: &Scope,
    publication: &Publication,
    sort: &str,
    counts: Counts,
    now: i64,
) -> Result<Value, DbError> {
    let Publication {
        generation,
        generated,
        version,
        started,
        completed,
        last_error,
        ..
    } = publication;
    let Counts { ranked, group } = counts;
    let mut meta: Value = serde_json::from_str(&publication.meta_json)?;
    if let Some(tabs) = meta.get_mut("arenaTabs").and_then(Value::as_array_mut) {
        for tab in tabs {
            if let Some(mode) = tab.get("mode").and_then(Value::as_str)
                && [
                    "blastGang",
                    "teamFight",
                    "lastHero",
                    "checkpoint",
                    "shootOutDuo",
                ]
                .contains(&mode)
            {
                let scope = arena_scope(
                    mode,
                    &config.arp_season_id,
                    config.period.unwrap_or("after-pve"),
                );
                let n: i64 = db.query_row(
                    "SELECT COUNT(*) FROM players_db.excluded_players x
                     CROSS JOIN leaderboard_current c
                     CROSS JOIN leaderboard_members m
                       ON m.scope=c.scope AND m.generation=c.generation AND m.aid=x.aid
                     WHERE c.scope=? AND json_extract(m.stats_json,'$.raidsOrMatches') IS NOT NULL",
                    [&scope],
                    |r| r.get(0),
                )?;
                if let Some(old) = tab.get("knownMatchProfiles").and_then(Value::as_f64) {
                    tab["knownMatchProfiles"] = json!((old - n as f64).max(0.0));
                }
            }
        }
    }
    let status = if last_error.is_some() {
        "error"
    } else if started.is_some_and(|n| n > completed.unwrap_or(0)) {
        "publishing"
    } else if now.saturating_sub(*generated) > 26 * 60 * 60_000 {
        "stale"
    } else {
        "ready"
    };
    let mut response = json!({
        "generation": generation,
        "generatedAt": generated,
        "formulaVersion": version,
        "publicationStatus": status,
        "mode": config.mode,
        "arenaMode": config.arena,
        "cycleId": config.cycle,
        "sort": sort,
        "primaryMetric": config.primary,
        "rankedCount": ranked,
        "groupCount": group,
        "arenaTabs": meta.get("arenaTabs").filter(|tabs| tabs.is_array()),
    });
    if let Some(period) = config.period {
        response["arenaPeriod"] = json!(period);
    }
    Ok(response)
}

fn still_published(
    db: &Connection,
    config: &Scope,
    generation: i64,
    generated: i64,
) -> rusqlite::Result<bool> {
    let current: Option<(i64, i64)> = db
        .query_row(
            "SELECT generation,generated_at FROM leaderboard_current WHERE scope=?",
            [&config.scope],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(current == Some((generation, generated)))
}

fn normalize_stats(stats: &str) -> serde_json::Result<Value> {
    let mut stats: Value = serde_json::from_str(stats)?;
    if !stats.is_object() {
        stats = json!({});
    }
    let prestige = stats
        .get("prestige")
        .and_then(Value::as_f64)
        .filter(|value| (0.0..=MAX_SAFE_INTEGER).contains(value) && value.fract() == 0.0)
        .map(|value| value as i64);
    stats["prestige"] = json!(prestige);
    Ok(stats)
}

enum PageRead {
    Ready(Value),
    NotPublished,
    Moved,
}

fn read_after_movement(
    mut read: impl FnMut() -> Result<PageRead, DbError>,
) -> Result<Option<Value>, DbError> {
    for _ in 0..2 {
        match read()? {
            PageRead::Ready(value) => return Ok(Some(value)),
            PageRead::NotPublished => return Ok(None),
            PageRead::Moved => {} // One fresh transaction, never return the displaced snapshot.
        }
    }
    Ok(None)
}

fn read_db(
    db: &Connection,
    config: &Scope,
    sort: &str,
    ascending: bool,
    limit: usize,
    mut cache: Option<&mut top_cache::Cache>,
) -> Result<PageRead, DbError> {
    // data_version is compared only on the same connection. Observe before
    // opening the snapshot and after closing it to avoid mismatched hits.
    let version = cache.as_ref().and_then(|_| top_cache::data_version(db));
    // Read the list, counts and ban ordinals from one SQLite snapshot. The
    // post-commit fence rejects this snapshot if another publication won.
    let tx = db.unchecked_transaction()?;
    let now = crate::now_ms();
    let Some((publication, _)) = snapshot(&tx, config)? else {
        return Ok(PageRead::NotPublished);
    };
    let (generation, generated) = (publication.generation, publication.generated);
    let exclusions = exclusions(config);
    let (removed_ranked, removed_group) = live_counts(&tx, config, generation, exclusions)?;
    let ranked = (publication.ranked - removed_ranked).max(0);
    let group = (publication.group - removed_group).max(0);
    let meta = prepare_metadata(
        &tx,
        config,
        &publication,
        sort,
        Counts { ranked, group },
        now,
    )?;
    let bans_sql = format!(
        "SELECT o.ordinal FROM ({exclusions}) x
         CROSS JOIN leaderboard_order o ON o.scope=?1 AND o.generation=?2 AND o.sort=?4 AND o.aid=x.aid
         ORDER BY o.ordinal"
    );
    let bans = |name: &str| -> rusqlite::Result<Vec<i64>> {
        tx.prepare(&bans_sql)?
            .query_map(params![config.scope, generation, config.cycle, name], |r| {
                r.get(0)
            })?
            .collect()
    };
    let selected_bans = bans(sort)?;
    let other_bans = (sort != "primary").then(|| bans("primary")).transpose()?;
    let primary_bans = other_bans.as_deref().unwrap_or(&selected_bans);
    let cache_key = version
        .and_then(|version| top_cache::Key::new(version, &publication, ranked, &selected_bans));
    if let (Some(key), Some(cache)) = (cache_key.as_ref(), cache.as_deref_mut())
        && let Some(top) = cache.get(&config.mode, key)
    {
        tx.commit()?;
        if !still_published(db, config, generation, generated)? || !key.current(db) {
            return Ok(PageRead::Moved);
        }
        return Ok(PageRead::Ready(page_value(meta, top)));
    }
    let (primary_ordinal, primary_join) = if sort == "primary" {
        ("o.ordinal", "")
    } else {
        (
            "p.ordinal",
            "LEFT JOIN leaderboard_order p ON p.scope=o.scope AND p.generation=o.generation
               AND p.aid=o.aid AND p.sort='primary'",
        )
    };
    let sql = format!(
        "SELECT o.aid,m.nickname,o.ordinal,{primary_ordinal},m.status,m.score,m.stats_json
         FROM leaderboard_order o
         JOIN leaderboard_members m ON m.scope=o.scope AND m.generation=o.generation AND m.aid=o.aid
         {primary_join}
         WHERE o.scope=?1 AND o.generation=?2 AND o.sort=?4
           AND NOT EXISTS (SELECT 1 FROM ({exclusions}) x WHERE x.aid=o.aid)
         ORDER BY o.ordinal {} LIMIT ?5",
        if ascending { "DESC" } else { "ASC" }
    );
    let mut statement = tx.prepare(&sql)?;
    let rows = statement
        .query_map(
            params![config.scope, generation, config.cycle, sort, limit as i64],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<f64>>(5)?,
                    r.get::<_, String>(6)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    tx.commit()?;
    let mut top = Vec::with_capacity(rows.len());
    for (aid, nickname, ordinal, primary, status, score, stats) in rows {
        let stats = normalize_stats(&stats)?;
        let mut entry = json!({
            "aid": aid,
            "nickname": nickname,
            "position": ordinal - selected_bans.partition_point(|n| *n <= ordinal) as i64,
            "primaryRank": primary.map(|n| n - primary_bans.partition_point(|b| *b <= n) as i64),
            "groupStart": (status == "insufficient_sample").then_some(ranked + 1),
            "status": status,
            "score": score,
            "selected": false,
        });
        entry["stats"] = stats;
        top.push(entry);
    }
    if !still_published(db, config, generation, generated)? {
        return Ok(PageRead::Moved);
    }
    if let (Some(key), Some(cache)) = (cache_key, cache)
        && key.current(db)
    {
        cache.put(&config.mode, key, &top);
    }
    Ok(PageRead::Ready(page_value(meta, top)))
}

fn page_value(meta: Value, top: Vec<Value>) -> Value {
    // Move the materialized rows instead of serializing each JSON value into another tree.
    let mut page = json!({"around": null, "subject": null});
    page["meta"] = meta;
    page["top"] = Value::Array(top);
    page
}
pub async fn get(State(app): State<Arc<crate::http::App>>, RawQuery(raw): RawQuery) -> Response {
    let query = raw.as_deref().unwrap_or("");
    if url::form_urlencoded::parse(query.as_bytes()).any(|(key, _)| key == "aid") {
        return rank::get_page(&app, query).await;
    }
    let (scope, sort, ascending, limit) = match parse(raw.as_deref().unwrap_or(""), &app.config) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_leaderboard_request", &e),
    };
    if env::var("LEADERBOARD_ENABLED").as_deref() == Ok("false")
        || env::var("SQLITE_PATH").map_or(true, |s| s.is_empty())
    {
        return unavailable("Leaderboard has not been published");
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let work = Work {
        scope,
        sort,
        ascending,
        limit,
        reply: tx,
    };
    if worker().try_send(work).is_err() {
        return unavailable("Leaderboard is temporarily unavailable");
    }
    match rx.await {
        Ok(Ok(Some(value))) => {
            let mut r = Json(value).into_response();
            r.headers_mut()
                .insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
            r
        }
        Ok(Ok(None)) | Ok(Err(ReadError::Runtime)) => {
            unavailable("Leaderboard has not been published")
        }
        _ => unavailable("Leaderboard is temporarily unavailable"),
    }
}

struct Work {
    scope: Scope,
    sort: String,
    ascending: bool,
    limit: usize,
    reply: tokio::sync::oneshot::Sender<Result<Option<Value>, ReadError>>,
}
fn worker() -> &'static mpsc::SyncSender<Work> {
    static WORKER: OnceLock<mpsc::SyncSender<Work>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Work>(32);
        std::thread::spawn(move || {
            let mut default_pages = top_cache::DefaultPages::default();
            while let Ok(work) = rx.recv() {
                if !work.reply.is_closed() {
                    let result =
                        if top_cache::eligible(&work.scope, &work.sort, work.ascending, work.limit)
                        {
                            default_pages.read(&work.scope)
                        } else {
                            read(&work.scope, &work.sort, work.ascending, work.limit)
                        };
                    let _ = work.reply.send(result);
                }
            }
        });
        tx
    })
}

pub(crate) mod arena_candidates;
pub(crate) mod arena_publish;
pub(crate) mod profile_journal;
pub(crate) mod seasonal_source;
pub(crate) mod standard_publish;
pub(crate) use standard_publish::same_file as publication_same_file;
pub(crate) mod standard_source;

#[cfg(test)]
mod public_page_read_movement_tests {
    use super::{PageRead, read_after_movement};
    use serde_json::json;

    #[test]
    fn archived_leaderboard_selects_its_own_scope_and_cutoff() {
        let mut cfg = crate::config::Config::from_map(
            &[
                ("SEASONAL_ENABLED", "true"),
                ("SEASONAL_CYCLE_ID", "s2"),
                ("SEASONAL_STARTS_AT", "2026-07-01"),
                ("SEASONAL_UPSTREAM_CONTRACT", "game_mode"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        );
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE season_cycles(mode,cycle_id,starts_at,ends_at,enabled);
            INSERT INTO season_cycles VALUES('seasonal','s1',1769904000000,NULL,1),('seasonal','draft',10,NULL,0);").unwrap();
        cfg.load_test_archives(&db);
        let (archive, _, _, _) = super::parse("mode=pvp-season&cycle=s1", &cfg).unwrap();
        assert_eq!(archive.scope, "seasonal:s1");
        assert_eq!(archive.cycle.as_deref(), Some("s1"));
        assert_eq!(archive.cutoff, 1769904000000);
        assert_eq!(
            super::parse("mode=pvp-season", &cfg).unwrap().0.scope,
            "seasonal:s2"
        );
        assert!(super::parse("mode=pvp-season&cycle=draft", &cfg).is_err());
        assert!(super::parse("mode=regular&cycle=s1", &cfg).is_err());
    }

    #[test]
    fn keyed_exclusions_match_the_deduplicated_union() {
        use super::{Scope, excluded_predicate, exclusions};
        use rusqlite::{Connection, params};
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("ATTACH ':memory:' AS players_db; ATTACH ':memory:' AS progression_db;
            CREATE TABLE players_db.excluded_players(aid INTEGER PRIMARY KEY);
            CREATE TABLE progression_db.excluded_players(aid INTEGER PRIMARY KEY);
            CREATE TABLE progression_db.player_profiles(mode TEXT,cycle_id TEXT,aid INTEGER,confirmed_banned INTEGER,PRIMARY KEY(mode,cycle_id,aid));
            INSERT INTO players_db.excluded_players VALUES(1),(2);
            INSERT INTO progression_db.excluded_players VALUES(2),(3);
            INSERT INTO progression_db.player_profiles VALUES('seasonal','current',3,1),('seasonal','current',4,1),('seasonal','retired',5,1),('regular','current',6,1),('seasonal','current',7,0);").unwrap();
        for (mode, cycle) in [
            ("regular", None),
            ("pvp-season", Some("current".to_owned())),
        ] {
            let scope = Scope {
                scope: mode.into(),
                mode: mode.into(),
                arena: None,
                period: None,
                cycle,
                primary: "performance",
                minimum: 6,
                cutoff: 100,
                arp_season_id: "initial".into(),
                confirmed: false,
            };
            let union = exclusions(&scope);
            let keyed = excluded_predicate(&scope, "?4");
            for aid in 1..=8 {
                let values = params![scope.scope, 1, scope.cycle, aid];
                let expected: bool = db
                    .query_row(
                        &format!("SELECT EXISTS (SELECT 1 FROM ({union}) x WHERE x.aid=?4)"),
                        values,
                        |r| r.get(0),
                    )
                    .unwrap();
                let actual: bool = db
                    .query_row(
                        &format!("SELECT {keyed}"),
                        params![scope.scope, 1, scope.cycle, aid],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(actual, expected, "{mode} AID {aid}");
            }
        }
    }
    #[test]
    fn one_movement_rereads_latest_generation() {
        let mut attempts = [PageRead::Moved, PageRead::Ready(json!({"generation":2}))].into_iter();
        let value = read_after_movement(|| Ok(attempts.next().expect("at most two reads")));
        assert_eq!(value.unwrap(), Some(json!({"generation":2})));
        assert!(attempts.next().is_none());
    }

    #[test]
    fn ongoing_movement_is_bounded_and_stays_unavailable() {
        let mut attempts = 0;
        assert!(
            read_after_movement(|| {
                attempts += 1;
                Ok(PageRead::Moved)
            })
            .unwrap()
            .is_none()
        );
        assert_eq!(attempts, 2);
    }

    #[test]
    fn missing_publication_or_database_error_is_not_retried() {
        let mut attempts = 0;
        assert!(
            read_after_movement(|| {
                attempts += 1;
                Ok(PageRead::NotPublished)
            })
            .unwrap()
            .is_none()
        );
        assert_eq!(attempts, 1);
        attempts = 0;
        assert!(
            read_after_movement(|| {
                attempts += 1;
                Err("database read failed".into())
            })
            .is_err()
        );
        assert_eq!(attempts, 1);
    }
}
