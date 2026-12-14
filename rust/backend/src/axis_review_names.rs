use crate::config::trim;
use icu_normalizer::ComposingNormalizer;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    discord_id: String,
    team_index: i64,
    history_name: String,
    arena_nickname: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Side {
    Left,
    Right,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NameRow<'a> {
    id: &'a str,
    side: Side,
    nickname: &'a str,
    #[serde(borrow)]
    matched_discord_id: Option<&'a str>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Submission {
    #[serde(default)]
    name_rows: Value,
    recognized_names: Vec<String>,
    unmatched_names: Vec<String>,
    missing_discord_ids: Vec<String>,
}
fn normalize(input: &str) -> String {
    let normalizer = ComposingNormalizer::new_nfc();
    let nfc = normalizer.normalize(input);
    let mut last_underscore = false;
    trim(&nfc)
        .to_lowercase()
        .chars()
        .filter(|&ch| {
            let repeated = last_underscore && ch == '_';
            last_underscore = ch == '_';
            !repeated
        })
        .collect()
}
fn rows(raw: &Value) -> Result<Vec<NameRow<'_>>, &'static str> {
    let values = raw
        .as_array()
        .filter(|v| v.len() == 10)
        .ok_or("invalid OCR name rows")?;
    let mut row_ids = HashSet::with_capacity(10);
    let mut participants = HashSet::with_capacity(10);
    let mut sides = [0, 0];
    let mut rows = Vec::with_capacity(10);
    for value in values {
        let row = NameRow::deserialize(value).map_err(|_| "invalid OCR name row")?;
        if row.id.is_empty()
            || row.id.encode_utf16().count() > 200
            || !row_ids.insert(row.id)
            || row.nickname.encode_utf16().count() > 200
        {
            return Err("invalid OCR name row");
        }
        if let Some(id) = row.matched_discord_id
            && (id.is_empty() || id.encode_utf16().count() > 200 || !participants.insert(id))
        {
            return Err("invalid OCR assignment");
        }
        let side = usize::from(row.side == Side::Right);
        sides[side] += 1;
        if sides[side] > 5 {
            return Err("invalid OCR side");
        }
        rows.push(row);
    }
    Ok(rows)
}
pub(crate) fn validate_rows(raw: &Value) -> Result<(), &'static str> {
    rows(raw).map(drop)
}

fn assignments<'a>(rows: &[NameRow<'_>], players: &'a [Player]) -> Vec<Option<&'a str>> {
    let mut ids_by_alias: HashMap<String, HashSet<&str>> = HashMap::new();
    for player in players.iter().filter(|p| !p.discord_id.is_empty()) {
        for alias in
            std::iter::once(player.history_name.as_str()).chain(player.arena_nickname.as_deref())
        {
            let clean = normalize(alias);
            if !clean.is_empty() {
                ids_by_alias
                    .entry(clean)
                    .or_default()
                    .insert(&player.discord_id);
            }
        }
    }
    let normalized = rows
        .iter()
        .map(|row| normalize(row.nickname))
        .collect::<Vec<_>>();
    let mut alias_count = HashMap::new();
    for alias in &normalized {
        *alias_count.entry(alias).or_insert(0_u8) += 1;
    }
    let mut candidate_count = HashMap::new();
    let candidates = normalized
        .iter()
        .map(|alias| {
            if alias.is_empty() || alias_count[alias] != 1 {
                return None;
            }
            let found = ids_by_alias.get(alias)?;
            if found.len() != 1 {
                return None;
            }
            let id = *found.iter().next()?;
            *candidate_count.entry(id).or_insert(0_u8) += 1;
            Some(id)
        })
        .collect::<Vec<_>>();
    candidates
        .into_iter()
        .map(|id| id.filter(|id| candidate_count[id] == 1))
        .collect()
}
fn left_team(rows: &[NameRow<'_>], assigned: &[Option<&str>], players: &[Player]) -> Option<i64> {
    if players.len() != 10 {
        return None;
    }
    let mut teams = HashMap::with_capacity(10);
    let mut counts = [0, 0];
    for player in players {
        let i = usize::try_from(player.team_index).ok().filter(|&i| i < 2)?;
        counts[i] += 1;
        if player.discord_id.is_empty()
            || teams
                .insert(player.discord_id.as_str(), player.team_index)
                .is_some()
        {
            return None;
        }
    }
    if counts != [5, 5] {
        return None;
    }
    let mut left = [false, false];
    let mut right = [false, false];
    let mut used = HashSet::new();
    let mut counts = [0, 0];
    for (row, assigned) in rows.iter().zip(assigned) {
        let Some(id) = assigned else {
            continue;
        };
        let Some(&team) = teams.get(id) else {
            continue;
        };
        if !used.insert(id) {
            return None;
        }
        if row.side == Side::Left {
            left[team as usize] = true;
            counts[0] += 1;
        } else {
            right[team as usize] = true;
            counts[1] += 1;
        }
    }
    if left == [true, true] || right == [true, true] || left == right {
        return None;
    }
    let one = |list: [bool; 2]| list.iter().position(|v| *v).map(|p| p as i64);
    match (one(left), one(right)) {
        (Some(l), Some(r)) if l != r => Some(l),
        (Some(l), None) if counts[0] >= 2 => Some(l),
        (None, Some(r)) if counts[1] >= 2 => Some(1 - r),
        _ => None,
    }
}
fn unresolved(sub: Submission, players: &[Player]) -> Result<Vec<String>, &'static str> {
    if sub.name_rows.is_null() {
        return Ok(sub.unmatched_names);
    }
    let rows = rows(&sub.name_rows)?;
    let names = rows
        .iter()
        .map(|r| trim(r.nickname))
        .filter(|n| !n.is_empty());
    if !names.eq(sub.recognized_names.iter().map(|n| trim(n))) {
        return Ok(sub.unmatched_names);
    }
    let assignments = assignments(&rows, players);
    let unmatched: HashSet<&str> = sub.unmatched_names.iter().map(|name| trim(name)).collect();
    let orig_missing = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| unmatched.contains(trim(r.nickname)))
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    let matched = assignments.iter().filter(|id| id.is_some()).count();
    let no_original_assignments = sub
        .name_rows
        .as_array()
        .is_some_and(|rows| rows.iter().all(|raw| raw.get("matchedDiscordId").is_none()));
    let legacy = no_original_assignments
        && sub.unmatched_names.len() == 1
        && !trim(&sub.unmatched_names[0]).is_empty()
        && sub.missing_discord_ids.len() == 1
        && orig_missing.len() == 1
        && assignments[orig_missing[0]] == Some(sub.missing_discord_ids[0].as_str())
        && matched == 10;
    if rows.iter().zip(&assignments).any(|(row, assigned)| {
        let name = trim(row.nickname);
        !name.is_empty()
            && !unmatched.contains(name)
            && match row.matched_discord_id {
                Some(original) => *assigned != Some(original),
                None => !legacy,
            }
    }) || matched < 8
        || left_team(&rows, &assignments, players).is_none()
    {
        return Ok(sub.unmatched_names);
    }
    let resolved = rows
        .iter()
        .zip(assignments)
        .filter(|(_, id)| id.is_some())
        .map(|(row, _)| trim(row.nickname))
        .collect::<HashSet<_>>();
    Ok(sub
        .unmatched_names
        .into_iter()
        .filter(|name| !resolved.contains(trim(name)))
        .collect())
}
pub(crate) fn recheck(
    mut review: Value,
    participants: &Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let players = Vec::<Player>::deserialize(participants)?;
    let submissions = review["submissions"]
        .as_array()
        .ok_or("invalid AXIS review")?;
    let mut unresolved_names = Vec::new();
    for submission in submissions {
        unresolved_names.extend(unresolved(Submission::deserialize(submission)?, &players)?);
    }
    let unreadable = unresolved_names
        .iter()
        .filter(|name| trim(name).is_empty())
        .count();
    let mut seen = HashSet::new();
    let unique = unresolved_names
        .iter()
        .filter(|&name| seen.insert(name))
        .collect::<Vec<_>>();
    review["unmatchedNames"] = json!(&unique);
    review["nicknameMismatches"] = json!(
        unique
            .iter()
            .copied()
            .filter(|name| !trim(name).is_empty())
            .collect::<Vec<_>>()
    );
    review["unreadableNames"] = json!(unreadable);
    Ok(review)
}
pub(crate) fn run(args: &[String]) -> Result<Value, Box<dyn std::error::Error>> {
    if !args.is_empty() {
        return Err("usage: recheck-axis-review < input.json".into());
    }
    const MAX: u64 = 4 * 1024 * 1024;
    let mut input = Vec::new();
    std::io::stdin().take(MAX + 1).read_to_end(&mut input)?;
    if input.len() as u64 > MAX {
        return Err("AXIS review exceeds input limit".into());
    }
    let mut payload: Value = serde_json::from_slice(&input)?;
    let review = payload
        .get_mut("review")
        .ok_or("missing AXIS review")?
        .take();
    recheck(review, &payload["participants"])
}

pub(crate) fn upload_evidence(
    result: &Value,
    participants: &Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let players = Vec::<Player>::deserialize(participants)?;
    let raw = result.get("rows").ok_or("missing OCR rows")?;
    let rows = rows(raw)?;
    let mapped = assignments(&rows, &players);
    let known = mapped.iter().flatten().collect::<HashSet<_>>();
    let visible = rows
        .iter()
        .zip(&mapped)
        .filter(|(_, id)| id.is_none())
        .map(|(row, _)| trim(row.nickname))
        .collect::<Vec<_>>();
    if known.len() < 8 || visible.len() > 2 {
        return Err("screenshot names do not match AXIS roster".into());
    }
    let left = left_team(&rows, &mapped, &players).ok_or("screenshot team sides are ambiguous")?;
    let mut groups = Vec::<Value>::new();
    let mut recognized = Vec::new();
    let mut valid = HashSet::new();
    let mut outline = Vec::new();
    let raw = raw.as_array().ok_or("missing OCR rows")?;
    let numeric = |value: &Value| {
        if let Some(number) = value.as_f64() {
            return (number.fract() == 0. && (0.0..=9999.).contains(&number))
                .then_some(number as i64);
        }
        let text = trim(value.as_str()?);
        if text.is_empty() || !text.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        text.parse().ok().filter(|n| *n <= 9999)
    };
    for ((input, row), id) in raw.iter().zip(&rows).zip(&mapped) {
        let side = if row.side == Side::Left {
            "left"
        } else {
            "right"
        };
        if !trim(row.nickname).is_empty() {
            recognized.push(row.nickname);
        }
        outline
            .push(json!({"id":row.id,"side":side,"nickname":row.nickname,"matchedDiscordId":id}));
        if let Some(id) = id
            && let (Some(kills), Some(deaths), Some(assists)) = (
                numeric(&input["kills"]),
                numeric(&input["deaths"]),
                numeric(&input["assists"]),
            )
        {
            valid.insert(*id);
            groups.push(json!({"discordId":id,"kda":{"kills":kills,"deaths":deaths,"assists":assists},"expected":null}));
        }
    }
    let missing = players
        .iter()
        .filter(|entry| !valid.contains(entry.discord_id.as_str()))
        .map(|entry| entry.discord_id.as_str())
        .collect::<Vec<_>>();
    let rounds=numeric(&result["score"]["left"]).zip(numeric(&result["score"]["right"]))
        .map(|(a,b)|json!({"score":if left==0{json!({"a":a,"b":b})}else{json!({"a":b,"b":a})},"expected":null}));
    Ok(
        json!({"players":groups,"rounds":rounds,"evidence":{"recognizedNames":recognized,
        "unmatchedNames":visible,"missingDiscordIds":missing,"nameRows":outline}}),
    )
}
pub(crate) fn check_upload(args: &[String]) -> Result<Value, Box<dyn std::error::Error>> {
    if !args.is_empty() {
        return Err("usage: validate-axis-upload < input.json".into());
    }
    const MAX: u64 = 512 * 1024;
    let mut bytes = Vec::new();
    std::io::stdin().take(MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX {
        return Err("AXIS upload validation input exceeds limit".into());
    }
    let payload: Value = serde_json::from_slice(&bytes)?;
    upload_evidence(&payload["result"], &payload["participants"])
}
