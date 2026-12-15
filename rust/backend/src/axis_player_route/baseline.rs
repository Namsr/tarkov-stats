use rusqlite::{Connection, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};

const AVGS: [&str; 8] = [
    "mmr",
    "peakMmr",
    "games",
    "wins",
    "losses",
    "winrate",
    "streak",
    "peakStreak",
];
pub(super) fn baseline(
    db: &Connection,
    players: &[Value],
    current: bool,
    conditions: &str,
    bounds: &[Sql],
) -> rusqlite::Result<super::Baseline> {
    let valid =
        " AND (json_extract(m.payload,'$.winner')>=0 OR json_extract(m.payload,'$.winner')=-2)";
    let averages = if current {
        let mut result = serde_json::Map::new();
        for field in AVGS {
            let (total, count) = players
                .iter()
                .filter(|p| p["games"].as_i64().is_some_and(|n| n > 0))
                .filter_map(|p| p[field].as_f64())
                .filter(|n| n.is_finite())
                .fold((0.0, 0usize), |(sum, count), n| (sum + n, count + 1));
            result.insert(
                field.into(),
                json!((count != 0).then(|| total / count as f64)),
            );
        }
        Value::Object(result)
    } else {
        db.query_row(&format!("SELECT AVG(games),AVG(wins),AVG(losses),AVG(winrate) FROM (
            SELECT p.discord_id,COUNT(*) AS games,SUM(json_extract(m.payload,'$.winner')=p.team_index) AS wins,
            SUM(json_extract(m.payload,'$.winner')>=0 AND json_extract(m.payload,'$.winner')<>p.team_index) AS losses,
            SUM(json_extract(m.payload,'$.winner')=p.team_index)*1.0/NULLIF(SUM(json_extract(m.payload,'$.winner')>=0),0) AS winrate
            FROM axis_match_participants p JOIN axis_archive_matches m ON m.number=p.match_number
            WHERE {conditions}{valid} GROUP BY p.discord_id)"),params_from_iter(bounds),|r|Ok(json!({
                "games":r.get::<_,Option<f64>>(0)?,"wins":r.get::<_,Option<f64>>(1)?,
                "losses":r.get::<_,Option<f64>>(2)?,"winrate":r.get::<_,Option<f64>>(3)?
            })))?
    };
    let (all,recent)=db.query_row(&format!("WITH ranked AS (
        SELECT p.match_number,p.discord_id,ROW_NUMBER() OVER (PARTITION BY p.discord_id ORDER BY p.match_number DESC) AS recent_rank
        FROM axis_match_participants p JOIN axis_archive_matches m ON m.number=p.match_number WHERE {conditions}{valid}
        ) SELECT AVG((k.kills+k.assists)*1.0/MAX(k.deaths,1)),
        AVG(CASE WHEN r.recent_rank<=10 THEN (k.kills+k.assists)*1.0/MAX(k.deaths,1) END)
        FROM ranked r JOIN axis_match_kda k ON k.match_number=r.match_number AND k.discord_id=r.discord_id"),
        params_from_iter(bounds),|r|Ok((r.get(0)?,r.get(1)?)))?;
    Ok((averages, all, recent))
}
