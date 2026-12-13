//! Read-only latency series and actionable failures used by the private report.
//! Risk evaluation is a background operation: keep it in grouped views and
//! slow samples, but not in the primary site signal or total latency.
mod job;
mod operations;
mod runtime;
pub(crate) use job::router;
mod sources;
use super::{Query, summary};
use crate::{now_ms, tracked_pve_http::configured_path};
use rusqlite::{Connection, Row, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const PROBLEM: &str = "(outcome IN ('error','unavailable','rate_limited') OR status>=500)";
const NOT_RISK: &str = "operation!='risk_evaluation'";
const DIAGNOSTIC_AID: &str = "CASE WHEN operation='player_profile' THEN aid ELSE NULL END";
const STAGE:&str="COALESCE(failure_stage,CASE WHEN storage='unavailable' THEN 'storage'
    WHEN outcome='rate_limited' OR status=429 THEN 'rate_limit' WHEN source='upstream' THEN 'upstream'
    WHEN outcome='unavailable' THEN 'dependency' ELSE 'application' END)";
const CODE: &str = "COALESCE(error_code,operation||'_'||outcome||'_'||status)";
const ISSUE_WINDOW: i64 = 900_000;
pub(super) const PHASES: [&str; 18] = [
    "profile",
    "baseline",
    "metadata",
    "mastery",
    "cohort",
    "risk",
    "store_read",
    "store_write",
    "averages",
    "queue",
    "achievements",
    "store_open",
    "worker",
    "seasonal",
    "levels",
    "parse",
    "bucket_aggregate",
    "range_bounds",
];

#[derive(Clone, Copy)]
pub(super) struct Window {
    pub query: Query,
    pub now: i64,
}
impl Window {
    pub fn from(self) -> i64 {
        self.now - self.query.window
    }
    pub fn bucket(self) -> i64 {
        summary::bucket(self.query)
    }
}
fn optional(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<f64>> {
    row.get(column)
}
fn select_points(db: &Connection, w: Window, grouped: bool) -> rusqlite::Result<Vec<Value>> {
    let key = if grouped { "operation,mode," } else { "" };
    let scope = if grouped { "1" } else { NOT_RISK };
    let mut stmt=db.prepare(&format!("WITH points AS (
        SELECT {key} CAST(occurred_at/?4 AS INTEGER)*?4 AS at,latency_ms,outcome,status
        FROM request_events WHERE occurred_at>=?1 AND occurred_at<?2 AND (?3='all' OR host=?3) AND {scope}
      ), ranked AS (
        SELECT {key} at,latency_ms,outcome,status,ROW_NUMBER() OVER (PARTITION BY {key} at
          ORDER BY CASE WHEN outcome='success' THEN 0 ELSE 1 END,latency_ms) AS rank,
          COUNT(*) OVER (PARTITION BY {key} at) AS n,
          SUM(outcome='success') OVER (PARTITION BY {key} at) AS success
        FROM points)
      SELECT {key} at,MAX(n) AS requests,SUM({PROBLEM}) AS problems,
        MAX(CASE WHEN outcome='success' AND rank=CAST((success*50+99)/100 AS INTEGER) THEN latency_ms END) AS p50,
        MAX(CASE WHEN outcome='success' AND rank=CAST((success*95+99)/100 AS INTEGER) THEN latency_ms END) AS p95,
        MAX(CASE WHEN outcome='success' AND rank=CAST((success*99+99)/100 AS INTEGER) THEN latency_ms END) AS p99,
        MAX(CASE WHEN outcome='success' AND rank=CAST((success*999+999)/1000 AS INTEGER) THEN latency_ms END) AS p999,
        MAX(latency_ms) AS max
      FROM ranked GROUP BY {key} at ORDER BY at"))?;
    stmt.query_map(params![w.from(),w.now,w.query.domain,w.bucket()],|r|{
        let mut point=json!({"at":r.get::<_,i64>("at")?,"requests":r.get::<_,i64>("requests")?,
            "problems":r.get::<_,i64>("problems")?,"p50Ms":optional(r,"p50")?,"p95Ms":optional(r,"p95")?,
            "p99Ms":optional(r,"p99")?,"p999Ms":optional(r,"p999")?,"maxMs":optional(r,"max")?});
        if grouped{
            point["operation"]=json!(r.get::<_,String>("operation")?);
            point["mode"]=json!(r.get::<_,Option<String>>("mode")?);
        }
        Ok(point)
    })?.collect()
}
fn issues(db: &Connection, w: Window) -> rusqlite::Result<Vec<Value>> {
    let cutoff = w.now - ISSUE_WINDOW;
    let mut stmt=db.prepare(&format!("SELECT operation,mode,{DIAGNOSTIC_AID} AS diagnostic_aid,
        {STAGE} AS stage,{CODE} AS code,status,COUNT(*) AS n,SUM(occurred_at>=?4) AS active_count,
        MIN(occurred_at) AS first_seen,MAX(occurred_at) AS last_seen,MAX(latency_ms) AS max
      FROM request_events WHERE occurred_at>=?1 AND occurred_at<?2 AND (?3='all' OR host=?3) AND {NOT_RISK} AND {PROBLEM}
      GROUP BY operation,mode,{DIAGNOSTIC_AID},stage,code,status ORDER BY last_seen DESC LIMIT 50"))?;
    stmt.query_map(params![w.from(),w.now,w.query.domain,cutoff],|r|{
        let stage=r.get::<_,String>("stage")?;
        let status=r.get::<_,i64>("status")?;
        let latest=r.get::<_,i64>("last_seen")?;
        Ok(json!({"operation":r.get::<_,String>("operation")?,"mode":r.get::<_,Option<String>>("mode")?,
          "aid":r.get::<_,Option<i64>>("diagnostic_aid")?,"stage":stage,"code":r.get::<_,String>("code")?,
          "status":status,"count":r.get::<_,i64>("n")?,"activeCount":r.get::<_,i64>("active_count")?,
          "firstSeenAt":r.get::<_,i64>("first_seen")?,"lastSeenAt":latest,"maxLatencyMs":optional(r,"max")?,
          "active":latest>=cutoff,"severity":if status>=500||matches!(stage.as_str(),"storage"|"application"){"critical"}else{"warning"}}))
    })?.collect()
}
fn slow(db: &Connection, w: Window) -> rusqlite::Result<Vec<Value>> {
    let phase_cols = PHASES.map(|s| format!("{s}_ms")).join(",");
    let mut stmt = db.prepare(&format!(
        "SELECT occurred_at,operation,mode,aid,request_id,outcome,status,
      latency_ms,source,cache,failure_stage,error_code,{phase_cols}
      FROM request_events WHERE occurred_at>=?1 AND occurred_at<?2 AND (?3='all' OR host=?3)
        AND (latency_ms>=1000 OR {PROBLEM}) ORDER BY latency_ms DESC,occurred_at DESC LIMIT 30"
    ))?;
    stmt.query_map(params![w.from(),w.now,w.query.domain],|r|{
        let mut phases=BTreeMap::new();
        for phase in PHASES{
            if let Some(value)=optional(r,&format!("{phase}_ms"))?{phases.insert(phase,value);}
        }
        let text=|col|r.get::<_,Option<String>>(col);
        Ok(json!({"at":r.get::<_,i64>("occurred_at")?,"operation":text("operation")?,"mode":text("mode")?,
          "aid":r.get::<_,Option<i64>>("aid")?,"requestId":text("request_id")?,"outcome":text("outcome")?,
          "status":r.get::<_,i64>("status")?,"latencyMs":optional(r,"latency_ms")?,"source":text("source")?,
          "cache":text("cache")?,"stage":text("failure_stage")?,"code":text("error_code")?,"phases":phases}))
    })?.collect()
}
fn signal(db: &Connection, w: Window) -> rusqlite::Result<(i64, i64, Option<i64>)> {
    db.query_row(&format!("SELECT COUNT(*),COALESCE(SUM(status>=500 OR {STAGE} IN ('storage','application')),0),MIN(occurred_at)
        FROM request_events WHERE occurred_at>=?1 AND occurred_at<?2 AND (?3='all' OR host=?3) AND {NOT_RISK} AND {PROBLEM}"),
        params![w.now-ISSUE_WINDOW,w.now,w.query.domain],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))
}
fn global_percentiles(db: &Connection, w: Window) -> rusqlite::Result<[Option<f64>; 3]> {
    db.query_row(&format!("WITH ranked AS (
       SELECT latency_ms,ROW_NUMBER() OVER(ORDER BY latency_ms) AS rank,COUNT(*) OVER() AS n
       FROM request_events WHERE occurred_at>=?1 AND occurred_at<?2 AND (?3='all' OR host=?3) AND {NOT_RISK} AND outcome='success')
       SELECT MAX(CASE WHEN rank=CAST((n*50+99)/100 AS INTEGER) THEN latency_ms END),
       MAX(CASE WHEN rank=CAST((n*95+99)/100 AS INTEGER) THEN latency_ms END),
       MAX(CASE WHEN rank=CAST((n*99+99)/100 AS INTEGER) THEN latency_ms END) FROM ranked"),
       params![w.from(),w.now,w.query.domain],|r|Ok([r.get(0)?,r.get(1)?,r.get(2)?]))
}
fn read(db: &Connection, w: Window) -> rusqlite::Result<Value> {
    let issues = issues(db, w)?;
    let [p50, p95, p99] = global_percentiles(db, w)?;
    let (active, critical, since) = signal(db, w)?;
    Ok(
        json!({"bucketMs":w.bucket(),"p50Ms":p50,"p95Ms":p95,"p99Ms":p99,
        "status":if critical>0{"incident"}else if active>0{"degraded"}else{"healthy"},
        "statusSinceAt":since,"activeIssueCount":active,
        "recentIssueCount":issues.iter().filter_map(|row|row["count"].as_i64()).sum::<i64>(),
        "issues":issues,"slowRequests":slow(db,w)?,"series":select_points(db,w,false)?,
        "operations":operations::read(db,w,select_points(db,w,true)?)?}),
    )
}
pub(crate) fn run() -> i32 {
    let args = std::env::args().skip(2).collect::<Vec<_>>();
    let Some(q) = Query::read(args.first().map(String::as_str)) else {
        eprintln!("read-admin-health-diagnostics QUERY [GENERATED_AT]");
        return 2;
    };
    let now = if let Some(value) = args.get(1) {
        let Some(now) = value
            .parse::<i64>()
            .ok()
            .filter(|n| (0..8_640_000_000_000_000).contains(n))
        else {
            eprintln!("invalid generated time");
            return 2;
        };
        now
    } else {
        now_ms()
    };
    let path = configured_path(&["ADMIN_ANALYTICS_SQLITE_PATH"], "/data/admin-analytics.db");
    let result = (|| {
        let mut db = summary::connect(&path)?;
        let tx = db.transaction()?;
        let window = Window { query: q, now };
        let mut data = read(&tx, window)?;
        data["sources"] = sources::read(Some(&tx), window)?;
        tx.commit()?;
        Ok::<_, rusqlite::Error>(data)
    })();
    match result {
        Ok(data) => {
            println!("{data}");
            0
        }
        Err(_) => {
            eprintln!("admin health diagnostics unavailable");
            1
        }
    }
}
