use super::{Window, summary};
use crate::{admin_health, tracked_pve_http::configured_path};
use rusqlite::{Connection, Row, params, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const PERCENTILES: &str = "MAX(n) AS samples,MAX(value) AS max,
  MAX(CASE WHEN rn=CAST((n*50+99)/100 AS INTEGER) THEN value END) AS p50,
  MAX(CASE WHEN rn=CAST((n*95+99)/100 AS INTEGER) THEN value END) AS p95,
  MAX(CASE WHEN rn=CAST((n*99+99)/100 AS INTEGER) THEN value END) AS p99";
type Metric = (String, Option<String>, String);
fn metric(r: &Row<'_>) -> rusqlite::Result<Metric> {
    Ok((r.get("path")?, r.get("endpoint")?, r.get("metric")?))
}
fn point(r: &Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"samples":r.get::<_,i64>("samples")?,"max":r.get::<_,f64>("max")?,
        "p50":r.get::<_,f64>("p50")?,"p95":r.get::<_,f64>("p95")?,"p99":r.get::<_,f64>("p99")?}),
    )
}
pub(super) fn browser(db: &Connection, w: Window) -> rusqlite::Result<Value> {
    let mut args = vec![Sql::Integer(w.from()), Sql::Integer(w.now)];
    let mut where_sql = "occurred_at>=? AND occurred_at<=?".to_string();
    if w.query.domain != "all" {
        where_sql.push_str(" AND host=?");
        args.push(Sql::Text(w.query.domain.to_owned()));
    }
    let present=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='browser_performance' AND type='table')",
        [],|r|r.get::<_,bool>(0))?;
    if !present {
        return Ok(json!({"available":true,"samples":0,"lastSampleAt":null,
        "from":w.from(),"to":w.now,"bucketMs":w.bucket(),"metrics":[]}));
    }
    let (n, last) = db.query_row(
        &format!("SELECT COUNT(*),MAX(occurred_at) FROM browser_performance WHERE {where_sql}"),
        params_from_iter(&args),
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)),
    )?;
    let groups = db
        .prepare(&format!(
            "WITH ranked AS (
        SELECT path,endpoint,metric,value,
          ROW_NUMBER() OVER (PARTITION BY path,endpoint,metric ORDER BY value) AS rn,
          COUNT(*) OVER (PARTITION BY path,endpoint,metric) AS n
        FROM browser_performance WHERE {where_sql})
        SELECT path,endpoint,metric,{PERCENTILES}
        FROM ranked GROUP BY path,endpoint,metric ORDER BY samples DESC LIMIT 150"
        ))?
        .query_map(params_from_iter(&args), |r| Ok((metric(r)?, point(r)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut series = BTreeMap::<Metric, Vec<Value>>::new();
    if !groups.is_empty() {
        let mut keys = Vec::new();
        for ((path, endpoint, metric), _) in &groups {
            keys.extend([
                Sql::Text(path.clone()),
                endpoint.clone().map(Sql::Text).unwrap_or(Sql::Null),
                Sql::Text(metric.clone()),
            ]);
        }
        let placeholders = vec!["(?,?,?)"; groups.len()].join(",");
        keys.extend([Sql::Integer(w.bucket()), Sql::Integer(w.bucket())]);
        keys.extend(args);
        let mut stmt=db.prepare(&format!("WITH selected(path,endpoint,metric) AS (VALUES {placeholders}), bucketed AS (
            SELECT b.path,b.endpoint,b.metric,b.value,CAST(b.occurred_at/? AS INTEGER)*? AS at
            FROM browser_performance b JOIN selected s ON b.path=s.path AND b.endpoint IS s.endpoint AND b.metric=s.metric
            WHERE {where_sql}
          ),ranked AS (SELECT *,ROW_NUMBER() OVER(PARTITION BY path,endpoint,metric,at ORDER BY value) AS rn,
            COUNT(*) OVER(PARTITION BY path,endpoint,metric,at) AS n FROM bucketed)
          SELECT path,endpoint,metric,at,{PERCENTILES} FROM ranked GROUP BY path,endpoint,metric,at ORDER BY at"))?;
        let mut rows = stmt.query(params_from_iter(keys))?;
        while let Some(row) = rows.next()? {
            let mut value = point(row)?;
            value["at"] = json!(row.get::<_, i64>("at")?);
            series.entry(metric(row)?).or_default().push(value);
        }
    }
    let metrics = groups
        .into_iter()
        .map(|(key, mut value)| {
            value["series"] = json!(series.remove(&key).unwrap_or_default());
            let (path, endpoint, metric) = key;
            value["path"] = json!(path);
            value["endpoint"] = json!(endpoint);
            value["metric"] = json!(metric);
            value
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"available":true,"samples":n,"lastSampleAt":last,"from":w.from(),"to":w.now,"bucketMs":w.bucket(),"metrics":metrics}),
    )
}
fn publication_states(now: i64) -> rusqlite::Result<Vec<Value>> {
    let flag = std::env::var("AVERAGE_PUBLICATIONS_ENABLED").unwrap_or_default();
    if flag == "false"
        || std::env::var_os("SQLITE_PATH").is_none_or(|v| v.is_empty())
        || (flag != "true" && std::env::var("NODE_ENV").as_deref() != Ok("production"))
    {
        return Ok(Vec::new());
    }
    let path = configured_path(
        &["AVERAGE_PUBLICATION_SQLITE_PATH"],
        "/data/average-publications.db",
    );
    let db = summary::connect(&path)?;
    let mut stmt = db.prepare(
        "SELECT s.scope,c.generation,c.generated_at,s.dirty_at,
      s.last_started_at,s.last_completed_at,s.last_duration_ms,s.last_error,COUNT(p.variant)
      FROM average_publication_state s LEFT JOIN average_publication_current c ON c.scope=s.scope
      LEFT JOIN average_publication_payloads p ON p.scope=c.scope AND p.generation=c.generation
      GROUP BY s.scope ORDER BY s.scope",
    )?;
    stmt.query_map(params![],|r|{
        let generated_at=r.get::<_,Option<i64>>(2)?;
        let dirty_at=r.get::<_,Option<i64>>(3)?;
        let started=r.get::<_,Option<i64>>(4)?;
        let completed=r.get::<_,Option<i64>>(5)?;
        let err=r.get::<_,Option<String>>(7)?;
        let status=if err.as_ref().is_some_and(|s|!s.is_empty()){"error"}
            else if started.is_some_and(|s|completed.is_none_or(|c|s>c)){"processing"}
            else if let Some(at)=generated_at{
                if dirty_at.is_some(){"dirty"}else if now.saturating_sub(at)>23_400_000{"stale"}else{"ready"}
            }else{"warming"};
        Ok(json!({"scope":r.get::<_,String>(0)?,"generation":r.get::<_,Option<i64>>(1)?,"generatedAt":generated_at,
            "dirtyAt":dirty_at,"lastStartedAt":started,"lastCompletedAt":completed,"lastDurationMs":r.get::<_,Option<i64>>(6)?,
            "lastError":err,"variants":r.get::<_,i64>(8)?,"status":status}))
    })?.collect()
}
pub(super) fn read(db: Option<&Connection>, w: Window) -> rusqlite::Result<Value> {
    Ok(json!({"browser":db.map(|db|browser(db,w)).transpose()?,
        "system":admin_health::report_system_metrics(w.now,w.query.window,w.bucket()),
        "averagePublications":publication_states(w.now).unwrap_or_default()}))
}
