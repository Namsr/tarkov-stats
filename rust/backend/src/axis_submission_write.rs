use crate::{
    auth_callback::valid_subject, axis_access::can_submit, axis_archive_publish, axis_review_names,
    config::trim,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    env,
    io::Read,
    path::Path,
    time::Duration,
};

const MAX_BYTES: usize = 10 * 1024 * 1024;
const MAX_INPUT: u64 = MAX_BYTES.div_ceil(3) as u64 * 4 + 512 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub(crate) type Roster = Vec<(i64, String, String)>;
type Archived = (Roster, Vec<(String, String)>);
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct Kda {
    kills: i64,
    deaths: i64,
    assists: i64,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct Round {
    a: i64,
    b: i64,
}
#[derive(Serialize)]
struct PhotoMeta {
    revision: String,
    width: i64,
    height: i64,
}
struct Photo {
    meta: PhotoMeta,
    png: Vec<u8>,
}
struct Evidence {
    names: Value,
    unmatched: Value,
    missing: Value,
    rows: Value,
}
pub(crate) struct Submission {
    number: i64,
    photo: Photo,
    fingerprint: Roster,
    actor: String,
    actor_name: Option<String>,
    kda: Vec<(String, Kda)>,
    rounds: Option<Round>,
    evidence: Evidence,
}
pub(crate) enum Outcome {
    Saved(Value),
    Forbidden,
    Missing,
    Stale,
    Unavailable,
}

fn number(value: &Value, min: i64, max: i64) -> Option<i64> {
    value
        .as_f64()
        .filter(|n| n.fract() == 0. && (min as f64..=max as f64).contains(n))
        .map(|n| n as i64)
}
fn short(raw: &Value, key: &str) -> Option<String> {
    raw[key]
        .as_str()
        .filter(|label| !label.is_empty() && label.encode_utf16().count() <= 200)
        .map(str::to_owned)
}
fn counters(raw: &Value) -> Option<Kda> {
    let get = |key| number(&raw[key], 0, 9999);
    Some(Kda {
        kills: get("kills")?,
        deaths: get("deaths")?,
        assists: get("assists")?,
    })
}
fn round(raw: &Value) -> Option<Round> {
    Some(Round {
        a: number(&raw["a"], 0, 9999)?,
        b: number(&raw["b"], 0, 9999)?,
    })
}
pub(crate) fn roster_from_people(people: &Value) -> Option<Roster> {
    let rows = people.as_array().filter(|r| r.len() == 10)?;
    let mut ids = HashSet::with_capacity(10);
    let mut team_sizes = [0, 0];
    let mut result = Vec::with_capacity(10);
    for p in rows {
        let team = number(&p["teamIndex"], 0, 1)?;
        let id = short(p, "discordId")?;
        if !ids.insert(id.clone()) {
            return None;
        }
        team_sizes[team as usize] += 1;
        result.push((team, id, short(p, "historyName")?));
    }
    if team_sizes != [5, 5] {
        return None;
    }
    result.sort_unstable();
    Some(result)
}
fn photos(raw: &Value) -> Result<Photo> {
    let encoded = raw["data"]
        .as_str()
        .filter(|s| s.len() <= MAX_BYTES.div_ceil(3) * 4)
        .ok_or("invalid normalized photo size")?;
    let png = STANDARD.decode(encoded)?;
    let revision = raw["revision"]
        .as_str()
        .ok_or("missing normalized photo revision")?;
    let width = number(&raw["width"], 1, 24_000_000).ok_or("invalid width")?;
    let height = number(&raw["height"], 1, 24_000_000).ok_or("invalid height")?;
    if png.len() > MAX_BYTES
        || png.len() < 33
        || &png[..8] != b"\x89PNG\r\n\x1a\n"
        || &png[12..16] != b"IHDR"
        || i64::from(u32::from_be_bytes(png[16..20].try_into()?)) != width
        || i64::from(u32::from_be_bytes(png[20..24].try_into()?)) != height
        || width * height > 24_000_000
        || format!("{:x}", Sha256::digest(&png)) != revision
    {
        return Err("invalid normalized photo bytes or revision".into());
    }
    Ok(Photo {
        meta: PhotoMeta {
            revision: revision.into(),
            width,
            height,
        },
        png,
    })
}
fn parse(raw: &Value) -> Result<Submission> {
    let number =
        number(&raw["matchNumber"], 1, 9_007_199_254_740_991).ok_or("invalid match number")?;
    let actor = short(&raw["actor"], "sub")
        .filter(|s| valid_subject(s))
        .ok_or("invalid actor")?;
    let name = &raw["actor"]["name"];
    let actor_name = if name.is_null() {
        None
    } else {
        let valid = name.as_str().ok_or("invalid actor label")?;
        if trim(valid).is_empty() || valid.encode_utf16().count() > 200 {
            return Err("invalid actor label".into());
        }
        Some(trim(valid).to_owned())
    };
    let photo = photos(&raw["photo"])?;
    prepared(
        number,
        actor,
        actor_name,
        photo,
        &raw["participants"],
        &raw["result"],
    )
}
fn prepared(
    number: i64,
    actor: String,
    actor_name: Option<String>,
    photo: Photo,
    participants: &Value,
    result: &Value,
) -> Result<Submission> {
    let fingerprint = roster_from_people(participants).ok_or("unsupported AXIS roster")?;
    let trusted = axis_review_names::upload_evidence(result, participants)?;
    let mut kda = Vec::with_capacity(10);
    for item in trusted["players"]
        .as_array()
        .ok_or("invalid OCR statistics")?
    {
        kda.push((
            short(item, "discordId").ok_or("invalid assigned player")?,
            counters(&item["kda"]).ok_or("invalid OCR KDA")?,
        ));
    }
    let evidence = &trusted["evidence"];
    Ok(Submission {
        number,
        photo,
        fingerprint,
        actor,
        actor_name,
        kda,
        rounds: round(&trusted["rounds"]["score"]),
        evidence: Evidence {
            names: evidence["recognizedNames"].clone(),
            unmatched: evidence["unmatchedNames"].clone(),
            missing: evidence["missingDiscordIds"].clone(),
            rows: evidence["nameRows"].clone(),
        },
    })
}
#[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
pub(crate) fn from_server(
    number: i64,
    photo: crate::axis_ocr_photo::Photo,
    participants: &Value,
    result: &Value,
    actor: String,
    name: Option<String>,
) -> Result<Submission> {
    let effective = Photo {
        meta: PhotoMeta {
            revision: photo.revision,
            width: i64::try_from(photo.width)?,
            height: i64::try_from(photo.height)?,
        },
        png: photo.bytes,
    };
    prepared(number, actor, name, effective, participants, result)
}

fn archived(tx: &Connection, number: i64) -> Result<Option<Archived>> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT CASE WHEN length(CAST(payload AS BLOB))<=1048576 THEN payload END
         FROM axis_archive_matches WHERE number=?1",
            [number],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let match_json: Value = serde_json::from_str(&raw)?;
    if match_json["number"].as_i64() != Some(number) {
        return Err("invalid archived match number".into());
    }
    let teams = match_json["teams"]
        .as_array()
        .ok_or("invalid archived match")?;
    let mut people = Vec::with_capacity(10);
    let mut ordered = Vec::with_capacity(10);
    for (team, items) in teams.iter().enumerate() {
        for value in items["players"]
            .as_array()
            .ok_or("invalid archived match")?
        {
            let id = short(value, "id").ok_or("invalid archived identity")?;
            let name = short(value, "name").ok_or("invalid archived label")?;
            people.push(json!({"discordId":id,"historyName":name,"teamIndex":team}));
            ordered.push((id, name));
        }
    }
    let mut fingerprint = Vec::with_capacity(people.len());
    if people.len() > 1600 {
        return Err("archived roster exceeds limit".into());
    }
    for player in people {
        let team = self::number(&player["teamIndex"], 0, 1600).ok_or("invalid archived team")?;
        fingerprint.push((
            team,
            short(&player, "discordId").ok_or("invalid archived identity")?,
            short(&player, "historyName").ok_or("invalid archived label")?,
        ));
    }
    fingerprint.sort_unstable();
    Ok(Some((fingerprint, ordered)))
}
pub(crate) fn roster_unchanged(tx: &Connection, number: i64, wanted: &Roster) -> Result<bool> {
    Ok(archived(tx, number)?.is_some_and(|(current, _)| current == *wanted))
}

fn kda_row(r: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<Kda> {
    Ok(Kda {
        kills: r.get(offset)?,
        deaths: r.get(offset + 1)?,
        assists: r.get(offset + 2)?,
    })
}
fn round_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Round> {
    Ok(Round {
        a: r.get(0)?,
        b: r.get(1)?,
    })
}
fn published_revision(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT revision FROM axis_preview_state WHERE id=1",
        [],
        |row| row.get(0),
    )
}
pub(crate) fn submit(
    path: &Path,
    x: Submission,
    now: i64,
    admin: bool,
    dry_run: bool,
) -> Result<Outcome> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !admin && !can_submit(&tx, &x.actor) {
        return Ok(Outcome::Forbidden);
    }
    let Some((fingerprint, ordered)) = archived(&tx, x.number)? else {
        return Ok(Outcome::Missing);
    };
    if fingerprint != x.fingerprint {
        return Ok(Outcome::Stale);
    }
    let by_name: HashMap<&str, &str> = ordered
        .iter()
        .map(|(id, name)| (id.as_str(), name.as_str()))
        .collect();
    let number = x.number;
    let photo = &x.photo.meta;
    let rev = &photo.revision;
    let previous:Option<String>=tx.query_row("SELECT processing_status FROM axis_match_submissions WHERE match_number=?1 AND photo_revision=?2",
        params![number,rev],|r|r.get(0)).optional()?;
    let duplicate = previous.as_deref().is_some_and(|s| s != "captured");
    let primary: Option<String> = tx
        .query_row(
            "SELECT revision FROM axis_match_photos WHERE match_number=?1",
            [number],
            |r| r.get(0),
        )
        .optional()?;
    let replace =
        !duplicate && (previous.as_deref() != Some("captured") || primary.as_ref() == Some(rev));
    let before = published_revision(&tx)?;
    let mut changed = false;
    let mut conflicts = Vec::<Value>::new();
    let mut round_conflict = Value::Null;
    if !duplicate {
        for (id, new) in &x.kda {
            let old=tx.query_row("SELECT kills,deaths,assists FROM axis_match_kda WHERE match_number=?1 AND discord_id=?2",
                params![number,id],|r|kda_row(r,0)).optional()?;
            if let Some(old) = old {
                if old != *new {
                    conflicts.push(json!({"discordId":id,"name":by_name[id.as_str()],"existing":old,"incoming":new}));
                }
            } else {
                tx.execute("INSERT INTO axis_match_kda(match_number,discord_id,kills,deaths,assists) VALUES(?1,?2,?3,?4,?5)",
                    params![number,id,new.kills,new.deaths,new.assists])?;
                changed = true;
            }
        }
        if let Some(new) = x.rounds {
            let old = tx
                .query_row(
                    "SELECT team_a,team_b FROM axis_match_rounds WHERE match_number=?1",
                    [number],
                    round_row,
                )
                .optional()?;
            if let Some(old) = old {
                if old != new {
                    round_conflict = json!({"existing":old,"incoming":new});
                }
            } else {
                tx.execute(
                    "INSERT INTO axis_match_rounds(match_number,team_a,team_b) VALUES(?1,?2,?3)",
                    params![number, new.a, new.b],
                )?;
                changed = true;
            }
        }
        if replace && primary.as_ref().is_some_and(|id| id != rev) {
            // Preserve a legacy primary with an in-database copy so its bytes never enter Rust heap.
            tx.execute("INSERT OR IGNORE INTO axis_match_submissions(match_number,photo_revision,width,height,data,
                recognized_names,unmatched_names,missing_discord_ids,conflicts,round_conflict,google_sub,uploaded_at)
                SELECT match_number,revision,width,height,data,'[]','[]','[]','[]',NULL,'legacy',0
                FROM axis_match_photos WHERE match_number=?1",[number])?;
        }
        tx.execute("INSERT INTO axis_match_submissions(match_number,photo_revision,width,height,data,recognized_names,
            unmatched_names,missing_discord_ids,conflicts,round_conflict,google_sub,uploaded_at)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
            ON CONFLICT(match_number,photo_revision) DO UPDATE SET recognized_names=excluded.recognized_names,
            unmatched_names=excluded.unmatched_names,missing_discord_ids=excluded.missing_discord_ids,conflicts=excluded.conflicts,
            round_conflict=excluded.round_conflict,processing_status='processed'
            WHERE axis_match_submissions.processing_status='captured'",
            params![number,rev,photo.width,photo.height,x.photo.png,x.evidence.names.to_string(),x.evidence.unmatched.to_string(),
                x.evidence.missing.to_string(),serde_json::to_string(&conflicts)?,
                (!round_conflict.is_null()).then(||round_conflict.to_string()),x.actor,now])?;
        if !x.actor.starts_with("discord_") {
            tx.execute("INSERT INTO axis_google_accounts(google_sub,name) VALUES(?1,?2)
                ON CONFLICT(google_sub) DO UPDATE SET name=excluded.name WHERE name IS NOT excluded.name",
                params![x.actor,x.actor_name])?;
        }
    }
    let mut rows = x.evidence.rows;
    if duplicate && let Some(entries) = rows.as_array_mut() {
        for entry in entries {
            if let Some(values) = entry.as_object_mut() {
                values.remove("matchedDiscordId");
            }
        }
    }
    tx.execute("INSERT OR IGNORE INTO axis_match_submission_name_rows(match_number,photo_revision,name_rows) VALUES(?1,?2,?3)",
        params![number,rev,rows.to_string()])?;
    if replace {
        tx.execute("INSERT INTO axis_match_photos(match_number,revision,width,height,data) VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(match_number) DO UPDATE SET revision=excluded.revision,width=excluded.width,height=excluded.height,data=excluded.data",
            params![number,rev,photo.width,photo.height,x.photo.png])?;
    }
    if changed {
        let after = published_revision(&tx)?;
        if after <= before {
            return Err("AXIS submission did not invalidate its forecast revision".into());
        }
        axis_archive_publish::rebuild_after_edit(&tx, after)?;
    }
    let rows=tx.prepare("SELECT discord_id,kills,deaths,assists FROM axis_match_kda WHERE match_number=?1 ORDER BY discord_id")?
        .query_map([number],|r|Ok((r.get::<_,String>(0)?,kda_row(r,1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let known = rows
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<HashSet<_>>();
    let missing = ordered
        .iter()
        .filter(|(id, _)| !known.contains(id.as_str()))
        .map(|(id, name)| json!({"discordId":id,"name":name}))
        .collect::<Vec<_>>();
    let saved_rounds = tx
        .query_row(
            "SELECT team_a,team_b FROM axis_match_rounds WHERE match_number=?1",
            [number],
            round_row,
        )
        .optional()?;
    let preview = tx
        .query_row(
            "SELECT revision,width,height FROM axis_match_photos WHERE match_number=?1",
            [number],
            |r| {
                Ok(PhotoMeta {
                    revision: r.get(0)?,
                    width: r.get(1)?,
                    height: r.get(2)?,
                })
            },
        )
        .optional()?;
    let response = json!({"players":rows.iter().map(|(id,kda)|json!({"discordId":id,"kda":kda})).collect::<Vec<_>>(),
        "rounds":saved_rounds,"photo":preview,"conflicts":conflicts,"roundConflict":round_conflict,"missingPlayers":missing});
    if dry_run {
        tx.rollback()?;
    } else {
        tx.commit()?;
    }
    Ok(Outcome::Saved(response))
}
pub(crate) fn run(args: &[String]) -> Result<Value> {
    let [path, mode, now] = args else {
        return Err("usage: store-axis-upload <prepared database> (--dry-run|--apply) <now-ms> < trusted-output.json".into());
    };
    let dry_run = match mode.as_str() {
        "--dry-run" => true,
        "--apply" => false,
        _ => return Err("select --dry-run or --apply".into()),
    };
    let now = now.parse::<i64>()?;
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err("AXIS submission exceeds input limit".into());
    }
    let input: Value = serde_json::from_slice(&bytes)?;
    let work = parse(&input)?;
    let admin = env::var("ADMIN_GOOGLE_SUB").is_ok_and(|s| s == work.actor);
    Ok(
        match submit(Path::new(path), work, now, admin, dry_run).unwrap_or(Outcome::Unavailable) {
            Outcome::Saved(result) => result,
            Outcome::Forbidden => json!({"error":"Forbidden"}),
            Outcome::Missing => json!({"error":"match_not_found"}),
            Outcome::Stale => json!({"error":"submission_conflict"}),
            Outcome::Unavailable => json!({"error":"ocr_unavailable"}),
        },
    )
}

#[cfg(feature = "axis-ocr-vips")]
mod capture {
    use super::*;
    use crate::axis_ocr_photo::{self, PhotoError};

    struct Request {
        number: i64,
        actor: String,
        data: String,
    }
    fn output(number: i64, photo: &PhotoMeta) -> Value {
        json!({"ok":true,"captured":true,"matchNumber":number,"photo":photo})
    }
    fn fail(id: &str) -> Value {
        json!({"error":id})
    }
    fn capture(
        path: &Path,
        vips: &Path,
        input: Request,
        now: i64,
        override_acl: bool,
        dry_run: bool,
    ) -> Result<Value> {
        let id = input.number;
        let account = &input.actor;
        let (fingerprint, ordered) = {
            let db = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            if !override_acl && !can_submit(&db, account) {
                return Ok(fail("Forbidden"));
            }
            let Some(found) = archived(&db, id)? else {
                return Ok(fail("match_not_found"));
            };
            found
        };
        let photo = match axis_ocr_photo::capture(vips, &input.data) {
            Ok(Some(photo)) => photo,
            Ok(None) => return Ok(fail("not_scoreboard")),
            Err(PhotoError::TooLarge) => return Ok(fail("photo_too_large")),
            Err(PhotoError::Invalid) => return Ok(fail("invalid_submission")),
            Err(PhotoError::Unavailable) => return Ok(fail("ocr_unavailable")),
        };
        let meta = PhotoMeta {
            revision: photo.revision,
            width: i64::try_from(photo.width)?,
            height: i64::try_from(photo.height)?,
        };
        let mut db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(250))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !override_acl && !can_submit(&tx, account) {
            return Ok(fail("Forbidden"));
        }
        let Some((current, _)) = archived(&tx, id)? else {
            return Ok(fail("match_not_found"));
        };
        if current != fingerprint {
            return Ok(fail("submission_conflict"));
        }
        let prior:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM axis_match_submissions WHERE match_number=?1 AND photo_revision=?2)",
            params![id,meta.revision],|row|row.get(0))?;
        if !prior {
            tx.execute("INSERT OR IGNORE INTO axis_match_submissions(match_number,photo_revision,width,height,data,
                recognized_names,unmatched_names,missing_discord_ids,conflicts,round_conflict,google_sub,uploaded_at)
                SELECT match_number,revision,width,height,data,'[]','[]','[]','[]',NULL,'legacy',0
                FROM axis_match_photos WHERE match_number=?1 AND revision<>?2", params![id,meta.revision])?;
            let missing =
                serde_json::to_string(&ordered.iter().map(|(id, _)| id).collect::<Vec<_>>())?;
            tx.execute("INSERT INTO axis_match_submissions(match_number,photo_revision,width,height,data,recognized_names,
                unmatched_names,missing_discord_ids,conflicts,round_conflict,google_sub,uploaded_at,processing_status)
                VALUES(?1,?2,?3,?4,?5,'[]','[]',?6,'[]',NULL,?7,?8,'captured')",
                params![id,meta.revision,meta.width,meta.height,photo.bytes,missing,account,now])?;
            tx.execute("INSERT INTO axis_match_photos(match_number,revision,width,height,data) VALUES(?1,?2,?3,?4,?5)
                ON CONFLICT(match_number) DO UPDATE SET revision=excluded.revision,width=excluded.width,height=excluded.height,data=excluded.data",
                params![id,meta.revision,meta.width,meta.height,photo.bytes])?;
        }
        if dry_run {
            tx.rollback()?;
        } else {
            tx.commit()?;
        }
        Ok(output(id, &meta))
    }
    #[cfg(feature = "axis-ocr-onnx")]
    pub(super) fn service(
        path: &Path,
        vips: &Path,
        number: i64,
        actor: String,
        data: String,
        now: i64,
    ) -> Value {
        capture(
            path,
            vips,
            Request {
                number,
                actor,
                data,
            },
            now,
            true,
            false,
        )
        .unwrap_or_else(|_| fail("ocr_unavailable"))
    }
    pub(super) fn run(args: &[String]) -> Result<Value> {
        let [database, mode, now, vips] = args else {
            return Err("usage: capture-axis-upload <prepared database> (--dry-run|--apply) <now-ms> <absolute libvips> < input.json".into());
        };
        let dry_run = match mode.as_str() {
            "--dry-run" => true,
            "--apply" => false,
            _ => return Err("select --dry-run or --apply".into()),
        };
        let now = now.parse::<i64>()?;
        let mut input = Vec::new();
        std::io::stdin()
            .take(MAX_INPUT + 1)
            .read_to_end(&mut input)?;
        if input.len() as u64 > MAX_INPUT {
            return Err("AXIS capture exceeds input limit".into());
        }
        let raw: Value = serde_json::from_slice(&input)?;
        let number =
            number(&raw["matchNumber"], 1, 9_007_199_254_740_991).ok_or("invalid match number")?;
        let actor = short(&raw["actor"], "sub")
            .filter(|s| valid_subject(s))
            .ok_or("invalid actor")?;
        let data = raw["photoData"]
            .as_str()
            .ok_or("invalid encoded photo")?
            .into();
        let admin = env::var("ADMIN_GOOGLE_SUB").is_ok_and(|s| s == actor);
        Ok(capture(
            Path::new(database),
            Path::new(vips),
            Request {
                number,
                actor,
                data,
            },
            now,
            admin,
            dry_run,
        )
        .unwrap_or_else(|_| fail("ocr_unavailable")))
    }
}
#[cfg(feature = "axis-ocr-vips")]
pub(crate) fn capture_cli(args: &[String]) -> Result<Value> {
    capture::run(args)
}

#[cfg(all(feature = "axis-ocr-onnx", feature = "axis-ocr-vips"))]
pub(crate) fn capture_service(
    path: &Path,
    vips: &Path,
    number: i64,
    actor: String,
    data: String,
    now: i64,
) -> Value {
    capture::service(path, vips, number, actor, data, now)
}
