use crate::arena;
use rusqlite::{Connection, types::Value as SqlValue};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Copy)]
enum Mode {
    Regular,
    Pve,
    Arena,
    Seasonal,
}
impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Pve => "pve",
            Self::Arena => "arena",
            Self::Seasonal => "pvp-season",
        }
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Dataset {
    mode: &'static str,
    dataset: &'static str,
    status: &'static str,
    upstream_record_count: Option<i64>,
    local_record_count: Option<i64>,
    difference_count: Option<i64>,
    coverage_percent: Option<f64>,
    last_checked_at: i64,
    last_received_at: Option<i64>,
    last_local_apply_at: Option<i64>,
    latest_upstream_updated_at: Option<i64>,
    error: Option<&'static str>,
}
impl Dataset {
    fn compare(
        mode: Mode,
        dataset: &'static str,
        remote: Option<i64>,
        local: Option<i64>,
        error: &'static str,
    ) -> Self {
        let known = remote.zip(local);
        Self {
            mode: mode.name(),
            dataset,
            status: if known.is_some() { "ok" } else { "unavailable" },
            upstream_record_count: remote,
            local_record_count: local,
            difference_count: known.map(|(up, down)| down - up),
            coverage_percent: known.map(|(up, down)| {
                if up == 0 {
                    if down == 0 { 100.0 } else { 0.0 }
                } else {
                    let percentage = down as f64 / up as f64 * 100.0;
                    round_coverage(percentage)
                }
            }),
            last_checked_at: crate::now_ms(),
            last_received_at: None,
            last_local_apply_at: None,
            latest_upstream_updated_at: None,
            error: known.is_none().then_some(error),
        }
    }
    pub(super) fn available(&self) -> bool {
        self.status == "ok"
    }
}
// ECMAScript toFixed rounds exact half ties upward. Round the exact binary
// value at the chosen scale, not a separately rounded floating product.
fn round_coverage(value: f64) -> f64 {
    if value == 0.0 {
        return 0.0;
    }
    let bits = value.to_bits();
    let shift = ((bits >> 52) & 0x7ff) as i32 - 1023 - 52;
    let mantissa = ((1_u64 << 52) | (bits & ((1_u64 << 52) - 1))) as u128;
    let scaled = mantissa * 10_000;
    let rounded = if shift >= 0 {
        scaled << shift
    } else if shift <= -128 {
        0
    } else {
        (scaled + (1_u128 << (-shift - 1))) >> -shift
    };
    format!("{}.{:04}", rounded / 10_000, rounded % 10_000)
        .parse()
        .unwrap_or(value)
}
fn number(value: SqlValue) -> Option<f64> {
    match value {
        SqlValue::Integer(value) => Some(value as f64),
        SqlValue::Real(value) if value.is_finite() => Some(value),
        SqlValue::Text(value) => arena::number(&value),
        _ => None,
    }
}
fn count(value: Option<f64>) -> Option<i64> {
    value
        .filter(|v| v.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(v))
        .map(|v| v as i64)
}
fn timestamp(value: Option<f64>) -> Option<i64> {
    value
        .filter(|v| *v > 0.0 && *v <= i64::MAX as f64)
        .map(|v| v.round() as i64)
}
fn scalar(db: &Connection, sql: &str, arg: Option<&str>) -> Option<f64> {
    db.query_row(sql, rusqlite::params_from_iter(arg), |row| {
        row.get::<_, SqlValue>(0)
    })
    .ok()
    .and_then(number)
}
fn metadata(db: &Connection, table: &str, key: &str, cycle: Option<&str>) -> Option<SqlValue> {
    let statement = format!(
        "SELECT CASE WHEN length(CAST(value AS BLOB))<=1048576 THEN value END FROM {table} WHERE key=?1{}",
        if cycle.is_some() {
            " AND cycle_id=?2"
        } else {
            ""
        }
    );
    let mut args = vec![key];
    if let Some(cycle) = cycle {
        args.push(cycle);
    }
    db.query_row(&statement, rusqlite::params_from_iter(args), |row| {
        row.get(0)
    })
    .ok()
}
fn summary(db: &Connection, table: &str, cycle: Option<&str>) -> Option<i64> {
    let SqlValue::Text(text) = metadata(db, table, "last_summary", cycle)? else {
        return None;
    };
    let value: Value = serde_json::from_str(&text).ok()?;
    let entry = &value["sourceEntries"];
    count(
        entry
            .as_f64()
            .or_else(|| entry.as_str().and_then(arena::number)),
    )
}
fn has_column(db: &Connection, table: &str, column: &str) -> bool {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)
            AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [table, column],
        |row| row.get(0),
    )
    .unwrap_or(false)
}
fn season(db: Option<&Connection>, configured: Option<&str>) -> Option<String> {
    if let Some(id) = configured {
        return Some(id.into());
    }
    let db = db?;
    [
        "SELECT cycle_id FROM season_cycles ORDER BY enabled DESC, starts_at DESC LIMIT 1",
        "SELECT cycle_id FROM player_profiles WHERE mode='seasonal' ORDER BY last_access_at DESC LIMIT 1",
    ].into_iter().find_map(|sql| {
        db.query_row(sql, [], |row| row.get::<_, String>(0)).ok().filter(|s| !s.is_empty())
    })
}

struct Fields<'a> {
    table: &'static str,
    meta: &'static str,
    filter: &'static str,
    value: Option<&'a str>,
    cycle: Option<&'a str>,
    applied: Option<&'static str>,
}
fn fields(mode: Mode, cycle: Option<&str>, updated: bool) -> Fields<'_> {
    let (table, meta, filter, value) = match (mode, updated) {
        (Mode::Regular, false) => ("player_index", "player_index_meta", "", None),
        (Mode::Regular, true) => ("players", "regular_profile_sync_meta", "", None),
        (Mode::Pve, false) => (
            "pve_player_index",
            "pve_player_index_meta",
            " WHERE mode=?1",
            Some("pve"),
        ),
        (Mode::Pve, true) => (
            "mode_players",
            "pve_profile_sync_meta",
            " WHERE mode=?1",
            Some("pve"),
        ),
        (Mode::Arena, false) => (
            "arena_player_index",
            "arena_player_index_meta",
            " WHERE mode=?1",
            Some("arena"),
        ),
        (Mode::Arena, true) => (
            "mode_players",
            "arena_profile_sync_meta",
            " WHERE mode=?1",
            Some("arena"),
        ),
        (Mode::Seasonal, false) => (
            "seasonal_player_index",
            "seasonal_player_index_meta",
            " WHERE cycle_id=?1",
            cycle,
        ),
        (Mode::Seasonal, true) => (
            "player_profiles",
            "seasonal_profile_sync_meta",
            " WHERE mode='seasonal' AND cycle_id=?1",
            cycle,
        ),
    };
    Fields {
        table,
        meta,
        filter,
        value,
        cycle: if matches!(mode, Mode::Seasonal) {
            cycle
        } else {
            None
        },
        applied: updated.then_some(if matches!(mode, Mode::Seasonal) {
            "last_access_at"
        } else {
            "fetched_at"
        }),
    }
}
fn compute(mode: Mode, updated: bool, db: Option<&Connection>, cycle: Option<&str>) -> Dataset {
    let dataset = if updated { "updated" } else { "index" };
    let unavailable = || {
        Dataset::compare(
            mode,
            dataset,
            None,
            None,
            if matches!(mode, Mode::Seasonal) && cycle.is_none() {
                "seasonal_cycle_unavailable"
            } else {
                "sync_metadata_unavailable"
            },
        )
    };
    if matches!(mode, Mode::Seasonal) && cycle.is_none() {
        return unavailable();
    }
    let Some(db) = db else {
        return unavailable();
    };
    let cfg = fields(mode, cycle, updated);
    let local = if has_column(db, cfg.table, "aid") {
        count(scalar(
            db,
            &format!("SELECT COUNT(*) FROM {}{}", cfg.table, cfg.filter),
            cfg.value,
        ))
    } else {
        None
    };
    let met = |key| metadata(db, cfg.meta, key, cfg.cycle).and_then(number);
    let upstream = if updated {
        summary(db, cfg.meta, cfg.cycle)
    } else {
        count(met("source_rows")).or_else(|| count(met("row_count")))
    };
    let mut result = Dataset::compare(mode, dataset, upstream, local, "sync_metadata_unavailable");
    if let Some(column) = cfg.applied {
        if has_column(db, cfg.table, column) {
            result.last_local_apply_at = timestamp(scalar(
                db,
                &format!("SELECT MAX({column}) FROM {}{}", cfg.table, cfg.filter),
                cfg.value,
            ));
        }
        result.last_received_at = timestamp(met("last_poll_at"));
        result.latest_upstream_updated_at = timestamp(met("last_feed_max_updated_at"));
    } else {
        result.last_local_apply_at = timestamp(met("synced_at"));
        result.last_received_at = timestamp(met("last_poll_at")).or(result.last_local_apply_at);
    }
    result
}

fn source(path: &Path) -> Option<Connection> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.busy_timeout(std::time::Duration::from_millis(250))
        .ok()?;
    // Pin each source's own SQLite snapshot while collecting its eight fields.
    db.execute_batch("BEGIN").ok()?;
    Some(db)
}

pub(super) fn collect(
    players: &Path,
    progression: &Path,
    configured: Option<&str>,
) -> Vec<Dataset> {
    let players = source(players);
    let progression = source(progression);
    let cycle = season(progression.as_ref(), configured);
    [Mode::Regular, Mode::Pve, Mode::Arena, Mode::Seasonal]
        .into_iter()
        .flat_map(|mode| {
            let db = if matches!(mode, Mode::Seasonal) {
                progression.as_ref()
            } else {
                players.as_ref()
            };
            [
                compute(mode, false, db, cycle.as_deref()),
                compute(mode, true, db, cycle.as_deref()),
            ]
        })
        .collect()
}
