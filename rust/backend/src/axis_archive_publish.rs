use crate::{
    axis_archive_wire::{self, Match, Page},
    axis_standings_sync::CHANNEL,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::Path,
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_BATCH: usize = 3;
const MAX_INPUT: usize = 16 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
const MAX_ARCHIVE_ROWS: usize = 60_000;
#[derive(Deserialize)]
struct Input {
    page: u64,
    size: u64,
    payload: Value,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Season {
    id: String,
    starts_at: i64,
    ends_at: Option<i64>,
    first_match: u64,
    inferred: bool,
    current: bool,
    matches: u64,
}
#[derive(Clone, Copy)]
pub(crate) struct Progress {
    pub(crate) complete: bool,
    pub(crate) next: i64,
    pub(crate) attempted: i64,
    updated: Option<i64>,
}
impl Progress {
    pub(crate) fn read(db: &Connection) -> rusqlite::Result<Self> {
        db.query_row(
            "SELECT complete,next_page,attempted_at,updated_at FROM axis_archive_state WHERE id=1",
            [],
            |r| {
                Ok(Progress {
                    complete: r.get(0)?,
                    next: r.get(1)?,
                    attempted: r.get(2)?,
                    updated: r.get(3)?,
                })
            },
        )
    }
    pub(crate) fn advance(&mut self, page: &Page, count: u64) {
        let next = if self.complete && count < page.total {
            2
        } else if page.page == 1 {
            self.next
        } else {
            page.page.saturating_add(1) as i64
        };
        self.complete = count >= page.total;
        self.next = if (next as u64) > page.pages { 2 } else { next };
    }
}
fn seasons(archive: &[Match]) -> Result<Vec<Season>> {
    let cutoff =
        chrono::DateTime::parse_from_rfc3339("2026-10-16T01:59:00+03:00")?.timestamp_millis();
    let mut chosen: Vec<Season> = Vec::new();
    let mut ratings: HashMap<String, f64> = HashMap::new();
    let mut last_match = 0;
    for item in archive {
        let Some(at) = item
            .time
            .filter(|_| item.queue_id.as_deref() == Some(CHANNEL))
        else {
            continue;
        };
        last_match = item.number;
        let mut known = 0;
        let mut resets = 0;
        for player in item.teams.iter().flat_map(|team| team.players.iter()) {
            if let Some(mmr) = player.mmr
                && let Some(before) = ratings.get(&player.id)
            {
                known += 1;
                if mmr == 1000.0 && (before - 1000.0).abs() > 1.0 {
                    resets += 1;
                }
            }
        }
        let complete = item
            .winner
            .is_some_and(|winner| winner >= 0 || winner == -2);
        let confirmed = at >= cutoff && chosen.last().is_none_or(|s| s.starts_at < cutoff);
        if chosen.is_empty() || confirmed || (complete && resets >= 6 && resets * 4 >= known * 3) {
            let starts_at = if confirmed { cutoff } else { at };
            if let Some(old) = chosen.last_mut() {
                old.ends_at = Some(starts_at);
            }
            chosen.push(Season {
                id: format!("match-{}", item.number),
                starts_at,
                ends_at: None,
                first_match: item.number,
                inferred: !confirmed,
                current: false,
                matches: 0,
            });
            ratings.clear();
        }
        chosen
            .last_mut()
            .expect("first match creates a season")
            .matches += 1;
        if complete {
            for player in item.teams.iter().flat_map(|team| team.players.iter()) {
                if let Some(mmr) = player.mmr
                    && let Some(change) = player.change
                {
                    ratings.insert(player.id.clone(), mmr + change);
                }
            }
        }
    }
    if chosen.last().is_none_or(|s| s.starts_at < cutoff) {
        if let Some(old) = chosen.last_mut() {
            old.ends_at = Some(cutoff);
        }
        chosen.push(Season {
            id: "current".into(),
            starts_at: cutoff,
            ends_at: None,
            first_match: last_match + 1,
            inferred: false,
            current: true,
            matches: 0,
        });
    }
    let current = chosen.last_mut().expect("current season always exists");
    current.id = "current".into();
    current.current = true;
    chosen.reverse();
    Ok(chosen)
}
fn prediction_eq(a: &Match, b: &Match) -> bool {
    let copy_queue = |m: &Match| {
        m.queue_id
            .clone()
            .unwrap_or_else(|| format!("unknown:{}", m.queue.as_deref().unwrap_or("")))
    };
    a.time == b.time
        && copy_queue(a) == copy_queue(b)
        && a.maps == b.maps
        && a.winner == b.winner
        && a.teams.len() == b.teams.len()
        && a.teams.iter().zip(&b.teams).all(|(a, b)| {
            a.players.len() == b.players.len()
                && a.players
                    .iter()
                    .zip(&b.players)
                    .all(|(a, b)| a.id == b.id && a.mmr == b.mmr && a.change == b.change)
        })
}
fn all_matches(tx: &Connection) -> Result<Vec<Match>> {
    let mut stmt = tx.prepare("SELECT payload FROM axis_archive_matches ORDER BY number")?;
    let mut values = Vec::new();
    let mut bytes = 0_usize;
    for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let payload = row?;
        bytes = bytes.saturating_add(payload.len());
        if values.len() >= MAX_ARCHIVE_ROWS || bytes > MAX_ARCHIVE_BYTES {
            return Err("archive model size limit".into());
        }
        values.push(serde_json::from_str(&payload)?);
    }
    Ok(values)
}
fn predict(tx: &Connection, matches: &[Match]) -> Result<()> {
    let mut stats = HashMap::<i64, HashMap<String, axis_probability::Kda>>::new();
    let mut stmt =
        tx.prepare("SELECT match_number,discord_id,kills,deaths,assists FROM axis_match_kda")?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            axis_probability::Kda {
                kills: r.get(2)?,
                deaths: r.get(3)?,
                assists: r.get(4)?,
            },
        ))
    })? {
        let (number, id, kda) = row?;
        stats.entry(number).or_default().insert(id, kda);
    }
    let rounds = tx
        .prepare("SELECT match_number,team_a,team_b FROM axis_match_rounds")?
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                axis_probability::Rounds {
                    a: r.get(1)?,
                    b: r.get(2)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let model: Vec<_> = matches
        .iter()
        .map(|m| {
            let number = m.number as i64;
            let stats = stats.get(&number);
            axis_probability::AxisMatch {
                number: m.number as f64,
                time: m.time.map(|at| at as f64),
                queue_id: m.queue_id.clone(),
                queue: m.queue.clone(),
                maps: m.maps.clone(),
                winner: m.winner.map(|n| n as f64),
                rounds: rounds.get(&number).cloned(),
                teams: m
                    .teams
                    .iter()
                    .map(|t| axis_probability::Team {
                        players: t
                            .players
                            .iter()
                            .map(|p| axis_probability::Member {
                                id: p.id.clone(),
                                mmr: p.mmr,
                                change: p.change,
                                kda: stats.and_then(|s| s.get(&p.id)).cloned(),
                            })
                            .collect(),
                    })
                    .collect(),
            }
        })
        .collect();
    let forecast = axis_probability::build_axis_win_probabilities(&model)?;
    let numbers: HashSet<i64> = forecast.iter().map(|(number, _)| *number as i64).collect();
    let existing = tx
        .prepare("SELECT number FROM axis_match_predictions")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut remove = tx.prepare("DELETE FROM axis_match_predictions WHERE number=?1")?;
    for number in existing {
        if !numbers.contains(&number) {
            remove.execute([number])?;
        }
    }
    let mut save = tx.prepare(
        "INSERT INTO axis_match_predictions(number,a,b) VALUES(?1,?2,?3)
        ON CONFLICT(number) DO UPDATE SET a=excluded.a,b=excluded.b
        WHERE a<>excluded.a OR b<>excluded.b",
    )?;
    for (number, p) in forecast {
        save.execute(params![number as i64, p.a, p.b])?;
    }
    Ok(())
}
pub(crate) fn rebuild_after_edit(tx: &Connection, revision: i64) -> Result<()> {
    predict(tx, &all_matches(tx)?)?;
    let changed = tx.execute(
        "UPDATE axis_prediction_state SET version=?1,revision=?2 WHERE id=1",
        params![
            i64::from(axis_probability::AXIS_PREDICTION_VERSION),
            revision
        ],
    )?;
    if changed != 1 {
        return Err("AXIS prediction state unavailable".into());
    }
    Ok(())
}

pub(crate) fn publish(db: &mut Connection, lease: i64, now: i64, pages: &[Page]) -> Result<Value> {
    publish_outcome(db, lease, now, pages, false)
}
pub(crate) fn publish_outcome(
    db: &mut Connection,
    lease: i64,
    now: i64,
    pages: &[Page],
    partial: bool,
) -> Result<Value> {
    if pages.is_empty() || pages.len() > MAX_BATCH || lease <= 0 || now < lease {
        return Err("invalid archive batch".into());
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut progress = Progress::read(&tx)?;
    if progress.attempted != lease || progress.updated.is_some_and(|at| at > now) {
        return Err("archive refresh lease lost".into());
    }
    if progress.next < 2 {
        return Err("invalid archive cursor".into());
    }
    let guard: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sqlite_schema WHERE type='trigger' AND name IN
       ('preview_axis_archive_matches_INSERT','preview_axis_archive_matches_UPDATE',
        'axis_participant_insert','axis_participant_update')",
        [],
        |r| r.get(0),
    )?;
    if guard != 4 {
        return Err("archive schema not prepared".into());
    }
    let previous: i64 = tx.query_row(
        "SELECT revision FROM axis_preview_state WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    let ready: bool = tx.query_row(
        "SELECT ready FROM axis_participant_migration WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    if !ready {
        tx.execute_batch("INSERT OR IGNORE INTO axis_match_participants
         SELECT m.number,json_extract(p.value,'$.id'),CAST(t.key AS INTEGER)
         FROM axis_archive_matches m,json_each(m.payload,'$.teams') t,json_each(t.value,'$.players') p;
         UPDATE axis_participant_migration SET ready=1 WHERE id=1;")?;
    }
    let mut changed = 0_usize;
    let mut prediction_changed = false;
    let mut count: u64 = 0;
    {
        let mut read = tx.prepare("SELECT payload FROM axis_archive_matches WHERE number=?1")?;
        let mut save=tx.prepare("INSERT INTO axis_archive_matches(number,payload) VALUES(?1,?2)
            ON CONFLICT(number) DO UPDATE SET payload=excluded.payload WHERE payload<>excluded.payload")?;
        for page in pages {
            for row in &page.matches {
                let prior = read
                    .query_row([row.number as i64], |r| r.get::<_, String>(0))
                    .optional()?;
                let prior_typed = prior
                    .as_deref()
                    .map(serde_json::from_str::<Match>)
                    .transpose()?;
                // Normalizing formatting alone must not invalidate SQLite revisions.
                if prior_typed.as_ref() == Some(row) {
                    continue;
                }
                let payload = serde_json::to_string(row)?;
                if save.execute(params![row.number as i64, payload])? != 0 {
                    changed += 1;
                    if prior_typed
                        .as_ref()
                        .is_none_or(|old| !prediction_eq(old, row))
                    {
                        prediction_changed = true;
                    }
                }
            }
            count = u64::try_from(tx.query_row(
                "SELECT COUNT(*) FROM axis_archive_matches",
                [],
                |r| r.get::<_, i64>(0),
            )?)?;
            progress.advance(page, count);
        }
    }
    let has_seasons: bool = tx.query_row(
        "SELECT payload IS NOT NULL FROM axis_archive_seasons WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    let revision: i64 = tx.query_row(
        "SELECT revision FROM axis_preview_state WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    if changed > 0 && revision <= previous {
        return Err("archive change did not invalidate its revision".into());
    }
    let model_version = i64::from(axis_probability::AXIS_PREDICTION_VERSION);
    let (saved_version, saved_revision): (i64, i64) = tx.query_row(
        "SELECT version,revision FROM axis_prediction_state WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let refresh_seasons = changed > 0 || !has_seasons;
    let refresh_model = saved_version != model_version
        || (saved_revision != revision && (prediction_changed || saved_revision != previous));
    if refresh_model || refresh_seasons {
        let archive = all_matches(&tx)?;
        if refresh_seasons {
            let data = serde_json::to_string(&seasons(&archive)?)?;
            tx.execute(
                "UPDATE axis_archive_seasons SET payload=?1 WHERE id=1",
                [data],
            )?;
        }
        if refresh_model {
            predict(&tx, &archive)?;
        }
    }
    if saved_revision != revision || saved_version != model_version {
        tx.execute(
            "UPDATE axis_prediction_state SET version=?1,revision=?2 WHERE id=1",
            params![model_version, revision],
        )?;
    }
    let done = tx.execute(
        "UPDATE axis_archive_state SET updated_at=?1,last_error=?5,complete=?2,next_page=?3
        WHERE id=1 AND attempted_at=?4",
        params![now, progress.complete, progress.next, lease, partial],
    )?;
    if done != 1 {
        return Err("archive refresh lease lost".into());
    }
    tx.commit()?;
    Ok(
        json!({"changed":changed,"matches":count,"complete":progress.complete,"nextPage":progress.next,
        "rebuiltPredictions":refresh_model}),
    )
}
pub(crate) fn run(args: &[String]) -> Result<Value> {
    let [path, lease, now] = args else {
        return Err("usage: publish-axis-archive <database> <lease-ms> <now-ms>".into());
    };
    let lease = lease.parse()?;
    let now = now.parse()?;
    let mut data = Vec::new();
    std::io::stdin()
        .take((MAX_INPUT + 1) as u64)
        .read_to_end(&mut data)?;
    if data.len() > MAX_INPUT {
        return Err("AXIS archive batch size limit".into());
    }
    let mut parsed = Vec::new();
    let batch: Vec<Input> = serde_json::from_slice(&data)?;
    if batch.is_empty() || batch.len() > MAX_BATCH {
        return Err("invalid archive batch".into());
    }
    for input in batch {
        parsed.push(axis_archive_wire::parse(
            &input.payload,
            input.page,
            input.size,
        )?);
    }
    let mut db = Connection::open_with_flags(Path::new(path), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_millis(250))?;
    publish(&mut db, lease, now, &parsed)
}
