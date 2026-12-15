//! Public Arena DTO from authoritative normalized rows, never from a legacy
//! four-mode stats_json. Private favorites and profile routes can share it.
use crate::{
    arena::{MODES, PARSER_VERSION},
    arena_normalized_writer::{COUNTERS, METRICS},
    progression_timeline::stats_json,
};
use rusqlite::{Connection, types::ValueRef};
use serde_json::{Map, Value, json};

fn counter(row: &rusqlite::Row<'_>, column: &str, nonnegative: bool) -> Value {
    let n = match row.get_ref(column).ok() {
        Some(ValueRef::Integer(value)) => Some(value as f64),
        Some(ValueRef::Real(value)) => Some(value),
        _ => None,
    };
    json!(n.filter(|n| n.is_finite() && (!nonnegative || *n >= 0.)))
}
pub(crate) fn read(db: &Connection, aid: i64) -> rusqlite::Result<Option<Value>> {
    let columns=["s.arena_mode","p.nickname","s.hours","s.best_arp","s.upstream_version","s.fetched_at","s.parser_version",
        "CASE WHEN s.arena_mode='overall' AND length(CAST(s.raw_json AS BLOB)) <= 12582912 THEN s.raw_json END AS raw_json"]
        .into_iter().map(str::to_owned)
        .chain(COUNTERS.map(|(_,col)|format!("s.{col}")))
        .chain(METRICS.map(|col|format!("s.{col}"))).collect::<Vec<_>>().join(",");
    let mut statement = db.prepare_cached(&format!(
        "SELECT {columns} FROM arena_mode_stats s
        LEFT JOIN mode_players p ON p.mode='arena' AND p.aid=s.aid WHERE s.aid=?1
        AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=s.aid)"
    ))?;
    let mut rows = statement.query([aid])?;
    let mut overall = None;
    let mut modes = Map::new();
    while let Some(row) = rows.next()? {
        let name = row.get_ref("arena_mode")?.as_str().ok();
        let Some(name) = name.filter(|name| *name == "overall" || MODES.contains(name)) else {
            continue;
        };
        let counters = COUNTERS
            .into_iter()
            .map(|(key, col)| (key.into(), counter(row, col, true)))
            .collect::<Map<_, _>>();
        let metrics = METRICS
            .into_iter()
            .map(|col| (col.into(), counter(row, col, false)))
            .collect::<Map<_, _>>();
        if name == "overall" {
            let raw = row
                .get_ref("raw_json")
                .ok()
                .and_then(|v| v.as_str().ok())
                .and_then(stats_json::decode);
            let source = raw
                .as_ref()
                .and_then(|v| {
                    v.get("normalized")
                        .and_then(|n| n.get("source"))
                        .filter(|s| !s.is_null())
                        .or_else(|| v.get("source"))
                })
                .and_then(Value::as_str)
                .filter(|s| matches!(*s, "upstream" | "complete_mode_sum" | "unavailable"))
                .unwrap_or("unavailable");
            let nick = row
                .get_ref("nickname")
                .ok()
                .and_then(|v| v.as_str().ok())
                .filter(|v| !v.is_empty())
                .unwrap_or("Unknown");
            let version = counter(row, "upstream_version", false);
            let parser = counter(row, "parser_version", false);
            overall = Some(
                json!({"aid":aid,"nickname":nick,"profileUpdatedAt":version.as_f64().unwrap_or(0.),
                "fetchedAt":counter(row,"fetched_at",false),"parserVersion":parser.as_f64().unwrap_or(PARSER_VERSION as f64),
                "overall":{"hours":counter(row,"hours",false),"counters":counters,"metrics":metrics,
                    "bestArp":counter(row,"best_arp",false),"source":source}}),
            );
        } else {
            modes.insert(
                name.into(),
                json!({"mode":name,"hours":null,"counters":counters,"metrics":metrics}),
            );
        }
    }
    Ok(overall.filter(|_| modes.len() == MODES.len()).map(|mut p| {
        p["modes"] = Value::Object(modes);
        p
    }))
}
