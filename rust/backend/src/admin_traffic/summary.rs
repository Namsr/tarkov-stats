use super::{DAY, Query, Traffic, local};
use crate::{admin_access::respond, now_ms, tracked_pve_http::configured_path};
use axum::{
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

pub(super) struct Local {
    pub(super) health: Value,
    pub(super) freshness: Value,
    account_requests: i64,
    errors: i64,
}
fn iso(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .expect("date in supported range")
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub(super) fn period(query: Query) -> &'static str {
    match query.window {
        900_000 => "15m",
        DAY => "24h",
        x if x == 7 * DAY => "7d",
        x if x == 30 * DAY => "30d",
        _ => "90d",
    }
}
pub(super) fn bucket(query: Query) -> i64 {
    match period(query) {
        "15m" => 60_000,
        "24h" => 300_000,
        "7d" => 1_800_000,
        "30d" => 7_200_000,
        _ => 21_600_000,
    }
}
pub(super) fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    Ok(db)
}
pub(super) fn operations(
    db: &Connection,
    query: Query,
    from: i64,
    to: i64,
) -> rusqlite::Result<Local> {
    db.query_row("SELECT COUNT(*),
      COALESCE(SUM(operation='player_search' AND outcome='success' AND aid IS NOT NULL),0),
      COALESCE(SUM(outcome='success'),0),COALESCE(SUM(outcome='not_found' OR status=404),0),
      COALESCE(SUM(outcome='rate_limited' OR status=429),0),COALESCE(SUM(status>=500),0),
      COALESCE(SUM(outcome IN ('error','unavailable','rate_limited')),0),
      COALESCE(SUM(cache='hit'),0),COALESCE(SUM(cache='miss'),0),
      MAX(CASE WHEN outcome='success' THEN occurred_at END),MAX(occurred_at),
      MAX(CASE WHEN operation='player_profile' THEN occurred_at END)
      FROM request_events WHERE occurred_at>=?1 AND occurred_at<?2 AND operation!='risk_evaluation' AND (?3='all' OR host=?3)",
      params![from,to,query.domain],|r|{
        let n=|col|r.get::<_,i64>(col);
        let stamp=|col|r.get::<_,Option<i64>>(col);
        Ok(Local{
            account_requests:n(1)?,errors:n(6)?,
            freshness:json!({"lastEventAt":stamp(10)?,"lastProfileRequestAt":stamp(11)?}),
            health:json!({"requests":n(0)?,"success":n(2)?,"notFound":n(3)?,"rateLimited":n(4)?,
                "serverErrors":n(5)?,"cacheHits":n(7)?,"cacheMisses":n(8)?,"lastSuccessAt":stamp(9)?,
                "p50Ms":null,"p95Ms":null,"p99Ms":null,"status":"healthy","statusSinceAt":null,
                "activeIssueCount":0,"recentIssueCount":0,"operations":[],"issues":[],"series":[],"bucketMs":bucket(query),"slowRequests":[]}),
        })
      })
}
const MARKED:&str="WITH ordered AS (
  SELECT occurred_at,host,path,visitor_id,referrer_host,LAG(occurred_at) OVER(PARTITION BY visitor_id ORDER BY occurred_at) AS prev
  FROM page_views WHERE occurred_at>=?1-1800000 AND occurred_at<?2 AND (?3='all' OR host=?3)
), marked AS (
  SELECT occurred_at,host,path,visitor_id,referrer_host,CASE WHEN prev IS NULL OR occurred_at-prev>1800000
    THEN 1 ELSE 0 END AS is_new FROM ordered WHERE occurred_at>=?1
)";
fn pageviews(
    db: &Connection,
    query: Query,
    from: i64,
    to: i64,
    details: bool,
) -> rusqlite::Result<Value> {
    let parameters = params![from, to, query.domain];
    let (pageviews, visits, visitors) = db.query_row(
        &format!(
            "{MARKED}
      SELECT COUNT(*),COALESCE(SUM(is_new),0),COUNT(DISTINCT visitor_id) FROM marked"
        ),
        parameters,
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        },
    )?;
    let mut series = Vec::new();
    let mut pages = Vec::new();
    let mut referrers = Vec::new();
    if details {
        let mut stmt = db.prepare_cached(&format!(
            "{MARKED}
          SELECT CAST(occurred_at/?4 AS INTEGER)*?4 AS bucket,host,COUNT(*),COALESCE(SUM(is_new),0)
          FROM marked GROUP BY bucket,host ORDER BY bucket"
        ))?;
        let mut rows = stmt.query(params![from, to, query.domain, bucket(query)])?;
        let mut buckets = BTreeMap::<i64, serde_json::Map<String, Value>>::new();
        while let Some(r) = rows.next()? {
            let at = r.get::<_, i64>(0)?;
            let domain = r
                .get::<_, Option<String>>(1)?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "(unknown)".into());
            buckets.entry(at).or_default().insert(
                domain,
                json!({"pageviews":r.get::<_,i64>(2)?,"visits":r.get::<_,i64>(3)?}),
            );
        }
        series = buckets
            .into_iter()
            .map(|(at, domains)| json!({"at":iso(at),"domains":domains}))
            .collect();
        let grouped = |by, condition| -> rusqlite::Result<Vec<Value>> {
            let mut query_group = db.prepare_cached(&format!(
                "{MARKED}
              SELECT {by},COUNT(*) AS pageviews,COUNT(DISTINCT visitor_id) FROM marked {condition}
              GROUP BY {by} ORDER BY pageviews DESC,{by} LIMIT 10"
            ))?;
            query_group.query_map(parameters,|row|{
                let key=row.get::<_,Option<String>>(0)?.unwrap_or_else(||"null".into());
                Ok(json!({"key":key,"pageviews":row.get::<_,i64>(1)?,"visitors":row.get::<_,i64>(2)?}))
            })?.collect()
        };
        pages = grouped("path", "")?;
        referrers = grouped("referrer_host", "WHERE referrer_host IS NOT NULL")?;
    }
    Ok(
        json!({"available":true,"visits":visits,"pageviews":pageviews,"visitors":visitors,"series":series,"pages":pages,"referrers":referrers}),
    )
}
pub(super) fn attach(db: &Connection, alias: &str, path: &Path) -> rusqlite::Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    let absolute = std::path::absolute(path).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let mut uri = url::Url::from_file_path(absolute).map_err(|_| rusqlite::Error::InvalidQuery)?;
    uri.query_pairs_mut().append_pair("mode", "ro");
    db.execute(&format!("ATTACH DATABASE ?1 AS {alias}"), [uri.as_str()])?;
    Ok(true)
}
fn exists(db: &Connection, alias: &str, name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM {alias}.sqlite_schema WHERE type='table' AND name=?1)"
        ),
        [name],
        |r| r.get(0),
    )
}
fn suspicious(path: &Path) -> rusqlite::Result<Value> {
    let db = connect(path)?;
    let bans = configured_path(&["BANS_SQLITE_PATH", "BANS_DB_PATH"], "/data/bans.db");
    let progression = configured_path(
        &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
        "/data/progression.db",
    );
    let reports = configured_path(&["REPORTS_SQLITE_PATH"], "/data/community-reports.db");
    let has_bans = attach(&db, "b", &bans)?;
    let has_progression = attach(&db, "p", &progression)?;
    let has_reports = attach(&db, "r", &reports)?;
    let accounts = if has_bans && exists(&db, "b", "banned_accounts")? {
        "SELECT aid FROM b.banned_accounts"
    } else {
        "SELECT NULL AS aid WHERE 0"
    };
    let confirmations = if has_bans && exists(&db, "b", "ban_confirmations")? {
        "SELECT aid FROM b.ban_confirmations"
    } else {
        "SELECT NULL AS aid WHERE 0"
    };
    let upstream = if has_progression && exists(&db, "p", "upstream_ban_confirmations")? {
        "SELECT aid FROM p.upstream_ban_confirmations"
    } else {
        "SELECT NULL AS aid WHERE 0"
    };
    let reporters = if has_reports && exists(&db, "r", "suspect_reports")? {
        "SELECT aid FROM r.suspect_reports"
    } else {
        "SELECT NULL AS aid WHERE 0"
    };
    let sql=format!("WITH flagged AS (SELECT aid FROM risk_evaluations WHERE mode!='arena' AND score>=20
      UNION {accounts} UNION {upstream} UNION {reporters}),
      banned AS ({accounts} UNION {upstream} UNION {confirmations}),
      community AS ({reporters}), ranked AS (SELECT v.aid,v.tier,ROW_NUMBER() OVER(PARTITION BY v.aid
      ORDER BY v.score DESC,v.evaluated_at DESC,v.mode,v.cycle_id) AS rank
      FROM risk_evaluations v JOIN flagged f ON f.aid=v.aid WHERE v.mode!='arena')
      SELECT COUNT(*),COALESCE(SUM(COALESCE(w.status,'new')='new'),0),
       COALESCE(SUM(v.tier='high'),0),COALESCE(SUM(v.tier='severe'),0),
       COALESCE(SUM(EXISTS(SELECT 1 FROM community c WHERE c.aid=f.aid)),0),
       COALESCE(SUM(EXISTS(SELECT 1 FROM banned b WHERE b.aid=f.aid)),0)
       FROM flagged f LEFT JOIN ranked v ON v.aid=f.aid AND v.rank=1
       LEFT JOIN admin_reviews w ON w.aid=f.aid WHERE f.aid BETWEEN 1 AND 9007199254740991");
    db.query_row(&sql, [], |r| {
        let n = |index| r.get::<_, i64>(index);
        Ok(
            json!({"suspicious":n(0)?,"new":n(1)?,"high":n(2)?,"severe":n(3)?,
          "communityReported":n(4)?,"confirmedBanned":n(5)?}),
        )
    })
}
struct SummaryLocal {
    current: Option<Local>,
    previous: Option<Local>,
    own: Value,
    previous_own: Value,
    suspicious: Value,
    auth: Value,
    audience: Value,
    available: bool,
}
impl SummaryLocal {
    fn read(path: &Path, query: Query, from: i64, to: i64) -> Self {
        let mut local = Self {
            current: None,
            previous: None,
            own: Value::Null,
            previous_own: Value::Null,
            suspicious: suspicious(path).unwrap_or_default(),
            auth: Value::Null,
            audience: Value::Null,
            available: false,
        };
        let Ok(mut db) = connect(path) else {
            return local;
        };
        let Ok(tx) = db.transaction() else {
            return local;
        };
        local.available = exists(&tx, "main", "request_events").unwrap_or(false);
        if let Ok(overview) = local::read_without_engagement(&tx, query, from, to) {
            local.auth = overview.auth;
            local.audience = overview.audience;
        }
        if query.window <= 7 * DAY {
            local.current = operations(&tx, query, from, to).ok();
            local.previous = operations(&tx, query, from - query.window, from).ok();
            local.own = pageviews(&tx, query, from, to, true).unwrap_or_default();
            local.previous_own =
                pageviews(&tx, query, from - query.window, from, false).unwrap_or_default();
        }
        local
    }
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
    let Some(query) = Query::read(raw.as_deref()) else {
        return respond(StatusCode::BAD_REQUEST, json!({"error":"invalid_query"}));
    };
    let from = now - query.window;
    let pending = state.pending.clone();
    let Ok(permit) = pending.try_acquire_owned() else {
        return respond(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"admin_summary_unavailable"}),
        );
    };
    let permit = Arc::new(permit);
    let sqlite = permit.clone();
    let path = state.path.clone();
    let local = tokio::task::spawn_blocking(move || {
        let _permit = sqlite;
        SummaryLocal::read(&path, query, from, now)
    });
    let (traffic, previous, stored) = tokio::join!(
        state.cloud.read(query, from, now),
        state.cloud.read(query, from - query.window, from),
        tokio::time::timeout(Duration::from_secs(2), local)
    );
    drop(permit);
    let local = stored.ok().and_then(Result::ok);
    let metrics = |cloud: &Value, local: Option<&Local>, suspicious: Option<&Value>| {
        json!({
            "visits":cloud["visits"],"pageviews":cloud["pageviews"],
            "accountRequests":local.map(|v|v.account_requests),"errors":local.map(|v|v.errors),
            "newSuspicious":suspicious.and_then(|v|v["new"].as_i64()).unwrap_or(0),
            "severeRisk":suspicious.and_then(|v|v["severe"].as_i64()).unwrap_or(0),
        })
    };
    let current = local.as_ref().and_then(|v| v.current.as_ref());
    let mut cloud = json!({"available":traffic["available"],"sampled":traffic["sampled"],"from":traffic["from"],"to":traffic["to"]});
    if let Some(reason) = traffic.get("reason") {
        cloud["reason"] = reason.clone();
    }
    let mut body = json!({"generatedAt":now,"period":period(query),"domain":query.domain,
        "metrics":metrics(&traffic,current,local.as_ref().map(|v|&v.suspicious)),
        "previous":metrics(&previous,local.as_ref().and_then(|v|v.previous.as_ref()),None),
        "series":traffic["series"],"health":current.map(|v|&v.health),"freshness":current.map(|v|&v.freshness),
        "storageAvailable":local.as_ref().is_some_and(|v|v.available),"traffic":cloud});
    if let Some(local) = local {
        body["own"] = local.own;
        body["previousOwn"] = local.previous_own;
        body["auth"] = local.auth;
        body["audience"] = local.audience;
        body["suspicious"] = local.suspicious;
    } else {
        for key in ["own", "previousOwn", "auth", "audience", "suspicious"] {
            body[key] = Value::Null;
        }
    }
    respond(StatusCode::OK, body)
}
