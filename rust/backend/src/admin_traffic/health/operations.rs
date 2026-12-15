use super::{PHASES, PROBLEM, Window, optional};
use rusqlite::{Connection, Row, params_from_iter, types::Value as Sql};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn timing(
    db: &Connection,
    filter: &str,
    args: &[Sql],
    count: i64,
    column: &str,
) -> rusqlite::Result<[Option<f64>; 4]> {
    if count == 0 {
        return Ok([None; 4]);
    }
    let mut parameters = args.to_vec();
    parameters.extend([50, 95, 99].map(|p| Sql::Integer((count * p + 99) / 100)));
    db.query_row(
        &format!(
            "WITH ranked AS (SELECT {column} AS value,
      ROW_NUMBER() OVER(ORDER BY {column}) AS rn FROM request_events WHERE {filter})
        SELECT MAX(CASE WHEN rn=? THEN value END),MAX(CASE WHEN rn=? THEN value END),
          MAX(CASE WHEN rn=? THEN value END),MAX(value) FROM ranked"
        ),
        params_from_iter(parameters),
        |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]),
    )
}
fn phases(
    db: &Connection,
    r: &Row<'_>,
    filter: &str,
    args: &[Sql],
    category: &str,
) -> rusqlite::Result<Vec<Value>> {
    let mut out = Vec::new();
    for phase in PHASES {
        let col = format!("{phase}_ms");
        let n = r.get::<_, i64>(format!("{category}_{col}").as_str())?;
        if n > 0 {
            let [p50, p95, p99, _] = timing(
                db,
                &format!("{filter} AND {col} IS NOT NULL"),
                args,
                n,
                &col,
            )?;
            out.push(json!({"phase":phase,"samples":n,"p50Ms":p50,"p95Ms":p95,"p99Ms":p99}));
        }
    }
    Ok(out)
}
fn variants(db: &Connection, filter: &str, args: &[Sql]) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare(&format!(
        "SELECT source,cache,force,COUNT(*) AS n FROM request_events
        WHERE {filter} AND outcome='success' GROUP BY source,cache,force ORDER BY n DESC"
    ))?;
    stmt.query_map(params_from_iter(args), |r| {
        let source = r.get::<_, Option<String>>(0)?;
        let cache = r.get::<_, Option<String>>(1)?;
        let force = r.get::<_, Option<i64>>(2)?;
        let n = r.get::<_, i64>(3)?;
        let mut keys = args.to_vec();
        keys.extend([
            source.clone().map(Sql::Text).unwrap_or(Sql::Null),
            cache.clone().map(Sql::Text).unwrap_or(Sql::Null),
            force.map(Sql::Integer).unwrap_or(Sql::Null),
        ]);
        let [p50, p95, p99, _] = timing(
            db,
            &format!(
                "{filter} AND outcome='success' AND source IS ? AND cache IS ? AND force IS ?"
            ),
            &keys,
            n,
            "latency_ms",
        )?;
        Ok(
            json!({"source":source,"cache":cache,"force":force.map(|x|x==1),"requests":n,
            "p50Ms":p50,"p95Ms":p95,"p99Ms":p99}),
        )
    })?
    .collect()
}
pub(super) fn read(db: &Connection, w: Window, series: Vec<Value>) -> rusqlite::Result<Vec<Value>> {
    let mut by_key = BTreeMap::<(String, Option<String>), Vec<Value>>::new();
    for mut point in series {
        let fields = point.as_object_mut().ok_or(rusqlite::Error::InvalidQuery)?;
        let op = fields
            .remove("operation")
            .and_then(|v| v.as_str().map(str::to_owned))
            .ok_or(rusqlite::Error::InvalidQuery)?;
        let mode = fields
            .remove("mode")
            .and_then(|v| v.as_str().map(str::to_owned));
        by_key.entry((op, mode)).or_default().push(point);
    }
    let columns = PHASES
        .map(|phase| {
            format!(
                "COUNT(CASE WHEN outcome='success' THEN {phase}_ms END) AS success_{phase}_ms,
            COUNT(CASE WHEN {PROBLEM} THEN {phase}_ms END) AS failure_{phase}_ms"
            )
        })
        .join(",");
    let mut filters = "occurred_at>=? AND occurred_at<?".to_string();
    let mut args = vec![Sql::Integer(w.from()), Sql::Integer(w.now)];
    if w.query.domain != "all" {
        filters.push_str(" AND host=?");
        args.push(Sql::Text(w.query.domain.to_owned()));
    }
    let mut stmt=db.prepare(&format!("SELECT operation,mode,COUNT(*) AS requests,SUM(outcome='success') AS success,
       SUM(status>=500) AS server_errors,SUM(outcome='rate_limited' OR status=429) AS rate_limited,
       MAX(CASE WHEN outcome='success' THEN occurred_at END) AS last_success_at,
       MAX(CASE WHEN {PROBLEM} THEN occurred_at END) AS last_issue_at,{columns}
       FROM request_events WHERE {filters} GROUP BY operation,mode ORDER BY requests DESC,operation,mode"))?;
    stmt.query_map(params_from_iter(&args),|r|{
        let operation=r.get::<_,String>("operation")?;
        let mode=r.get::<_,Option<String>>("mode")?;
        let requests=r.get::<_,i64>("requests")?;
        let success=r.get::<_,i64>("success")?;
        let per_op=format!("{filters} AND operation=? AND mode IS ?");
        let mut bindings=args.clone();
        bindings.extend([Sql::Text(operation.clone()),mode.clone().map(Sql::Text).unwrap_or(Sql::Null)]);
        let success_filter=format!("{per_op} AND outcome='success'");
        let [p50,p95,p99,_]=timing(db,&success_filter,&bindings,success,"latency_ms")?;
        let [all_p50,all_p95,all_p99,all_max]=timing(db,&per_op,&bindings,requests,"latency_ms")?;
        let phase_results=phases(db,r,&success_filter,&bindings,"success")?;
        let failure_phases=phases(db,r,&format!("{per_op} AND {PROBLEM}"),&bindings,"failure")?;
        let variants=variants(db,&per_op,&bindings)?;
        let series=by_key.remove(&(operation.clone(),mode.clone())).unwrap_or_default();
        Ok(json!({"operation":operation,"mode":mode,"requests":requests,"success":success,
            "serverErrors":r.get::<_,i64>("server_errors")?,"rateLimited":r.get::<_,i64>("rate_limited")?,
            "p50Ms":p50,"p95Ms":p95,"p99Ms":p99,"lastSuccessAt":optional(r,"last_success_at")?,
            "lastIssueAt":optional(r,"last_issue_at")?,"variants":variants,"phases":phase_results,
            "failurePhases":failure_phases,"series":series,"allLatencyMs":{"p50":all_p50,"p95":all_p95,"p99":all_p99,"max":all_max}}))
    })?.collect()
}
