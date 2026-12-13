use crate::{
    axis_standings_sync::{SERVER, avatar},
    config,
};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashSet, io::Read};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_SAFE: u64 = 9_007_199_254_740_991;
pub(crate) type Result<T> = std::result::Result<T, &'static str>;

#[derive(Serialize, Deserialize, PartialEq)]
pub(crate) struct Page {
    pub(crate) matches: Vec<Match>,
    pub(crate) page: u64,
    pub(crate) pages: u64,
    pub(crate) total: u64,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Match {
    pub(crate) number: u64,
    pub(crate) time: Option<i64>,
    pub(crate) queue_id: Option<String>,
    pub(crate) queue: Option<String>,
    pub(crate) maps: Vec<String>,
    pub(crate) teams: Vec<Team>,
    pub(crate) winner: Option<i64>,
}
#[derive(Serialize, Deserialize, PartialEq)]
pub(crate) struct Team {
    pub(crate) name: Option<String>,
    pub(crate) players: Vec<Player>,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Player {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) avatar_url: Option<String>,
    pub(crate) mmr: Option<f64>,
    pub(crate) change: Option<f64>,
    profile: Option<()>,
}
fn unsigned(value: &Value, min: u64) -> Result<u64> {
    // JSON numbers have IEEE-754 semantics in the TypeScript importer.
    value
        .as_f64()
        .filter(|v| v.fract() == 0.0 && (min as f64..=MAX_SAFE as f64).contains(v))
        .map(|v| v as u64)
        .ok_or("invalid integer")
}
fn text(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|s| !config::trim(s).is_empty() && s.encode_utf16().count() <= 200)
        .map(str::to_owned)
        .ok_or("invalid history text")
}
fn maybe_text(value: &Value) -> Result<Option<String>> {
    if value.is_null() {
        Ok(None)
    } else {
        text(value).map(Some)
    }
}
fn discord_id(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 20 && s.bytes().all(|c| c.is_ascii_digit()))
}
fn rating(value: &Value) -> Result<Option<f64>> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_f64()
        .filter(|n| n.is_finite())
        .map(Some)
        .ok_or("invalid match rating")
}
fn time(raw: &Value) -> Result<Option<i64>> {
    let Some(original) = maybe_text(raw)? else {
        return Ok(None);
    };
    let input = original.as_bytes();
    let malformed = "invalid match timestamp";
    // Require the legacy wire typing, but always interpret missing zone as UTC.
    if input.len() < 19
        || !input[..19].iter().enumerate().all(|(i, &b)| match i {
            4 | 7 => b == b'-',
            10 => matches!(b, b' ' | b'T'),
            13 | 16 => b == b':',
            _ => b.is_ascii_digit(),
        })
        || input[17] > b'5'
    {
        return Err(malformed);
    }
    let mut normalized = original[..19].replace(' ', "T");
    let mut timezone = &original[19..];
    if let Some(decimal) = timezone.strip_prefix('.') {
        let n = decimal.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return Err(malformed);
        }
        let digits = &decimal.as_bytes()[..n];
        normalized.push('.');
        for i in 0..3 {
            normalized.push(char::from(*digits.get(i).unwrap_or(&b'0')));
        }
        timezone = &decimal[n..];
    }
    if timezone.is_empty() || timezone == "Z" {
        normalized.push('Z');
    } else {
        let zone = timezone.as_bytes();
        if zone.len() != 6
            || !matches!(zone[0], b'+' | b'-')
            || zone[3] != b':'
            || ![zone[1], zone[2], zone[4], zone[5]]
                .iter()
                .all(u8::is_ascii_digit)
        {
            return Err(malformed);
        }
        normalized.push_str(timezone);
    }
    DateTime::parse_from_rfc3339(&normalized)
        .map(|d| Some(d.timestamp_millis()))
        .map_err(|_| malformed)
}
fn match_row(row: &Value) -> Result<Match> {
    if row["guild_id"] != SERVER {
        return Err("unexpected history source");
    }
    let teams = row["teams"]
        .as_array()
        .filter(|t| t.len() <= 16)
        .ok_or("invalid teams")?;
    let mut out = Vec::with_capacity(teams.len());
    let hidden = row["show_mmr"].as_bool() == Some(false);
    for (index, team) in teams.iter().enumerate() {
        let entries = team
            .as_array()
            .filter(|p| p.len() <= 100)
            .ok_or("invalid team roster")?;
        let mut players = Vec::with_capacity(entries.len());
        for player in entries {
            let player = Player {
                id: discord_id(&player["id"])
                    .ok_or("invalid player id")?
                    .to_owned(),
                name: text(&player["name"])?,
                avatar_url: avatar(&player["avatar_url"]),
                mmr: if hidden {
                    None
                } else {
                    rating(&player["mmr"])?
                },
                change: if hidden {
                    None
                } else {
                    rating(&player["mmr_change"])?
                },
                profile: None,
            };
            players.push(player);
        }
        let name = row["team_names"]
            .as_array()
            .and_then(|list| list.get(index))
            .map(maybe_text)
            .transpose()?
            .flatten();
        out.push(Team { name, players });
    }
    let winner = if row["winner"].is_null() {
        None
    } else {
        let value = row["winner"]
            .as_f64()
            .filter(|v| v.fract() == 0.0 && (*v >= -2.0) && *v < teams.len() as f64)
            .ok_or("invalid winning team")?;
        Some(value as i64)
    };
    let mut maps = Vec::new();
    if !row["matchdata"].is_null() {
        let list = row["matchdata"]
            .as_array()
            .ok_or("invalid history metadata")?;
        for field in list {
            if let Some(field) = field.as_array()
                && field.first().is_some_and(|s| s == "Map")
                && let Some(values) = field.get(1).and_then(Value::as_array)
            {
                for map in values {
                    maps.push(text(map)?);
                }
            }
        }
    }
    Ok(Match {
        number: unsigned(&row["game_num"], 1)?,
        time: time(&row["time"])?,
        queue_id: discord_id(&row["queue_channel"]).map(str::to_owned),
        queue: maybe_text(&row["game"])?,
        winner,
        maps,
        teams: out,
    })
}
pub(crate) fn parse(payload: &Value, expected_page: u64, size: u64) -> Result<Page> {
    if expected_page == 0 || !(1..=50).contains(&size) {
        return Err("invalid page request");
    }
    let p = &payload["pagination"];
    let page = unsigned(&p["current_page"], 1)?;
    let total = unsigned(&p["total_items"], 0)?;
    let pages = unsigned(&p["total_pages"], 0)?.max(1);
    if page != expected_page
        || unsigned(&p["per_page"], 1)? != size
        || total.div_ceil(size).max(1) != pages
    {
        return Err("unexpected history pagination");
    }
    let rows = payload["data"].as_array().ok_or("missing history page")?;
    let count = total
        .saturating_sub((page - 1).saturating_mul(size))
        .min(size);
    if rows.len() as u64 != count {
        return Err("incomplete history page");
    }
    let mut matches = Vec::with_capacity(rows.len());
    let mut ids = HashSet::with_capacity(rows.len());
    for row in rows {
        let row = match_row(row)?;
        if !ids.insert(row.number)
            || matches
                .last()
                .is_some_and(|last: &Match| last.number <= row.number)
        {
            return Err("duplicate or unordered history page");
        }
        matches.push(row);
    }
    Ok(Page {
        matches,
        page,
        pages,
        total,
    })
}

pub(crate) fn run(args: &[String]) -> std::result::Result<Page, Box<dyn std::error::Error>> {
    let [page, size] = args else {
        return Err("usage: parse-axis-history <page> <size>".into());
    };
    let page = page.parse()?;
    let size = size.parse()?;
    let mut bytes = Vec::new();
    std::io::stdin()
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err("AXIS history page is too large".into());
    }
    let document = serde_json::from_slice::<Value>(&bytes)?;
    Ok(parse(&document, page, size)?)
}
