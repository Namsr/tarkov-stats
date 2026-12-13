use super::{ContextState, MAX_MATCH, linked_aids, names, open, roster};
use crate::{
    auth_me::session_subject, axis_access::can_moderate, axis_review_names, showcase_admin::private,
};
use axum::{
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use rusqlite::{Connection, params_from_iter};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::{sync::Arc, time::Duration};

const MAX_JSON: i64 = 256 * 1024;
type Reply = (StatusCode, Value);
type Read = Result<Reply, Box<dyn std::error::Error>>;
type Submissions = HashMap<i64, Vec<Value>>;
type Archives = HashMap<i64, Value>;
type Recorded = HashMap<i64, HashSet<String>>;

fn error(status: StatusCode, text: &str) -> Reply {
    (status, json!({"error":text}))
}
fn unavailable() -> Reply {
    error(StatusCode::SERVICE_UNAVAILABLE, "match_review_unavailable")
}
fn ids(values: &str) -> Option<Vec<i64>> {
    let pairs = url::form_urlencoded::parse(values.as_bytes()).collect::<Vec<_>>();
    let params = if let Some((_, raw)) = pairs.iter().find(|(k, _)| k == "matches") {
        raw.split(',').collect::<Vec<_>>()
    } else {
        pairs
            .iter()
            .filter(|(k, _)| k == "match")
            .map(|(_, raw)| raw.as_ref())
            .collect()
    };
    if !(1..=25).contains(&params.len()) {
        return None;
    }
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for raw in params {
        let number = crate::arena::number(raw)
            .filter(|n| n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n))?
            as i64;
        if seen.insert(number) {
            result.push(number);
        }
    }
    Some(result)
}
fn parse(raw: String) -> rusqlite::Result<Value> {
    serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)
}
fn sub_rows(db: &Connection, ids: &[i64], slots: &str) -> rusqlite::Result<Submissions> {
    // Metadata only; raw screenshots are served by the separate protected image endpoint.
    let bound = |field: &str| {
        format!("CASE WHEN length(CAST({field} AS BLOB))<={MAX_JSON} THEN {field} END")
    };
    let sql=format!("SELECT s.match_number,s.photo_revision,{},{},{},{},
       {},s.google_sub,s.uploaded_at,{},n.name_rows IS NOT NULL,s.round_conflict IS NOT NULL
       FROM axis_match_submissions s LEFT JOIN axis_match_submission_name_rows n
       ON n.match_number=s.match_number AND n.photo_revision=s.photo_revision
       WHERE s.match_number IN ({slots}) ORDER BY s.match_number,s.uploaded_at DESC,s.photo_revision DESC LIMIT 2001",
       bound("s.recognized_names"),bound("s.unmatched_names"),bound("s.missing_discord_ids"),
       bound("s.conflicts"),bound("s.round_conflict"),bound("n.name_rows"));
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(ids))?;
    let mut result = HashMap::<i64, Vec<Value>>::new();
    let mut bytes = 0_usize;
    let mut count = 0_usize;
    while let Some(row) = rows.next()? {
        count += 1;
        if count > 2000 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let number = row.get(0)?;
        let parse_json = |i| {
            let string = row.get::<_, String>(i)?;
            let len = string.len();
            Ok::<_, rusqlite::Error>((parse(string)?, len))
        };
        let (names, n) = parse_json(2)?;
        let (unmatched, u) = parse_json(3)?;
        let (missing, m) = parse_json(4)?;
        let (conflicts, c) = parse_json(5)?;
        let (round, r) = if row.get(11)? {
            parse_json(6)?
        } else {
            (Value::Null, 0)
        };
        let (name_rows, s) = if row.get(10)? {
            parse_json(9)?
        } else {
            (Value::Null, 0)
        };
        if !name_rows.is_null() {
            axis_review_names::validate_rows(&name_rows)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
        }
        bytes = bytes.saturating_add(n + u + m + c + r + s);
        if bytes > 16 * 1024 * 1024 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        result.entry(number).or_default().push(json!({
            "matchNumber":number,"photoRevision":row.get::<_,String>(1)?,"recognizedNames":names,
            "unmatchedNames":unmatched,"missingDiscordIds":missing,"nameRows":name_rows,
            "conflicts":conflicts,"roundConflict":round,"uploadedBy":row.get::<_,String>(7)?,"uploadedAt":row.get::<_,i64>(8)?,
        }));
    }
    Ok(result)
}
fn archive_rows(db: &Connection, ids: &[i64], slots: &str) -> rusqlite::Result<Archives> {
    db.prepare(&format!(
        "SELECT number,CASE WHEN length(CAST(payload AS BLOB))<={MAX_MATCH} THEN payload END
       FROM axis_archive_matches WHERE number IN ({slots})"
    ))?
    .query_map(params_from_iter(ids), |row| {
        Ok((row.get(0)?, parse(row.get(1)?)?))
    })?
    .collect()
}
fn recorded(db: &Connection, ids: &[i64], slots: &str) -> rusqlite::Result<Recorded> {
    let mut result = HashMap::<i64, HashSet<String>>::new();
    let mut statement = db.prepare(&format!(
        "SELECT match_number,discord_id FROM axis_match_kda WHERE match_number IN ({slots})"
    ))?;
    let mut rows = statement.query(params_from_iter(ids))?;
    while let Some(row) = rows.next()? {
        result.entry(row.get(0)?).or_default().insert(row.get(1)?);
    }
    Ok(result)
}
#[derive(Deserialize)]
struct MatchPlayer<'a> {
    id: &'a str,
    name: &'a str,
}
fn members(payload: &Value) -> Result<Vec<MatchPlayer<'_>>, Box<dyn std::error::Error>> {
    let teams = payload["teams"].as_array().ok_or("invalid match teams")?;
    let mut result = Vec::new();
    for team in teams {
        for player in team["players"].as_array().ok_or("invalid match players")? {
            result.push(MatchPlayer::deserialize(player)?);
        }
    }
    Ok(result)
}
fn build(
    number: i64,
    payload: &Value,
    mut subs: Vec<Value>,
    primary: Option<String>,
    recorded: Option<&HashSet<String>>,
) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let entries = members(payload)?;
    let missing = entries
        .iter()
        .filter(|p| !recorded.is_some_and(|ids| ids.contains(p.id)))
        .collect::<Vec<_>>();
    let missing_ids = missing.iter().map(|p| p.id).collect::<Vec<_>>();
    if let Some(revision) = primary.filter(|id| !id.is_empty())
        && !subs.iter().any(|entry| entry["photoRevision"] == revision)
    {
        subs.push(json!({"matchNumber":number,"photoRevision":revision,"recognizedNames":[],"unmatchedNames":[],
            "missingDiscordIds":missing_ids,"uploadedBy":"legacy","uploadedAt":0,"conflicts":[],"roundConflict":null}));
    }
    let Some(latest) = subs.first() else {
        return Ok(None);
    };
    let mut all = Vec::<String>::new();
    let mut unreadable = 0_usize;
    let mut seen = HashSet::new();
    let mut conflicts = Vec::<&Value>::new();
    let mut round = Value::Null;
    for row in &subs {
        let unmatched = Vec::<String>::deserialize(&row["unmatchedNames"])?;
        for name in unmatched {
            unreadable += usize::from(crate::config::trim(&name).is_empty());
            if seen.insert(name.clone()) {
                all.push(name);
            }
        }
        conflicts.extend(
            row["conflicts"]
                .as_array()
                .ok_or("invalid AXIS review conflicts")?,
        );
        if round.is_null() && !row["roundConflict"].is_null() {
            round = row["roundConflict"].clone();
        }
    }
    let mismatches = all
        .iter()
        .filter(|name| !crate::config::trim(name).is_empty())
        .collect::<Vec<_>>();
    Ok(Some(
        json!({"matchNumber":number,"photoRevision":latest["photoRevision"],"recognizedNames":latest["recognizedNames"],
        "unmatchedNames":all,"missingDiscordIds":missing_ids,"uploadedBy":latest["uploadedBy"],"uploadedAt":latest["uploadedAt"],
        "missingStats":missing.iter().map(|p|p.name).collect::<Vec<_>>(),"unreadableNames":unreadable,
        "nicknameMismatches":mismatches,"conflicts":conflicts,"roundConflict":round,"submissions":subs}),
    ))
}
fn read(state: &ContextState, sub: &str, admin: bool, request: Option<Vec<i64>>) -> Read {
    if admin && request.is_none() {
        return Ok(error(StatusCode::BAD_REQUEST, "invalid_matches"));
    }
    let mut db = match open(&state.archive) {
        Ok(db) => db,
        Err(_) if !admin => return Ok(error(StatusCode::FORBIDDEN, "Forbidden")),
        Err(e) => return Err(e.into()),
    };
    let tx = db.transaction()?;
    if !admin && !can_moderate(&tx, sub) {
        return Ok(error(StatusCode::FORBIDDEN, "Forbidden"));
    }
    let Some(ids) = request else {
        return Ok(error(StatusCode::BAD_REQUEST, "invalid_matches"));
    };
    let slots = vec!["?"; ids.len()].join(",");
    let mut rows = sub_rows(&tx, &ids, &slots)?;
    let mut primary = tx
        .prepare(&format!(
            "SELECT match_number,revision FROM axis_match_photos WHERE match_number IN ({slots})"
        ))?
        .query_map(params_from_iter(&ids), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<HashMap<i64, String>>>()?;
    let archives = archive_rows(&tx, &ids, &slots)?;
    let kda = recorded(&tx, &ids, &slots)?;
    let mut result = Vec::new();
    let mut arena_db = None;
    for n in ids {
        let Some(payload) = archives.get(&n) else {
            continue;
        };
        let Some(review) = build(
            n,
            payload,
            rows.remove(&n).unwrap_or_default(),
            primary.remove(&n),
            kda.get(&n),
        )?
        else {
            continue;
        };
        if review["nicknameMismatches"]
            .as_array()
            .is_some_and(|names| !names.is_empty())
            && let Some(mut player_roster) = roster(payload, n)
        {
            let links = linked_aids(&tx, &player_roster)?;
            if !links.is_empty() {
                let arena = arena_db.get_or_insert_with(|| open(&state.players).ok());
                if let Some(db) = arena {
                    let _ = names(db, &links, &mut player_roster);
                }
            }
            result.push(axis_review_names::recheck(review, &json!(player_roster))?);
        } else {
            result.push(review);
        }
    }
    Ok((StatusCode::OK, json!({"reviews":result})))
}
pub(super) async fn route(
    State(state): State<Arc<ContextState>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(sub) = state
        .key
        .as_ref()
        .and_then(|key| session_subject(key, &headers, crate::now_ms()))
    else {
        return private(StatusCode::UNAUTHORIZED, json!({"error":"Unauthorized"}));
    };
    let admin = state.admin.as_deref() == Some(&sub);
    let Ok(permit) = state.pending.clone().try_acquire_owned() else {
        let (code, body) = unavailable();
        return private(code, body);
    };
    let work = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read(&state, &sub, admin, ids(raw.as_deref().unwrap_or_default())).ok()
    });
    let (status, body) = tokio::time::timeout(Duration::from_secs(3), work)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .unwrap_or_else(unavailable);
    private(status, body)
}

#[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
pub(crate) fn uploaded_review(
    path: &std::path::Path,
    number: i64,
    participants: &Value,
) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let mut db = open(path)?;
    let tx = db.transaction()?;
    let ids = [number];
    let mut rows = sub_rows(&tx, &ids, "?")?;
    use rusqlite::OptionalExtension;
    let primary = tx
        .query_row(
            "SELECT revision FROM axis_match_photos WHERE match_number=?1",
            [number],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let archive = archive_rows(&tx, &ids, "?")?;
    let stored = recorded(&tx, &ids, "?")?;
    let Some(payload) = archive.get(&number) else {
        return Ok(None);
    };
    let Some(review) = build(
        number,
        payload,
        rows.remove(&number).unwrap_or_default(),
        primary,
        stored.get(&number),
    )?
    else {
        return Ok(None);
    };
    Ok(Some(axis_review_names::recheck(review, participants)?))
}
