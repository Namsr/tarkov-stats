use super::{DAY, Query};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Duration};

const SESSION_GAP: i64 = 30 * 60_000;
pub(super) struct Audience {
    pub engagement: Value,
    pub auth: Value,
    pub audience: Value,
}

fn day(at: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(at)
        .expect("system time in supported range")
        .format("%Y-%m-%d")
        .to_string()
}
fn utc_growth(rows: BTreeMap<String, i64>, from: i64, now: i64) -> Value {
    let first = day(from);
    let mut total: i64 = rows.range(..first).map(|(_, count)| *count).sum();
    let mut values = Vec::new();
    for time in from.div_euclid(DAY)..=now.div_euclid(DAY) {
        let day = day(time * DAY);
        let added = rows.get(&day).copied().unwrap_or(0);
        total += added;
        values.push(json!({"day":day,"added":added,"total":total}));
    }
    json!({"total":total,"series":values})
}
fn growth(
    conn: &Connection,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
    from: i64,
    now: i64,
) -> rusqlite::Result<Value> {
    let mut stmt = conn.prepare(sql)?;
    let values = stmt
        .query_map(args, |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<BTreeMap<String, i64>>>()?;
    Ok(utc_growth(values, from, now))
}

pub(super) fn read(path: &Path, query: Query, from: i64, now: i64) -> rusqlite::Result<Audience> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction()?;
    let value = read_parts(&tx, query, from, now, true)?;
    tx.commit()?;
    Ok(value)
}
pub(super) fn read_without_engagement(
    db: &Connection,
    query: Query,
    from: i64,
    now: i64,
) -> rusqlite::Result<Audience> {
    read_parts(db, query, from, now, false)
}
fn read_parts(
    tx: &Connection,
    query: Query,
    from: i64,
    now: i64,
    engagement_enabled: bool,
) -> rusqlite::Result<Audience> {
    let start_day = day(from);
    let end_day = day(now);
    let auth = tx.query_row(
        "SELECT COUNT(DISTINCT subject_hash),
        COUNT(DISTINCT CASE WHEN sign_ins>0 THEN subject_hash END), COALESCE(SUM(sign_ins),0)
        FROM auth_activity_daily WHERE day>=?1 AND day<=?2",
        params![start_day, end_day],
        |row| {
            Ok(
                json!({"activeUsers":row.get::<_,i64>(0)?,"signInUsers":row.get::<_,i64>(1)?,
            "signIns":row.get::<_,i64>(2)?,"fromDay":start_day,"toDay":end_day}),
            )
        },
    )?;
    let engagement = if !engagement_enabled || query.window > 7 * DAY {
        Value::Null
    } else {
        tx.query_row("WITH ordered AS (SELECT visitor_id,occurred_at,
            LAG(occurred_at) OVER (PARTITION BY visitor_id ORDER BY occurred_at) AS prev
            FROM page_views WHERE occurred_at>=?1-?2 AND occurred_at<?3 AND (?4='all' OR host=?4)),
        active AS (SELECT visitor_id,SUM(CASE WHEN prev IS NULL OR occurred_at-prev>?2 THEN 1 ELSE 0 END)
            + MAX(CASE WHEN prev<?1 AND occurred_at-prev<=?2 THEN 1 ELSE 0 END) AS sessions
            FROM ordered WHERE occurred_at>=?1 GROUP BY visitor_id),
        classified AS (SELECT sessions,
            EXISTS(SELECT 1 FROM audience_visitors h WHERE h.visitor_id=a.visitor_id
                AND COALESCE(first_at,CAST(strftime('%s',first_day) AS INTEGER)*1000)<?1
                AND (?4='all' OR host=?4))
            OR EXISTS(SELECT 1 FROM page_views p WHERE p.visitor_id=a.visitor_id AND occurred_at<?1
                AND (?4='all' OR host=?4)) AS is_returning,
            (SELECT COUNT(DISTINCT strftime('%Y-%m-%d',occurred_at/1000.0,'unixepoch','+3 hours'))
             FROM page_views p WHERE p.visitor_id=a.visitor_id AND occurred_at>=?5 AND occurred_at<?3
                AND (?4='all' OR host=?4))>=3 AS regular FROM active a)
        SELECT COUNT(*),COALESCE(SUM(is_returning),0),COALESCE(SUM(sessions>=2),0),
            COALESCE(SUM(regular),0) FROM classified",params![from,SESSION_GAP,now,query.domain,now-14*DAY], |r| {
            let visitors: i64 = r.get(0)?;
            let returning: i64 = r.get(1)?;
            Ok(json!({"visitors":visitors,"newVisitors":visitors-returning,"returningVisitors":returning,
                "repeatVisitors":r.get::<_,i64>(2)?,"regularVisitors":r.get::<_,i64>(3)?}))
        })?
    };
    let users = growth(
        tx,
        "SELECT first_day,COUNT(*) FROM auth_users WHERE first_day<=?1
        GROUP BY first_day",
        &[&end_day],
        from,
        now,
    )?;
    let visitors = growth(
        tx,
        "SELECT first_day,COUNT(*) FROM (SELECT visitor_id,MIN(first_day) AS first_day
        FROM audience_visitors WHERE (?1='all' OR host=?1) GROUP BY visitor_id) WHERE first_day<=?2
        GROUP BY first_day",
        &[&query.domain, &end_day],
        from,
        now,
    )?;
    Ok(Audience {
        engagement,
        auth,
        audience: json!({"users":users,"visitors":visitors}),
    })
}
