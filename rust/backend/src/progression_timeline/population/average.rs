use super::{
    super::{series::number, static_risk::BANDS, storage},
    Scope, WriterResult, each,
    metric::{Member, Metric},
};
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};

const DAY: i64 = 86_400_000;

// The published average mirrors progressionDailySql. Its score sources and
// eligibility differ from the public timeline's rate metrics.
fn average_sql(kind: &str, active: bool) -> String {
    let ranked = if kind == "cumulative" {
        "SELECT s.aid, s.local_date, s.profile_updated_at AS observed_at, s.experience AS value,
            s.pmc_raids, s.level, ((s.pmc_raids - 1) / 10 + 1) * 10 AS raid_bucket, 1.0 AS confidence,
            ROW_NUMBER() OVER (PARTITION BY s.aid, ((s.pmc_raids - 1) / 10 + 1)
              ORDER BY s.profile_updated_at DESC, s.id DESC) AS rank
          FROM progression_snapshots s
          WHERE s.mode = ?1 AND s.cycle_id = ?2 AND s.pmc_raids > 0".to_owned()
    } else {
        let score = if kind == "tempo" {
            "tempo_score"
        } else {
            "form_score"
        };
        format!(
            "SELECT i.aid, i.local_date, i.ended_at AS observed_at, i.{score} AS value,
            s.pmc_raids, s.level, ((s.pmc_raids - 1) / 10 + 1) * 10 AS raid_bucket, i.confidence,
            ROW_NUMBER() OVER (PARTITION BY i.aid, ((s.pmc_raids - 1) / 10 + 1)
              ORDER BY i.ended_at DESC, i.id DESC) AS rank
          FROM progression_intervals i
          JOIN progression_snapshots s ON s.id = i.to_snapshot_id
          JOIN progression_snapshots from_s ON from_s.id = i.from_snapshot_id
          WHERE i.mode = ?1 AND i.cycle_id = ?2 AND i.status = 'valid'
            AND i.{score} IS NOT NULL AND i.pmc_raids > 0 AND s.pmc_raids > 0"
        )
    };
    let eligible = if active {
        "r.rank=1 AND p.confirmed_banned=0 AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)"
    } else {
        "(r.rank = 1 AND p.confirmed_banned = 0) OR r.aid = -1"
    };
    format!(
        "WITH ranked AS ({ranked})
      SELECT r.aid, r.local_date, r.observed_at, r.value, r.raid_bucket,
             r.observed_at AS freshness_at, r.confidence, r.level
      FROM ranked r
      JOIN player_profiles p ON p.mode = ?1 AND p.cycle_id = ?2 AND p.aid = r.aid
      WHERE {eligible}
      ORDER BY r.pmc_raids, r.observed_at, r.aid"
    )
}

const SEASONAL_POPULATION: &str = "SELECT COUNT(*) AS n, MAX(profile_updated_at) AS freshness_at,
  SUM(CASE WHEN profile_updated_at >= ?1 THEN 1 ELSE 0 END) AS last_24_hours,
  SUM(CASE WHEN profile_updated_at < ?1 AND profile_updated_at >= ?2 THEN 1 ELSE 0 END) AS last_72_hours,
  SUM(CASE WHEN profile_updated_at < ?2 AND profile_updated_at >= ?3 THEN 1 ELSE 0 END) AS last_7_days,
  SUM(CASE WHEN profile_updated_at < ?3 THEN 1 ELSE 0 END) AS older,
  AVG(experience) AS average_experience, AVG(pmc_raids) AS average_pmc_raids,
  AVG(scav_raids) AS average_scav_raids, AVG(pmc_kills) AS average_pmc_kills,
  AVG(killed_pmc) AS average_killed_pmc,
  AVG(CASE WHEN pmc_raids > 0 THEN 100.0 * pmc_survived / pmc_raids END) AS average_pmc_survival_rate
  FROM player_profiles
  WHERE mode = 'seasonal' AND cycle_id = ?4 AND confirmed_banned = 0
    AND (pmc_raids >= 1 OR scav_raids >= 1)";

fn seasonal_summary(
    db: &Connection,
    scope: Scope<'_>,
    now: i64,
    active: bool,
) -> rusqlite::Result<Value> {
    let exclude = if active {
        "AND NOT EXISTS (SELECT 1 FROM excluded_players e WHERE e.aid=player_profiles.aid)"
    } else {
        ""
    };
    let row = db.query_row(
        &format!("{SEASONAL_POPULATION} {exclude}"),
        params![now - DAY, now - 3 * DAY, now - 7 * DAY, scope.cycle],
        storage::row,
    )?;
    let cases: String = BANDS
        .iter()
        .skip(1)
        .enumerate()
        .map(|(i, max)| format!("WHEN lifetime_pvp_hours < {max} THEN {i} "))
        .collect();
    let sql = format!(
        "SELECT CASE {cases} ELSE 7 END AS band, COUNT(*) AS n
      FROM player_profiles
      WHERE mode = ? AND cycle_id = ? AND confirmed_banned = 0
        AND (pmc_raids >= 1 OR scav_raids >= 1) AND lifetime_pvp_hours IS NOT NULL {exclude}
      GROUP BY band"
    );
    let mut band_counts = [0_i64; BANDS.len()];
    let mut statement = db.prepare(&sql)?;
    let bands = statement.query_map(params![scope.mode, scope.cycle], |row| {
        Ok((row.get::<_, u8>(0)?, row.get::<_, i64>(1)?))
    })?;
    for band in bands {
        let (index, count) = band?;
        band_counts[usize::from(index)] = count;
    }
    let count = |key| row.get(key).and_then(Value::as_u64).unwrap_or(0);
    Ok(json!({
        "n": count("n"),
        "lifetimeBandCounts": band_counts,
        "freshnessAt": number(&row, "freshness_at"),
        "freshness": {
            "last24Hours": count("last_24_hours"),
            "last72Hours": count("last_72_hours"),
            "last7Days": count("last_7_days"),
            "older": count("older"),
        },
        "averages": {
            "experience": number(&row, "average_experience"),
            "pmcRaids": number(&row, "average_pmc_raids"),
            "scavRaids": number(&row, "average_scav_raids"),
            "pmcKills": number(&row, "average_pmc_kills"),
            "killedPmc": number(&row, "average_killed_pmc"),
            "pmcSurvivalRate": number(&row, "average_pmc_survival_rate"),
        },
    }))
}

pub fn build(
    db: &Connection,
    scope: Scope<'_>,
    now: i64,
    cycle_exists: bool,
    active: bool,
) -> WriterResult<Value> {
    if scope.mode == "seasonal" && !cycle_exists {
        return Ok(Value::Null);
    }
    let mut series = Map::new();
    for kind in ["cumulative", "tempo", "form"] {
        let mut metric = Metric::new(kind, kind != "cumulative", false);
        each(
            db,
            &average_sql(kind, active),
            params![scope.mode, scope.cycle],
            |row| -> WriterResult<()> {
                if let Some(member) = Member::average(&row) {
                    metric.add(member)?;
                }
                Ok(())
            },
        )?;
        series.insert(kind.into(), metric.finish(Some(kind)));
    }
    let mut result = json!({"mode": scope.mode, "cycleId": scope.cycle, "series": series});
    if scope.mode == "seasonal" {
        result["population"] = seasonal_summary(db, scope, now, active)?;
    } else {
        result["axis"] = json!("pmc_raids");
    }
    Ok(result)
}
