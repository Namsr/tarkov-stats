use crate::{
    auth_callback::valid_subject, axis_access::can_moderate, axis_archive_publish, config::trim,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::HashSet, env, io::Read, path::Path, time::Duration};

const MAX_REQUEST: u64 = 384 * 1024;
const MAX_MATCH: i64 = 1024 * 1024;
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct Kda {
    kills: i64,
    deaths: i64,
    assists: i64,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct Rounds {
    a: i64,
    b: i64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Player {
    discord_id: String,
    kda: Option<Kda>,
    #[serde(skip)]
    expected: Option<Kda>,
}
#[derive(Clone, PartialEq, Eq)]
struct Score {
    score: Option<Rounds>,
    expected: Option<Rounds>,
}
pub(crate) struct Edit {
    number: i64,
    players: Vec<Player>,
    rounds: Option<Score>,
    delete_photo: Option<Option<String>>,
}
pub(crate) struct Actor {
    pub(crate) sub: String,
    pub(crate) name: Option<String>,
}
pub(crate) enum Edited {
    Applied(Value),
    Invalid,
    Forbidden,
    Conflict,
    Unavailable,
}
fn counted(v: &Value, max: i64, min: i64) -> Option<i64> {
    v.as_f64()
        .filter(|n| n.fract() == 0.0 && (min as f64..=max as f64).contains(n))
        .map(|n| n as i64)
}
fn nullable<T>(input: &Value, parser: impl FnOnce(&Value) -> Option<T>) -> Option<Option<T>> {
    if input.is_null() {
        Some(None)
    } else {
        parser(input).map(Some)
    }
}
fn kda(v: &Value) -> Option<Kda> {
    let c = |key| counted(v.get(key)?, 9999, 0);
    Some(Kda {
        kills: c("kills")?,
        deaths: c("deaths")?,
        assists: c("assists")?,
    })
}
fn round(v: &Value) -> Option<Rounds> {
    let c = |key| counted(v.get(key)?, 9999, 0);
    Some(Rounds {
        a: c("a")?,
        b: c("b")?,
    })
}
fn hash(raw: &Value) -> Option<String> {
    raw.as_str()
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
        .map(str::to_owned)
}
pub(crate) fn parse(input: &Value) -> Option<Edit> {
    let number = counted(input.get("matchNumber")?, 9_007_199_254_740_991, 1)?;
    let raw = input.get("players")?.as_array()?;
    if raw.len() > 1600 {
        return None;
    }
    let mut ids = HashSet::with_capacity(raw.len());
    let mut players = Vec::with_capacity(raw.len());
    for r in raw {
        let id = r
            .get("discordId")?
            .as_str()
            .filter(|s| (1..=20).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit()))?;
        if !ids.insert(id) {
            return None;
        }
        players.push(Player {
            discord_id: id.into(),
            kda: nullable(r.get("kda")?, kda)?,
            expected: nullable(r.get("expected")?, kda)?,
        });
    }
    let rounds = if let Some(row) = input.get("rounds") {
        Some(Score {
            score: nullable(row.get("score")?, round)?,
            expected: nullable(row.get("expected")?, round)?,
        })
    } else {
        None
    };
    let delete_photo = if let Some(row) = input.get("photo") {
        if !row.get("data")?.is_null() {
            return None;
        }
        Some(nullable(row.get("expected")?, hash)?)
    } else {
        None
    };
    if players.is_empty() && rounds.is_none() && delete_photo.is_none() {
        return None;
    }
    Some(Edit {
        number,
        players,
        rounds,
        delete_photo,
    })
}
fn match_payload(
    db: &Connection,
    number: i64,
) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let raw:Option<String>=db.query_row(
        "SELECT CASE WHEN length(CAST(payload AS BLOB))<=?2 THEN payload END FROM axis_archive_matches WHERE number=?1",
        [number,MAX_MATCH],|r|r.get(0),
    ).optional()?;
    if let Some(raw) = raw {
        return Ok(Some(serde_json::from_str(&raw)?));
    }
    let mut query = db.prepare(
        "SELECT CASE WHEN length(CAST(payload AS BLOB))<=?1 THEN payload END
         FROM axis_history_pages WHERE payload IS NOT NULL",
    )?;
    let mut iterator = query.query([MAX_MATCH * 12])?;
    let mut budget = 0_usize;
    while let Some(row) = iterator.next()? {
        let raw: String = row.get(0)?;
        budget = budget.saturating_add(raw.len());
        if budget > 48 * 1024 * 1024 {
            return Err("AXIS legacy pages exceed edit budget".into());
        }
        let saved: Value = serde_json::from_str(&raw)?;
        if let Some(found) = saved["matches"].as_array().and_then(|rows| {
            rows.iter()
                .find(|row| row["number"].as_i64() == Some(number))
        }) {
            return Ok(Some(found.clone()));
        }
    }
    Ok(None)
}
fn revision(tx: &Connection) -> rusqlite::Result<i64> {
    tx.query_row(
        "SELECT revision FROM axis_preview_state WHERE id=1",
        [],
        |row| row.get(0),
    )
}
fn apply(
    path: &Path,
    who: &Actor,
    admin: bool,
    edit: Edit,
    now: i64,
    dry_run: bool,
) -> Result<Edited, Box<dyn std::error::Error>> {
    if !valid_subject(&who.sub)
        || who
            .name
            .as_deref()
            .is_some_and(|s| trim(s).is_empty() || s.encode_utf16().count() > 200)
    {
        return Ok(Edited::Invalid);
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !admin && !can_moderate(&tx, &who.sub) {
        return Ok(Edited::Forbidden);
    }
    let Some(payload) = match_payload(&tx, edit.number)? else {
        return Ok(Edited::Invalid);
    };
    let teams = payload["teams"]
        .as_array()
        .ok_or("invalid archive roster")?;
    if edit.rounds.as_ref().is_some_and(|r| r.score.is_some()) && teams.len() != 2 {
        return Ok(Edited::Invalid);
    }
    let ids = teams
        .iter()
        .filter_map(|t| t["players"].as_array())
        .flatten()
        .filter_map(|p| p["id"].as_str())
        .collect::<HashSet<_>>();
    if edit
        .players
        .iter()
        .any(|change| !ids.contains(change.discord_id.as_str()))
    {
        return Ok(Edited::Invalid);
    }
    let number = edit.number;
    if let Some(expected) = &edit.delete_photo {
        let actual: Option<String> = tx
            .query_row(
                "SELECT revision FROM axis_match_photos WHERE match_number=?1",
                [number],
                |r| r.get(0),
            )
            .optional()?;
        if actual != *expected {
            return Ok(Edited::Conflict);
        }
    }
    if let Some(round) = &edit.rounds {
        let actual = tx
            .query_row(
                "SELECT team_a,team_b FROM axis_match_rounds WHERE match_number=?1",
                [number],
                |r| {
                    Ok(Rounds {
                        a: r.get(0)?,
                        b: r.get(1)?,
                    })
                },
            )
            .optional()?;
        if actual != round.expected {
            return Ok(Edited::Conflict);
        }
    }
    for p in &edit.players {
        let actual=tx.query_row("SELECT kills,deaths,assists FROM axis_match_kda WHERE match_number=?1 AND discord_id=?2",
            params![number,p.discord_id],|r|Ok(Kda{kills:r.get(0)?,deaths:r.get(1)?,assists:r.get(2)?})).optional()?;
        if actual != p.expected {
            return Ok(Edited::Conflict);
        }
    }
    let stats_changed = edit.players.iter().any(|p| p.kda != p.expected)
        || edit.rounds.as_ref().is_some_and(|r| r.score != r.expected);
    let photo_changed = edit.delete_photo.as_ref().is_some_and(Option::is_some);
    let old_revision = if stats_changed {
        Some(revision(&tx)?)
    } else {
        None
    };
    for p in &edit.players {
        if p.kda == p.expected {
            continue;
        }
        if let Some(k) = p.kda {
            tx.execute("INSERT INTO axis_match_kda(match_number,discord_id,kills,deaths,assists) VALUES(?1,?2,?3,?4,?5)
                ON CONFLICT(match_number,discord_id) DO UPDATE SET kills=excluded.kills,deaths=excluded.deaths,assists=excluded.assists",
                params![number,p.discord_id,k.kills,k.deaths,k.assists])?;
        } else {
            tx.execute(
                "DELETE FROM axis_match_kda WHERE match_number=?1 AND discord_id=?2",
                params![number, p.discord_id],
            )?;
        }
    }
    if let Some(d) = edit.rounds.as_ref().filter(|d| d.score != d.expected) {
        if let Some(r) = d.score {
            tx.execute("INSERT INTO axis_match_rounds(match_number,team_a,team_b) VALUES(?1,?2,?3)
                ON CONFLICT(match_number) DO UPDATE SET team_a=excluded.team_a,team_b=excluded.team_b",
                params![number,r.a,r.b])?;
        } else {
            tx.execute(
                "DELETE FROM axis_match_rounds WHERE match_number=?1",
                [number],
            )?;
        }
    }
    if edit.delete_photo.is_some() {
        tx.execute(
            "DELETE FROM axis_match_photos WHERE match_number=?1",
            [number],
        )?;
    }
    let mut result = json!({"ok":true,"matchNumber":number,"players":edit.players});
    if let Some(round) = edit.rounds {
        result["rounds"] = json!(round.score);
    }
    if edit.delete_photo.is_some() {
        result["photo"] = Value::Null;
    }
    if stats_changed || photo_changed {
        let name = who.name.as_deref().map(trim);
        tx.execute("INSERT INTO axis_google_accounts(google_sub,name) VALUES(?1,?2)
            ON CONFLICT(google_sub) DO UPDATE SET name=excluded.name WHERE name IS NOT excluded.name",params![who.sub,name])?;
        tx.execute("INSERT INTO axis_match_edits(match_number,google_sub,name,edited_at) VALUES(?1,?2,?3,?4)
            ON CONFLICT(match_number) DO UPDATE SET google_sub=excluded.google_sub,name=excluded.name,edited_at=excluded.edited_at",
            params![number,who.sub,name,now])?;
        result["edited"] = json!({"name":name,"at":now});
    }
    if let Some(old) = old_revision {
        let latest = revision(&tx)?;
        if latest <= old {
            return Err("AXIS edit did not invalidate its forecast revision".into());
        }
        axis_archive_publish::rebuild_after_edit(&tx, latest)?;
    }
    if dry_run {
        tx.rollback()?;
    } else {
        tx.commit()?;
    }
    Ok(Edited::Applied(result))
}
pub(crate) fn execute(
    path: &Path,
    actor: &Actor,
    admin: bool,
    edit: Edit,
    now: i64,
    dry_run: bool,
) -> Edited {
    apply(path, actor, admin, edit, now, dry_run).unwrap_or(Edited::Unavailable)
}
pub(crate) fn run(args: &[String]) -> Result<Value, Box<dyn std::error::Error>> {
    let [path, mode, now] = args else {
        return Err(
            "usage: edit-axis-stats <prepared-database> (--dry-run|--apply) <now-ms> < input.json"
                .into(),
        );
    };
    let dry_run = match mode.as_str() {
        "--dry-run" => true,
        "--apply" => false,
        _ => return Err("select --dry-run or --apply".into()),
    };
    let now = now.parse::<i64>()?;
    let mut input = Vec::new();
    std::io::stdin()
        .take(MAX_REQUEST + 1)
        .read_to_end(&mut input)?;
    if input.len() as u64 > MAX_REQUEST {
        return Err("AXIS edit exceeds input limit".into());
    }
    let raw: Value = serde_json::from_slice(&input)?;
    let actor = Actor {
        sub: raw["actor"]["sub"].as_str().ok_or("invalid actor")?.into(),
        name: nullable(&raw["actor"]["name"], |v| v.as_str().map(str::to_owned))
            .ok_or("invalid actor")?,
    };
    let admin = env::var("ADMIN_GOOGLE_SUB").is_ok_and(|sub| sub == actor.sub);
    let Some(edit) = parse(&raw["edit"]) else {
        return Ok(json!({"error":"invalid_match_stats"}));
    };
    Ok(
        match execute(Path::new(path), &actor, admin, edit, now, dry_run) {
            Edited::Applied(value) => value,
            Edited::Invalid => json!({"error":"invalid_match_stats"}),
            Edited::Forbidden => json!({"error":"Forbidden"}),
            Edited::Conflict => json!({"error":"stats_conflict"}),
            Edited::Unavailable => json!({"error":"stats_unavailable"}),
        },
    )
}
