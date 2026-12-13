use super::{
    DAY, Query as PeriodQuery, Traffic,
    accounts::{self, Query, Sort},
    summary,
};
use crate::{admin_access::respond, config, now_ms, tracked_pve_http::configured_path};
use axum::{
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

const MAX_REPORT_ROWS: usize = 50_000;
const MAX_SAFE: i64 = 9_007_199_254_740_991;

struct Report {
    aid: i64,
    mode: String,
    cycle: String,
    seasonal: Option<String>,
    modes: Vec<String>,
    n: i64,
    at: i64,
}
fn reports(db: &Connection, aids: Option<&[i64]>) -> rusqlite::Result<Vec<Report>> {
    if aids.is_some_and(|ids| ids.is_empty()) {
        return Ok(Vec::new());
    }
    let where_clause = aids.map_or_else(String::new, |ids| {
        format!(" WHERE r.aid IN ({})", vec!["?"; ids.len()].join(","))
    });
    let sql=format!("SELECT r.aid,
      (SELECT mode FROM r.suspect_reports s WHERE s.aid=r.aid ORDER BY s.created_at DESC,s.user_sub DESC LIMIT 1) AS mode,
      (SELECT cycle_id FROM r.suspect_reports s WHERE s.aid=r.aid ORDER BY s.created_at DESC,s.user_sub DESC LIMIT 1) AS cycle_id,
      (SELECT cycle_id FROM r.suspect_reports s WHERE s.aid=r.aid AND s.mode='seasonal' ORDER BY s.created_at DESC,s.user_sub DESC LIMIT 1) AS seasonal,
      GROUP_CONCAT(DISTINCT r.mode),COUNT(*) AS n,MAX(r.created_at) AS at
      FROM r.suspect_reports r{where_clause} GROUP BY r.aid ORDER BY n DESC,at DESC,r.aid ASC LIMIT {}",MAX_REPORT_ROWS+1);
    let mut statement = db.prepare_cached(&sql)?;
    let records = statement
        .query_map(params_from_iter(aids.unwrap_or_default()), |r| {
            let mut modes = r
                .get::<_, Option<String>>(4)?
                .unwrap_or_default()
                .split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>();
            modes.sort();
            Ok(Report {
                aid: r.get(0)?,
                mode: r.get(1)?,
                cycle: r.get(2)?,
                seasonal: r.get(3)?,
                modes,
                n: r.get(5)?,
                at: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if records.len() > MAX_REPORT_ROWS {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(records)
}
#[derive(Default)]
struct Moderation {
    risk: Value,
    review: Value,
    banned: bool,
    can_restore: bool,
}
fn latest_risk(db: &Connection, aid: i64) -> Value {
    db.query_row("SELECT * FROM risk_evaluations WHERE aid=?1 AND mode!='arena'
      ORDER BY score DESC,evaluated_at DESC,mode,cycle_id LIMIT 1",[aid],|r|{
        let factors=r.get_ref("factors_json").ok().and_then(|v|v.as_str().ok()).filter(|s|s.len()<=1024*1024)
            .and_then(|s|serde_json::from_str::<Vec<Value>>(s).ok()).unwrap_or_default();
        let int=|key|r.get::<_,i64>(key);
        let optional=|key|r.get::<_,Option<i64>>(key).unwrap_or(None);
        let text=|key|r.get::<_,String>(key);
        let availability=text("availability").ok().filter(|v|matches!(v.as_str(),"available"|"partial"|"unavailable"));
        Ok(json!({"aid":aid,"mode":text("mode")?,"cycleId":text("cycle_id")?,"score":int("score")?,
            "tier":text("tier")?,"factors":factors,"scoreVersion":int("score_version")?,
            "profileUpdatedAt":int("profile_updated_at")?,"evaluatedAt":int("evaluated_at")?,
            "sampleN":optional("sample_n"),"confidence":r.get::<_,Option<f64>>("confidence").unwrap_or(None),
            "freshnessAt":optional("freshness_at"),"availability":availability,"profileParserVersion":optional("profile_parser_version")}))
    }).optional().ok().flatten().unwrap_or_default()
}
fn blank_review() -> Value {
    json!({"status":"new","note":null,"updatedAt":null})
}
fn review(db: &Connection, aid: i64) -> Value {
    db.query_row("SELECT status,note,updated_at FROM admin_reviews WHERE aid=?1",[aid],|r|
        Ok(json!({"status":r.get::<_,String>(0)?,"note":r.get::<_,Option<String>>(1)?,"updatedAt":r.get::<_,Option<i64>>(2)?})))
        .optional().ok().flatten().unwrap_or_else(blank_review)
}
fn ban_sources(db: &Connection, aid: i64) -> HashSet<Option<String>> {
    let mut sources = HashSet::new();
    for sql in [
        "SELECT source FROM b.banned_accounts WHERE aid=?1",
        "SELECT source FROM b.ban_confirmations WHERE aid=?1",
        "SELECT source FROM p.upstream_ban_confirmations WHERE aid=?1",
    ] {
        if let Ok(mut statement) = db.prepare_cached(sql)
            && let Ok(rows) = statement.query_map([aid], |r| r.get::<_, Option<String>>(0))
        {
            for source in rows.flatten() {
                sources.insert(source);
            }
        }
    }
    sources
}
fn moderation(db: &Connection, aid: i64) -> Moderation {
    if !(1..=MAX_SAFE).contains(&aid) {
        return Moderation {
            review: blank_review(),
            ..Moderation::default()
        };
    }
    let sources = ban_sources(db, aid);
    Moderation {
        risk: latest_risk(db, aid),
        review: review(db, aid),
        banned: !sources.is_empty(),
        can_restore: !sources.is_empty()
            && sources.iter().all(|v| v.as_deref() == Some("admin_manual")),
    }
}
fn pending_false_positive(db: &Connection, aid: i64) -> bool {
    let excluded = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM admin_reviews WHERE aid=?1 AND status='false_positive')",
            [aid],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false);
    excluded && ban_sources(db, aid).is_empty()
}
fn counts(db: &Connection, aids: &[i64], mode: Option<&str>) -> HashMap<i64, i64> {
    let mut out = HashMap::new();
    for block in aids.chunks(500) {
        let placeholders = vec!["(?)"; block.len()].join(",");
        let mut args = block.iter().copied().map(Sql::Integer).collect::<Vec<_>>();
        let term = accounts::snapshot_counts(db, mode, "ids.aid", &mut args);
        if let Ok(mut stmt) = db.prepare(&format!(
            "WITH ids(aid) AS (VALUES {placeholders}) SELECT aid,{term} FROM ids"
        )) && let Ok(rows) = stmt.query_map(params_from_iter(args), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        }) {
            out.extend(rows.flatten());
        }
    }
    out
}
fn add_moderation(out: &mut Value, row: Moderation) {
    out["risk"] = row.risk;
    out["review"] = row.review;
    out["confirmedBan"] = json!(row.banned);
    out["canRestoreManualBan"] = json!(row.can_restore);
}
fn attach_sources(db: &Connection) {
    for (alias, path) in [
        (
            "p",
            configured_path(
                &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
                "/data/progression.db",
            ),
        ),
        (
            "b",
            configured_path(&["BANS_SQLITE_PATH", "BANS_DB_PATH"], "/data/bans.db"),
        ),
        (
            "r",
            configured_path(&["REPORTS_SQLITE_PATH"], "/data/community-reports.db"),
        ),
        ("m", configured_path(&["SQLITE_PATH"], "/data/players.db")),
    ] {
        let _ = summary::attach(db, alias, &path);
    }
}
fn stored_nick(db: &Connection, report: &Report) -> Option<String> {
    let mut used = HashSet::new();
    for mode in std::iter::once(&report.mode).chain(report.modes.iter()) {
        if !used.insert(mode) {
            continue;
        }
        let nickname = match mode.as_str() {
            "seasonal" => {
                let cycle = report
                    .seasonal
                    .as_deref()
                    .or_else(|| (report.mode == "seasonal").then_some(report.cycle.as_str()));
                cycle.and_then(|cycle|db.query_row("SELECT nickname FROM p.player_profiles WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
                    params![cycle,report.aid],|r|r.get::<_,Option<String>>(0)).optional().ok().flatten().flatten())
            }
            "regular" => db
                .query_row(
                    "SELECT nickname FROM m.players WHERE aid=?1",
                    [report.aid],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .ok()
                .flatten()
                .flatten(),
            "pve" | "arena" => db
                .query_row(
                    "SELECT nickname FROM m.mode_players WHERE mode=?1 AND aid=?2",
                    params![mode, report.aid],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .ok()
                .flatten()
                .flatten(),
            _ => None,
        };
        if let Some(nick) = nickname.filter(|name| {
            !name.is_empty() && (mode == "seasonal" || !config::trim(name).is_empty())
        }) {
            return Some(nick);
        }
    }
    None
}
fn list(db: &Connection, q: &Query, now: i64) -> rusqlite::Result<Value> {
    let mut page = accounts::read(db, q, now, None)?;
    let out = page["accounts"]
        .as_array_mut()
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let aids = out
        .iter()
        .filter_map(|row| row["aid"].as_i64())
        .collect::<Vec<_>>();
    let reports = reports(db, Some(&aids))
        .unwrap_or_default()
        .into_iter()
        .map(|report| (report.aid, report))
        .collect::<HashMap<_, _>>();
    for (row, aid) in out.iter_mut().zip(aids) {
        add_moderation(row, moderation(db, aid));
        let report = reports.get(&aid);
        row["reportCount"] = json!(report.map_or(0, |r| r.n));
        row["reportedModes"] = json!(report.map(|r| r.modes.as_slice()).unwrap_or(&[]));
        if let Some(report) = report {
            row["reportedMode"] = json!(report.mode);
        }
    }
    page["available"] = json!(true);
    Ok(page)
}
fn suspicious(db: &Connection, q: &Query, now: i64) -> rusqlite::Result<Value> {
    let report_rows = reports(db, None)?;
    let aids = report_rows
        .iter()
        .map(|report| report.aid)
        .collect::<Vec<_>>();
    let base = Query {
        period: PeriodQuery {
            window: 90 * DAY,
            domain: "all",
        },
        source: None,
        cursor: None,
        search: String::new(),
        limit: 100,
        ..q.clone()
    };
    let raw = accounts::read(db, &base, now, Some(&aids))?;
    let page = raw["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["aid"].as_i64()?, row.clone())))
        .collect::<HashMap<_, _>>();
    let counts = counts(db, &aids, q.mode.as_deref());
    let search = q.search.to_lowercase();
    let mut selectable = Vec::new();
    for (index, report) in report_rows.iter().enumerate() {
        if q.mode
            .as_ref()
            .is_some_and(|mode| !report.modes.contains(mode))
        {
            continue;
        }
        let aid = report.aid;
        let account = page.get(&aid);
        let original = account.and_then(|row| row["nickname"].as_str());
        if !search.is_empty()
            && aid.to_string() != q.search
            && original.is_none_or(|nick| !nick.to_lowercase().contains(&search))
        {
            continue;
        }
        if pending_false_positive(db, aid) {
            continue;
        }
        let mut row=account.cloned().unwrap_or_else(||json!({"aid":aid,"nickname":null,"modes":[report.mode],
            "requestCount":0,"lastRequestedAt":report.at,"outcomes":{},"refreshCount":0,"sources":[],"snapshotCount":0}));
        let mut modes = row["modes"].as_array().cloned().unwrap_or_default();
        for mode in report.modes.iter().chain(std::iter::once(&report.mode)) {
            let name = json!(mode);
            if !modes.contains(&name) {
                modes.push(name);
            }
        }
        row["modes"] = json!(modes);
        if let Some(count) = counts.get(&aid) {
            row["snapshotCount"] = json!(count);
        }
        row["reportedAt"] = json!(report.at);
        row["reportedMode"] = json!(report.mode);
        row["reportedModes"] = json!(report.modes);
        row["reportCount"] = json!(report.n);
        selectable.push((index, row));
    }
    let metric = |row: &Value| match q.sort {
        Sort::Last => row["reportedAt"].as_i64().unwrap_or(0),
        Sort::Requests => row["reportCount"].as_i64().unwrap_or(0),
        Sort::Snapshots => row["snapshotCount"].as_i64().unwrap_or(0),
    };
    selectable.sort_by(|(_, a), (_, b)| {
        metric(b)
            .cmp(&metric(a))
            .then_with(|| b["reportedAt"].as_i64().cmp(&a["reportedAt"].as_i64()))
            .then_with(|| b["aid"].as_i64().cmp(&a["aid"].as_i64()))
    });
    let accounts = selectable
        .into_iter()
        .take(q.limit)
        .map(|(index, mut value)| {
            add_moderation(&mut value, moderation(db, report_rows[index].aid));
            if value["nickname"].is_null() {
                value["nickname"] = json!(stored_nick(db, &report_rows[index]));
            }
            value
        })
        .collect::<Vec<_>>();
    Ok(json!({"accounts":accounts,"nextCursor":null,"available":true}))
}
fn read(path: &std::path::Path, q: &Query, now: i64) -> rusqlite::Result<Value> {
    let mut db = summary::connect(path)?;
    attach_sources(&db);
    let tx = db.transaction()?;
    let result = if q.source.as_deref() == Some("suspicious") {
        suspicious(&tx, q, now)?
    } else {
        list(&tx, q, now)?
    };
    tx.commit()?;
    Ok(result)
}
pub(super) async fn route(
    State(state): State<Arc<Traffic>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let now = now_ms();
    if let Err(status) = state.auth.require(&headers, now) {
        return respond(status, json!({"error":"admin_access_denied"}));
    }
    let Some(q) = Query::parse(raw.as_deref()) else {
        return respond(StatusCode::BAD_REQUEST, json!({"error":"invalid_query"}));
    };
    let missing = || json!({"accounts":[],"nextCursor":null,"available":false});
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        return respond(StatusCode::OK, missing());
    };
    let work = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read(&state.path, &q, now)
    });
    let result = tokio::time::timeout(Duration::from_secs(2), work)
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(Result::ok)
        .unwrap_or_else(missing);
    respond(StatusCode::OK, result)
}
