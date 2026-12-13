use super::error;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

fn query_ids<T: rusqlite::ToSql, U>(
    db: &Connection,
    sql: &str,
    ids: &[T],
    mut map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<U>,
) -> rusqlite::Result<Vec<U>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for ids in ids.chunks(500) {
        let marks = std::iter::repeat_n("?", ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("{sql} IN ({marks})");
        found.extend(
            db.prepare(&sql)?
                .query_map(params_from_iter(ids), &mut map)?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    Ok(found)
}

pub(crate) fn decorate(db: &Connection, mut matches: Vec<Value>) -> rusqlite::Result<Vec<Value>> {
    if matches.is_empty() {
        return Ok(matches);
    }
    let numbers = matches
        .iter()
        .map(|m| m["number"].as_i64().filter(|n| *n > 0).ok_or_else(error))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut users = HashSet::new();
    for item in &matches {
        let teams = item["teams"]
            .as_array()
            .filter(|rows| rows.len() <= 16)
            .ok_or_else(error)?;
        for team in teams {
            let players = team["players"]
                .as_array()
                .filter(|rows| rows.len() <= 100)
                .ok_or_else(error)?;
            for player in players {
                let who = player["id"]
                    .as_str()
                    .filter(|id| {
                        !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
                    })
                    .ok_or_else(error)?;
                users.insert(who.to_owned());
            }
        }
    }
    let users: Vec<_> = users.into_iter().collect();
    let links: HashMap<String, Value> = query_ids(
        db,
        "SELECT discord_id,aid,mode FROM axis_league_profiles WHERE discord_id",
        &users,
        |r| {
            Ok((
                r.get(0)?,
                json!({"aid":r.get::<_,i64>(1)?,"mode":r.get::<_,String>(2)?}),
            ))
        },
    )?
    .into_iter()
    .collect();
    let kda:HashMap<(i64,String),Value>=query_ids(db,
        "SELECT match_number,discord_id,kills,deaths,assists FROM axis_match_kda WHERE match_number",&numbers,|r|
        Ok(((r.get(0)?,r.get(1)?),json!({"kills":r.get::<_,i64>(2)?,"deaths":r.get::<_,i64>(3)?,"assists":r.get::<_,i64>(4)?}))))?
        .into_iter().collect();
    let rounds: HashMap<i64, Value> = query_ids(
        db,
        "SELECT match_number,team_a,team_b FROM axis_match_rounds WHERE match_number",
        &numbers,
        |r| {
            Ok((
                r.get(0)?,
                json!({"a":r.get::<_,i64>(1)?,"b":r.get::<_,i64>(2)?}),
            ))
        },
    )?
    .into_iter()
    .collect();
    let edits: HashMap<i64, Value> = query_ids(
        db,
        "SELECT match_number,name,edited_at FROM axis_match_edits WHERE match_number",
        &numbers,
        |r| {
            Ok((
                r.get(0)?,
                json!({"name":r.get::<_,Option<String>>(1)?,"at":r.get::<_,i64>(2)?}),
            ))
        },
    )?
    .into_iter()
    .collect();
    let predictions: HashMap<i64, Value> = query_ids(
        db,
        "SELECT number,a,b FROM axis_match_predictions WHERE number",
        &numbers,
        |r| {
            Ok((
                r.get(0)?,
                json!({"a":r.get::<_,f64>(1)?,"b":r.get::<_,f64>(2)?}),
            ))
        },
    )?
    .into_iter()
    .collect();
    for (match_, number) in matches.iter_mut().zip(numbers) {
        let probability = if let Some(value) = predictions.get(&number) {
            value.clone()
        } else {
            serde_json::from_value::<axis_probability::AxisMatch>(match_.clone())
                .ok()
                .and_then(|item| axis_probability::build_axis_win_probabilities(&[item]).ok())
                .and_then(|v| v.first().map(|(_, p)| json!(p)))
                .unwrap_or(Value::Null)
        };
        match_["winProbability"] = probability;
        match_["edited"] = edits.get(&number).cloned().unwrap_or(Value::Null);
        match_["rounds"] = rounds.get(&number).cloned().unwrap_or(Value::Null);
        let teams = match_["teams"].as_array_mut().ok_or_else(error)?;
        for team in teams {
            for player in team["players"].as_array_mut().ok_or_else(error)? {
                let id = player["id"].as_str().ok_or_else(error)?.to_owned();
                player["profile"] = links.get(&id).cloned().unwrap_or(Value::Null);
                player["kda"] = kda.get(&(number, id)).cloned().unwrap_or(Value::Null);
            }
        }
    }
    Ok(matches)
}
