//! Read-only capture of the exact SQL inputs used by the TypeScript timeline.
//! No schema creation or writes occur here; callers decide how unavailable data
//! and initialization are handled before this layer can be routed.
use super::TimelineRequest;
use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde_json::{Map, Value};

pub type Row = Map<String, Value>;
#[derive(Debug)]
pub struct Source {
    pub profile: Row,
    pub snapshots: Vec<Row>,
    pub intervals: Vec<Row>,
    pub detail_intervals: Vec<Row>,
    pub history: Row,
    pub counts: Row,
    pub population: Option<Row>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Revisions {
    pub personal: i64,
    pub population: i64,
}

pub(super) const DETAIL_INTERVAL_SQL: &str = r#"SELECT i.aid, i.local_date, i.ended_at, i.elapsed_days, i.status,
    i.experience, i.pmc_raids, i.scav_raids, i.pmc_survived, i.pmc_deaths,
    i.pmc_kills, i.killed_pmc,
    CASE
      WHEN json_type(to_s.stats_json, '$.pmcKilledPmc') IN ('integer','real')
        AND json_type(from_s.stats_json, '$.pmcKilledPmc') IN ('integer','real')
        AND json_extract(to_s.stats_json, '$.pmcKilledPmc') >= 0
        AND json_extract(from_s.stats_json, '$.pmcKilledPmc') >= 0
        AND COALESCE(json_extract(to_s.stats_json, '$.pvpStatsKnown'), 1) != 0
        AND COALESCE(json_extract(from_s.stats_json, '$.pvpStatsKnown'), 1) != 0
        AND COALESCE(json_extract(to_s.stats_json, '$.pvpStatsVersion'), 1) = 1
        AND COALESCE(json_extract(from_s.stats_json, '$.pvpStatsVersion'), 1) = 1
        THEN json_extract(to_s.stats_json, '$.pmcKilledPmc') - json_extract(from_s.stats_json, '$.pmcKilledPmc')
      WHEN json_type(to_s.stats_json, '$.pmcKdRatio') IN ('integer','real')
        AND json_type(from_s.stats_json, '$.pmcKdRatio') IN ('integer','real')
        AND json_extract(to_s.stats_json, '$.pmcKdRatio') >= 0
        AND json_extract(from_s.stats_json, '$.pmcKdRatio') >= 0
        AND COALESCE(json_extract(to_s.stats_json, '$.pvpStatsKnown'), 1) != 0
        AND COALESCE(json_extract(from_s.stats_json, '$.pvpStatsKnown'), 1) != 0
        AND COALESCE(json_extract(to_s.stats_json, '$.pvpStatsVersion'), 1) = 1
        AND COALESCE(json_extract(from_s.stats_json, '$.pvpStatsVersion'), 1) = 1
        THEN json_extract(to_s.stats_json, '$.pmcKdRatio') * to_s.pmc_deaths
          - json_extract(from_s.stats_json, '$.pmcKdRatio') * from_s.pmc_deaths
      ELSE NULL
    END AS pmc_killed_pmc
  FROM progression_intervals i
  JOIN progression_snapshots to_s ON to_s.id = i.to_snapshot_id
  JOIN progression_snapshots from_s ON from_s.id = i.from_snapshot_id
  JOIN player_profiles p ON p.mode = i.mode AND p.cycle_id = i.cycle_id AND p.aid = i.aid
  WHERE i.mode = ? AND i.cycle_id = ? AND i.aid = ? AND i.status = 'valid'
  ORDER BY i.local_date, i.aid, i.ended_at"#;

const STATIC_PROFILE_SQL: &str = r#"SELECT p.nickname, p.experience, p.pmc_raids, p.scav_raids,
  p.pmc_survived, p.pmc_deaths, p.pmc_kills, p.killed_pmc,
  json_extract(s.stats_json, '$.pmcKilledPmc') AS pmc_killed_pmc,
  json_extract(s.stats_json, '$.pmcKdRatio') AS pmc_kd_ratio,
  json_extract(s.stats_json, '$.pvpStatsKnown') AS pvp_stats_known,
  p.lifetime_pvp_hours,
  COALESCE(s.prestige, 0) AS prestige,
  COALESCE(s.longest_win_streak, 0) AS longest_win_streak,
  COALESCE(s.achievements, '[]') AS achievements
  FROM player_profiles p LEFT JOIN progression_snapshots s ON s.id = (
    SELECT latest.id FROM progression_snapshots latest
    WHERE latest.mode = p.mode AND latest.cycle_id = p.cycle_id AND latest.aid = p.aid
    ORDER BY latest.profile_updated_at DESC, latest.id DESC LIMIT 1
  ) WHERE p.mode = ? AND p.cycle_id = ? AND p.aid = ?"#;

pub(super) const TIMELINE_SNAPSHOT_SQL: &str = r#"SELECT s.aid, s.id AS point_id, s.local_date,
    s.profile_updated_at AS observed_at, s.experience, s.pmc_raids, s.level,
    s.pmc_survived, s.pmc_deaths, s.pmc_kills, s.killed_pmc, s.stats_json, s.series_id,
    COALESCE(p.lifetime_pvp_hours, s.hours) AS lifetime_hours
  FROM progression_snapshots s
  JOIN player_profiles p ON p.mode = s.mode AND p.cycle_id = s.cycle_id AND p.aid = s.aid
  WHERE s.mode = ? AND s.cycle_id = ? AND s.aid = ? AND s.pmc_raids > 0
  ORDER BY s.aid, s.profile_updated_at, s.id"#;

pub(super) const TIMELINE_INTERVAL_SQL: &str = r#"SELECT i.aid, i.id AS point_id, i.local_date,
    i.ended_at AS observed_at, i.elapsed_days, i.status,
    i.experience AS delta_experience, i.pmc_raids AS delta_pmc_raids,
    i.scav_raids AS delta_scav_raids, i.pmc_survived AS delta_pmc_survived,
    i.pmc_deaths AS delta_pmc_deaths, i.pmc_kills AS delta_pmc_kills,
    i.killed_pmc AS delta_killed_pmc,
    CASE
      WHEN json_type(to_s.stats_json, '$.pmcKilledPmc') IN ('integer','real')
        AND json_type(from_s.stats_json, '$.pmcKilledPmc') IN ('integer','real')
        AND json_extract(to_s.stats_json, '$.pmcKilledPmc') >= 0
        AND json_extract(from_s.stats_json, '$.pmcKilledPmc') >= 0
        AND COALESCE(json_extract(to_s.stats_json, '$.pvpStatsKnown'), 1) != 0
        AND COALESCE(json_extract(from_s.stats_json, '$.pvpStatsKnown'), 1) != 0
        AND COALESCE(json_extract(to_s.stats_json, '$.pvpStatsVersion'), 1) = 1
        AND COALESCE(json_extract(from_s.stats_json, '$.pvpStatsVersion'), 1) = 1
        THEN json_extract(to_s.stats_json, '$.pmcKilledPmc') - json_extract(from_s.stats_json, '$.pmcKilledPmc')
      WHEN json_type(to_s.stats_json, '$.pmcKdRatio') IN ('integer','real')
        AND json_type(from_s.stats_json, '$.pmcKdRatio') IN ('integer','real')
        AND json_extract(to_s.stats_json, '$.pmcKdRatio') >= 0
        AND json_extract(from_s.stats_json, '$.pmcKdRatio') >= 0
        AND COALESCE(json_extract(to_s.stats_json, '$.pvpStatsKnown'), 1) != 0
        AND COALESCE(json_extract(from_s.stats_json, '$.pvpStatsKnown'), 1) != 0
        AND COALESCE(json_extract(to_s.stats_json, '$.pvpStatsVersion'), 1) = 1
        AND COALESCE(json_extract(from_s.stats_json, '$.pvpStatsVersion'), 1) = 1
        THEN json_extract(to_s.stats_json, '$.pmcKdRatio') * to_s.pmc_deaths
          - json_extract(from_s.stats_json, '$.pmcKdRatio') * from_s.pmc_deaths
      ELSE NULL
    END AS delta_pmc_killed_pmc,
    to_s.pmc_raids, to_s.level, to_s.series_id,
    from_s.profile_updated_at AS period_start_at,
    COALESCE(p.lifetime_pvp_hours, to_s.hours) AS lifetime_hours
  FROM progression_intervals i
  JOIN progression_snapshots to_s ON to_s.id = i.to_snapshot_id
  JOIN progression_snapshots from_s ON from_s.id = i.from_snapshot_id
  JOIN player_profiles p ON p.mode = i.mode AND p.cycle_id = i.cycle_id AND p.aid = i.aid
  WHERE i.mode = ? AND i.cycle_id = ? AND i.aid = ? AND i.status = 'valid' AND i.pmc_raids > 0
  ORDER BY i.aid, i.ended_at, i.id"#;

fn cell(value: ValueRef<'_>, index: usize) -> rusqlite::Result<Value> {
    Ok(match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) if (-9_007_199_254_740_991..=9_007_199_254_740_991).contains(&n) => {
            Value::from(n)
        }
        ValueRef::Integer(n) => return Err(rusqlite::Error::IntegralValueOutOfRange(index, n)),
        ValueRef::Real(n) => Value::from(n),
        ValueRef::Text(s) => Value::String(String::from_utf8_lossy(s).into_owned()),
        ValueRef::Blob(_) => {
            return Err(rusqlite::Error::InvalidColumnType(
                index,
                String::new(),
                rusqlite::types::Type::Blob,
            ));
        }
    })
}
pub(super) fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let stmt = row.as_ref();
    let mut output = Map::new();
    for index in 0..stmt.column_count() {
        output.insert(
            stmt.column_name(index)?.into(),
            cell(row.get_ref(index)?, index)?,
        );
    }
    Ok(output)
}
fn all(db: &Connection, sql: &str, request: &TimelineRequest) -> rusqlite::Result<Vec<Row>> {
    let mut stmt = db.prepare_cached(sql)?;
    let rows = stmt.query_map(
        params![request.mode, request.cycle, request.aid as i64],
        row,
    )?;
    rows.collect()
}
fn one(db: &Connection, sql: &str, request: &TimelineRequest) -> rusqlite::Result<Option<Row>> {
    db.prepare_cached(sql)?
        .query_row(
            params![request.mode, request.cycle, request.aid as i64],
            row,
        )
        .optional()
}
pub fn revisions(db: &Connection, request: &TimelineRequest) -> rusqlite::Result<Revisions> {
    db.prepare_cached(
        "SELECT COALESCE(
            (SELECT revision FROM progression_personal_revisions WHERE mode=?1 AND cycle_id=?2 AND aid=?3),
            (SELECT MAX(id) FROM progression_snapshots WHERE mode=?1 AND cycle_id=?2 AND aid=?3), 0),
            COALESCE((SELECT generation FROM progression_population_current WHERE mode=?1 AND cycle_id=?2), 0)",
    )?.query_row(params![request.mode, request.cycle, request.aid as i64], |row| {
        Ok(Revisions {
            personal: cell(row.get_ref(0)?, 0)?.as_i64().unwrap_or(0),
            population: cell(row.get_ref(1)?, 1)?.as_i64().unwrap_or(0),
        })
    })
}
pub struct HomeSource {
    pub snapshots: Vec<Row>,
    pub population: Option<Row>,
}

fn population(db: &Connection, request: &TimelineRequest) -> rusqlite::Result<Option<Row>> {
    db.query_row("SELECT g.generation,g.generated_at,g.payload FROM progression_population_current c JOIN progression_population_generations g ON g.mode=c.mode AND g.cycle_id=c.cycle_id AND g.generation=c.generation WHERE c.mode=? AND c.cycle_id=?", params![request.mode, request.cycle], row).optional()
}

pub fn home(db: &Connection, request: &TimelineRequest) -> rusqlite::Result<Option<HomeSource>> {
    if one(
        db,
        "SELECT aid FROM player_profiles WHERE mode=? AND cycle_id=? AND aid=?",
        request,
    )?
    .is_none()
    {
        return Ok(None);
    }
    Ok(Some(HomeSource {
        snapshots: all(db, TIMELINE_SNAPSHOT_SQL, request)?,
        population: population(db, request)?,
    }))
}

pub(super) struct LegacyParts {
    pub profile: Row,
    pub intervals: Vec<Row>,
    pub history: Row,
    pub counts: Row,
}
pub(super) fn legacy_parts(
    db: &Connection,
    request: &TimelineRequest,
) -> rusqlite::Result<Option<LegacyParts>> {
    let Some(profile) = one(db, STATIC_PROFILE_SQL, request)? else {
        return Ok(None);
    };
    let detail_intervals = all(db, DETAIL_INTERVAL_SQL, request)?;
    let history = one(db, "SELECT COUNT(*) snapshots, MIN(profile_updated_at) first_observed_at, MAX(profile_updated_at) last_observed_at FROM progression_snapshots WHERE mode=? AND cycle_id=? AND aid=?", request)?.unwrap_or_default();
    let counts = one(db, "SELECT COUNT(*) all_intervals, SUM(CASE WHEN status='valid' AND (experience!=0 OR pmc_raids!=0 OR scav_raids!=0 OR pmc_survived!=0 OR pmc_deaths!=0 OR pmc_kills!=0 OR killed_pmc!=0) THEN 1 ELSE 0 END) changed_intervals, SUM(CASE WHEN status='valid' AND pmc_raids>0 THEN 1 ELSE 0 END) raid_intervals, SUM(CASE WHEN status='valid' AND pmc_raids>0 AND tempo_score IS NOT NULL THEN 1 ELSE 0 END) tempo_points, SUM(CASE WHEN status='valid' AND pmc_raids>0 AND form_score IS NOT NULL THEN 1 ELSE 0 END) form_points FROM progression_intervals WHERE mode=? AND cycle_id=? AND aid=?", request)?.unwrap_or_default();
    Ok(Some(LegacyParts {
        profile,
        intervals: detail_intervals,
        history,
        counts,
    }))
}

pub fn read(db: &Connection, request: &TimelineRequest) -> rusqlite::Result<Option<Source>> {
    let Some(LegacyParts {
        profile,
        intervals: detail_intervals,
        history,
        counts,
    }) = legacy_parts(db, request)?
    else {
        return Ok(None);
    };
    let snapshots = all(db, TIMELINE_SNAPSHOT_SQL, request)?;
    let intervals = all(db, TIMELINE_INTERVAL_SQL, request)?;
    let population = population(db, request)?;
    Ok(Some(Source {
        profile,
        snapshots,
        intervals,
        detail_intervals,
        history,
        counts,
        population,
    }))
}
