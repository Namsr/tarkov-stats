//! Indexed event-account pagination. No browser ID, HMAC, or raw event
//! projects into this model. Moderation/authorization belong to the caller.
use super::{Query as Period, summary};
use crate::{arena, config, now_ms, tracked_pve_http::configured_path};
use base64::{
    Engine, alphabet,
    engine::{GeneralPurpose, GeneralPurposeConfig, general_purpose::URL_SAFE_NO_PAD},
};
use rusqlite::{Connection, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::collections::HashSet;

const MAX_SAFE: i64 = 9_007_199_254_740_991;
const MAX_IDS: usize = 900;
const CURSOR: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireNone),
);

#[derive(Clone, Copy)]
pub(super) enum Sort {
    Last,
    Requests,
    Snapshots,
}
impl Sort {
    fn column(self) -> &'static str {
        match self {
            Self::Last => "last_requested_at",
            Self::Requests => "request_count",
            Self::Snapshots => "snapshot_count",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Last => "lastRequestedAt",
            Self::Requests => "requestCount",
            Self::Snapshots => "snapshotCount",
        }
    }
}
#[derive(Clone)]
pub(super) struct Query {
    pub(super) period: Period,
    pub(super) mode: Option<String>,
    pub(super) source: Option<String>,
    pub(super) sort: Sort,
    pub(super) cursor: Option<(i64, i64)>,
    pub(super) search: String,
    pub(super) limit: usize,
}
fn cursor(text: Option<&str>) -> Option<Option<(i64, i64)>> {
    let Some(text) = text.filter(|s| !s.is_empty()) else {
        return Some(None);
    };
    if text.len() > 200
        || !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let decoded = CURSOR.decode(text).ok()?;
    let fields = serde_json::from_slice::<[f64; 2]>(&decoded).ok()?;
    fields
        .iter()
        .all(|v| v.fract() == 0.0 && (-MAX_SAFE as f64..=MAX_SAFE as f64).contains(v))
        .then_some(Some((fields[0] as i64, fields[1] as i64)))
}
impl Query {
    pub(super) fn parse(text: Option<&str>) -> Option<Self> {
        let text = text.unwrap_or("");
        if text.len() > 16 * 1024 {
            return None;
        }
        let period = Period::read(Some(text))?;
        let params = url::form_urlencoded::parse(text.as_bytes());
        let pick = |key: &str| {
            params
                .clone()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.into_owned())
        };
        let mode = pick("mode").filter(|s| !s.is_empty());
        if mode
            .as_ref()
            .is_some_and(|s| !matches!(s.as_str(), "regular" | "pve" | "arena" | "seasonal"))
        {
            return None;
        }
        let source = pick("source").filter(|s| !s.is_empty());
        if source
            .as_ref()
            .is_some_and(|s| !matches!(s.as_str(), "upstream" | "cache" | "stored" | "suspicious"))
        {
            return None;
        }
        let sort = match pick("sort").as_deref() {
            None | Some("last") => Sort::Last,
            Some("requests") => Sort::Requests,
            Some("snapshots") => Sort::Snapshots,
            _ => return None,
        };
        let limit = match pick("limit") {
            Some(s) => arena::number(&s)
                .filter(|n| n.fract() == 0.0 && (1.0..=100.0).contains(n))?
                as usize,
            None => 50,
        };
        let search = pick("search")
            .map(|s| config::trim(&s).to_string())
            .unwrap_or_default();
        if search.encode_utf16().count() > 64 {
            return None;
        }
        Some(Self {
            period,
            mode,
            source,
            sort,
            cursor: cursor(pick("cursor").as_deref())?,
            search,
            limit,
        })
    }
}
fn columns(db: &Connection, schema: &str, table: &str) -> HashSet<String> {
    (|| {
        let mut stmt = db.prepare(&format!("PRAGMA {schema}.table_info({table})"))?;
        stmt.query_map([], |r| r.get(1))?
            .collect::<rusqlite::Result<HashSet<_>>>()
    })()
    .unwrap_or_default()
}
pub(super) fn snapshot_counts(
    db: &Connection,
    mode: Option<&str>,
    reference: &str,
    args: &mut Vec<Sql>,
) -> String {
    let mut clauses = Vec::new();
    for (table, aggregate) in [
        ("player_profiles", "SUM(COALESCE(snapshot_count,0))"),
        ("progression_snapshots", "COUNT(*)"),
    ] {
        let cols = columns(db, "p", table);
        let supported =
            cols.contains("aid") && (table != "player_profiles" || cols.contains("snapshot_count"));
        if !supported {
            continue;
        }
        let restrict = if let Some(mode) = mode.filter(|_| cols.contains("mode")) {
            args.push(Sql::Text(mode.into()));
            " AND history.mode=?"
        } else {
            ""
        };
        clauses.push(format!("COALESCE((SELECT {aggregate} FROM p.{table} history WHERE history.aid={reference}{restrict}),0)"));
    }
    match clauses.len() {
        0 => "0".into(),
        1 => clauses.remove(0),
        _ => format!("MAX({})", clauses.join(",")),
    }
}
fn paging_terms(q: &Query, args: &mut Vec<Sql>) -> String {
    let mut outer = Vec::new();
    if !q.search.is_empty() {
        if q.search.bytes().all(|b| b.is_ascii_digit()) {
            outer.push("listed.aid=?".into());
            args.push(arena::number(&q.search).map(Sql::Real).unwrap_or(Sql::Null));
        } else {
            let mut parameter = String::from("%");
            for ch in q.search.chars() {
                if matches!(ch, '\\' | '%' | '_') {
                    parameter.push('\\');
                }
                parameter.push(ch);
            }
            parameter.push('%');
            outer.push("listed.nickname LIKE ? ESCAPE '\\'".into());
            args.push(Sql::Text(parameter));
        }
    }
    if q.mode.is_some() || q.source.is_some() {
        outer.push("listed.profile_aid IS NOT NULL".into());
    }
    if let Some((score, aid)) = q.cursor {
        let col = q.sort.column();
        outer.push(format!(
            "(listed.{col}<? OR (listed.{col}=? AND listed.aid<?))"
        ));
        args.extend([Sql::Integer(score), Sql::Integer(score), Sql::Integer(aid)]);
    }
    if outer.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", outer.join(" AND "))
    }
}
pub(super) fn read(
    db: &Connection,
    q: &Query,
    now: i64,
    aids: Option<&[i64]>,
) -> rusqlite::Result<Value> {
    let mut search="occurred_at>=? AND occurred_at<? AND aid IS NOT NULL AND operation='player_search' AND outcome='success'".to_string();
    let mut profiles =
        "occurred_at>=? AND occurred_at<? AND aid IS NOT NULL AND operation='player_profile'"
            .to_string();
    let time = [Sql::Integer(now - q.period.window), Sql::Integer(now)];
    let mut args = time.to_vec();
    let mut profile_args = time.to_vec();
    if q.period.domain != "all" {
        args.push(Sql::Text(q.period.domain.into()));
        profile_args.push(Sql::Text(q.period.domain.into()));
        search.push_str(" AND host=?");
        profiles.push_str(" AND host=?");
    }
    if let Some(aids) = aids {
        let mut seen = HashSet::<i64>::new();
        let unique = aids
            .iter()
            .copied()
            .filter(|a| (1..=MAX_SAFE).contains(a) && seen.insert(*a))
            .take(MAX_IDS)
            .collect::<Vec<_>>();
        if unique.is_empty() {
            return Ok(json!({"accounts":[],"nextCursor":null}));
        }
        search.push_str(&format!(
            " AND aid IN ({})",
            vec!["?"; unique.len()].join(",")
        ));
        args.extend(unique.into_iter().map(Sql::Integer));
    }
    if let Some(mode) = &q.mode {
        profiles.push_str(" AND mode=?");
        profile_args.push(Sql::Text(mode.clone()));
    }
    if let Some(source) = &q.source {
        profiles.push_str(" AND source=?");
        profile_args.push(Sql::Text(source.clone()));
    }
    args.extend(profile_args);
    let snapshots = snapshot_counts(db, q.mode.as_deref(), "searched.aid", &mut args);
    let outside = paging_terms(q, &mut args);
    args.push(Sql::Integer(q.limit as i64 + 1));
    let column = q.sort.column();
    let mut stmt=db.prepare(&format!("WITH searched_events AS (
        SELECT aid,nickname,occurred_at,outcome,ROW_NUMBER() OVER(PARTITION BY aid ORDER BY occurred_at DESC,id DESC) AS rn
        FROM request_events WHERE {search}), searched AS (
        SELECT aid,MAX(CASE WHEN rn=1 THEN nickname END) AS nickname,
            COUNT(*) AS request_count,MAX(occurred_at) AS last_requested_at,
            SUM(CASE WHEN outcome='success' THEN 1 ELSE 0 END) AS success_count
        FROM searched_events GROUP BY aid), profiles AS (
        SELECT aid,GROUP_CONCAT(DISTINCT mode) AS modes,SUM(CASE WHEN force=1 THEN 1 ELSE 0 END) AS refresh_count,
            GROUP_CONCAT(DISTINCT source) AS sources FROM request_events WHERE {profiles} GROUP BY aid), listed AS (
        SELECT searched.aid,searched.nickname,searched.request_count,searched.last_requested_at,searched.success_count,
            profiles.aid AS profile_aid,profiles.modes,profiles.refresh_count,profiles.sources,{snapshots} AS snapshot_count
        FROM searched LEFT JOIN profiles ON profiles.aid=searched.aid)
        SELECT * FROM listed {outside} ORDER BY listed.{column} DESC,listed.aid DESC LIMIT ?"))?;
    let mut rows=stmt.query_map(params_from_iter(args),|r|{
        let texts=|key:&str|->rusqlite::Result<Vec<String>>{
            Ok(r.get::<_,Option<String>>(key)?.filter(|s|!s.is_empty()).map(|s|s.split(',').map(str::to_owned).collect()).unwrap_or_default())
        };
        let successes=r.get::<_,i64>("success_count")?;
        Ok(json!({"aid":r.get::<_,i64>("aid")?,"nickname":r.get::<_,Option<String>>("nickname")?,
            "modes":texts("modes")?,"requestCount":r.get::<_,i64>("request_count")?,
            "lastRequestedAt":r.get::<_,i64>("last_requested_at")?,"refreshCount":r.get::<_,Option<i64>>("refresh_count")?.unwrap_or(0),
            "sources":texts("sources")?,"snapshotCount":r.get::<_,i64>("snapshot_count")?,
            "outcomes":if successes>0{json!({"success":successes})}else{json!({})}}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    let cursor = if rows.len() > q.limit {
        rows.pop();
        rows.last().map(|row| {
            let json = json!([row[q.sort.key()], row["aid"]]);
            URL_SAFE_NO_PAD.encode(json.to_string())
        })
    } else {
        None
    };
    Ok(json!({"accounts":rows,"nextCursor":cursor}))
}
pub(crate) fn run() -> i32 {
    let args = std::env::args_os().skip(2).collect::<Vec<_>>();
    let query = args
        .first()
        .and_then(|v| v.to_str())
        .and_then(|v| Query::parse(Some(v)))
        .filter(|q| q.source.as_deref() != Some("suspicious"));
    let at = match args.get(1) {
        None => Some(now_ms()),
        Some(raw) => raw
            .to_str()
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|n| (1..=MAX_SAFE).contains(n)),
    };
    let Some((q, now)) = query.zip(at).filter(|_| args.len() <= 2) else {
        eprintln!("usage: tarkov-backend list-admin-accounts QUERY [GENERATED_AT]");
        return 2;
    };
    let path = configured_path(&["ADMIN_ANALYTICS_SQLITE_PATH"], "/data/admin-analytics.db");
    let history = configured_path(
        &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
        "/data/progression.db",
    );
    let result = (|| -> rusqlite::Result<Value> {
        let mut db = summary::connect(&path)?;
        let _ = summary::attach(&db, "p", &history);
        if columns(&db, "main", "request_events").is_empty() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let tx = db.transaction()?;
        let page = read(&tx, &q, now, None)?;
        tx.commit()?;
        Ok(page)
    })();
    match result {
        Ok(value) => {
            crate::log_json(&value);
            0
        }
        Err(error) => {
            eprintln!(
                "Stored admin accounts unavailable: {:?}",
                error.sqlite_error_code()
            );
            1
        }
    }
}
