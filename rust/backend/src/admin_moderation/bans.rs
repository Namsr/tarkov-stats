//! Manual moderation uses an authoritative rollback-journal commit and a
//! separate idempotent projection into the two WAL public-profile databases.
use super::{App, SCHEMA, authorized_json, error, moderation, private};
use crate::{config, now_ms};
use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};

const BAN_SCHEMA:&str="CREATE TABLE IF NOT EXISTS bans_db.banned_accounts (
    aid INTEGER PRIMARY KEY, first_banned_at INTEGER NOT NULL, last_confirmed_at INTEGER NOT NULL,
    source TEXT, raw_status TEXT, reason TEXT, profile_updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS bans_db.ban_confirmations (
    id INTEGER PRIMARY KEY AUTOINCREMENT, aid INTEGER NOT NULL REFERENCES banned_accounts(aid) ON DELETE CASCADE,
    confirmed_at INTEGER NOT NULL, source TEXT, raw_status TEXT, reason TEXT
);
CREATE TABLE IF NOT EXISTS players_db.excluded_players(aid INTEGER PRIMARY KEY,reason TEXT NOT NULL,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS progression_db.excluded_players(aid INTEGER PRIMARY KEY,reason TEXT NOT NULL,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS progression_db.upstream_ban_confirmations (
    aid INTEGER NOT NULL, mode TEXT NOT NULL, cycle_id TEXT NOT NULL,source TEXT NOT NULL,confirmed_at INTEGER NOT NULL,
    PRIMARY KEY (aid,mode,cycle_id,source)
);
CREATE INDEX IF NOT EXISTS progression_db.idx_upstream_ban_confirmations_aid ON upstream_ban_confirmations(aid);";
const PROFILES: &str = "SELECT EXISTS(SELECT 1 FROM progression_db.sqlite_schema WHERE name='player_profiles' AND type='table')";
#[derive(Clone, Copy)]
enum Action<'a> {
    Ban(&'a str),
    Restore,
}
enum Failure {
    NotFound,
    Conflict(&'static str),
    Storage,
}
impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}
type Result<T> = std::result::Result<T, Failure>;

fn attach(db: &Connection, schema: &str, path: &Path) -> Result<()> {
    let path = std::path::absolute(path).map_err(|_| Failure::Storage)?;
    let mut url = url::Url::from_file_path(path).map_err(|_| Failure::Storage)?;
    url.query_pairs_mut().append_pair("mode", "rw");
    db.execute(&format!("ATTACH DATABASE ?1 AS {schema}"), [url.as_str()])?;
    Ok(())
}

fn ready(db: &Connection) -> Result<()> {
    for name in ["main", "bans_db"] {
        let journal: String =
            db.query_row(&format!("PRAGMA {name}.journal_mode"), [], |r| r.get(0))?;
        let sync: i64 = db.query_row(&format!("PRAGMA {name}.synchronous"), [], |r| r.get(0))?;
        if !matches!(journal.as_str(), "delete" | "truncate" | "persist") || sync == 0 {
            return Err(Failure::Storage);
        }
    }
    Ok(())
}
fn open(app: &App) -> Result<Connection> {
    let db =
        Connection::open_with_flags(&app.db, OpenFlags::default() | OpenFlags::SQLITE_OPEN_URI)?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.pragma_update(None, "foreign_keys", true)?;
    attach(&db, "bans_db", &app.bans)?;
    attach(&db, "players_db", &app.players)?;
    attach(&db, "progression_db", &app.progression)?;
    ready(&db)?;
    Ok(db)
}

fn evidence(db: &Connection, aid: i64) -> rusqlite::Result<(bool, bool)> {
    // At least one provenance row is a confirmed ban; any NULL/foreign
    // source makes it ineligible for a manual restore.
    db.query_row(
        "SELECT COUNT(*)>0,COALESCE(MAX(source IS NULL OR source<>'admin_manual'),0) FROM (
       SELECT source FROM bans_db.banned_accounts WHERE aid=?1
       UNION ALL SELECT source FROM bans_db.ban_confirmations WHERE aid=?1
       UNION ALL SELECT source FROM progression_db.upstream_ban_confirmations WHERE aid=?1)",
        [aid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}
fn projection(db: &Connection, aid: i64, at: i64, profiles: bool) -> rusqlite::Result<()> {
    let (banned, _) = evidence(db, aid)?;
    if banned {
        for name in ["players_db", "progression_db"] {
            db.execute(
                &format!(
                    "INSERT OR IGNORE INTO {name}.excluded_players(aid,reason,created_at)
                VALUES(?1,'admin_manual',?2)"
                ),
                params![aid, at],
            )?;
        }
    } else {
        for name in ["players_db", "progression_db"] {
            db.execute(
                &format!(
                    "DELETE FROM {name}.excluded_players WHERE aid=?1 AND reason='admin_manual'"
                ),
                [aid],
            )?;
        }
    }
    if profiles {
        db.execute(
            "UPDATE progression_db.player_profiles SET confirmed_banned=?2 WHERE aid=?1",
            params![aid, banned],
        )?;
    }
    Ok(())
}
fn prepare_one(db: &Connection, aid: i64, at: i64, profiles: bool) -> rusqlite::Result<()> {
    let known:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM bans_db.banned_accounts WHERE aid=?1 AND source='admin_manual'
        UNION ALL SELECT 1 FROM players_db.excluded_players WHERE aid=?1 AND reason='admin_manual'
        UNION ALL SELECT 1 FROM progression_db.excluded_players WHERE aid=?1 AND reason='admin_manual')",
        [aid],|r|r.get(0))?;
    if known {
        projection(db, aid, at, profiles)?;
    }
    if profiles {
        db.execute("INSERT OR IGNORE INTO progression_db.upstream_ban_confirmations(aid,mode,cycle_id,source,confirmed_at)
           SELECT p.aid,p.mode,p.cycle_id,'legacy_unknown',0 FROM progression_db.player_profiles p
           WHERE p.aid=?1 AND p.confirmed_banned=1 AND NOT EXISTS(SELECT 1 FROM progression_db.excluded_players e
           WHERE e.aid=p.aid AND e.reason='admin_manual')",[aid])?;
    }
    Ok(())
}
fn apply(app: &App, aid: i64, act: Action<'_>) -> Result<Value> {
    let at = now_ms();
    let mut db = open(app)?;
    let profiles: bool = db.query_row(PROFILES, [], |r| r.get(0))?;
    {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(BAN_SCHEMA)?;
        prepare_one(&tx, aid, at, profiles)?;
        tx.commit()?;
    }
    {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ready(&tx)?;
        let (present, upstream) = evidence(&tx, aid)?;
        if upstream {
            return Err(Failure::Conflict(match act {
                Action::Ban(_) => "account has an upstream ban confirmation",
                Action::Restore => "upstream bans cannot be restored by an administrator",
            }));
        }
        let (label, next, previous) = match act {
            Action::Ban(reason) => {
                let previous = tx
                    .query_row(
                        "SELECT status FROM admin_reviews WHERE aid=?1",
                        [aid],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .unwrap_or_else(|| "new".into());
                tx.execute("INSERT INTO bans_db.banned_accounts(aid,first_banned_at,last_confirmed_at,source,raw_status,reason,profile_updated_at)
                  VALUES(?1,?2,?2,'admin_manual','confirmed_by_admin',?3,0) ON CONFLICT(aid) DO UPDATE SET
                  last_confirmed_at=excluded.last_confirmed_at,source=excluded.source,raw_status=excluded.raw_status,reason=excluded.reason",
                  params![aid,at,reason])?;
                tx.execute("INSERT INTO bans_db.ban_confirmations(aid,confirmed_at,source,raw_status,reason)
                  VALUES(?1,?2,'admin_manual','confirmed_by_admin',?3)",params![aid,at,reason])?;
                ("ban", "confirmed", previous)
            }
            Action::Restore => {
                if !present {
                    return Err(Failure::NotFound);
                }
                tx.execute("DELETE FROM bans_db.banned_accounts WHERE aid=?1", [aid])?;
                ("restore", "reviewed", "confirmed".into())
            }
        };
        tx.execute(
            "INSERT INTO admin_reviews(aid,status,note,updated_at) VALUES(?1,?2,NULL,?3)
            ON CONFLICT(aid) DO UPDATE SET status=excluded.status,updated_at=excluded.updated_at",
            params![aid, next, at],
        )?;
        tx.execute(
            "INSERT INTO admin_audit_log(aid,action,previous_status,next_status,detail,created_at)
            VALUES(?1,?2,?3,?4,NULL,?5)",
            params![aid, label, previous, next, at],
        )?;
        // Never alter the WAL projections in the two-authority commit.
        tx.commit()?;
    }
    {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        projection(&tx, aid, at, profiles)?;
        tx.commit()?;
    }
    Ok(json!({"ok":true,"moderation":moderation(app,&db,aid)?}))
}

pub(super) fn schedule_repair(app: &Arc<App>) {
    let app = app.clone();
    tokio::spawn(async move {
        // A concurrent sync can briefly own a WAL writer at startup.
        // Leave the authoritative data alone and retry projection repair.
        for delay in [0, 250, 1_000] {
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            let job = app.clone();
            if tokio::task::spawn_blocking(move || reconcile(&job))
                .await
                .is_ok_and(|result| result.is_ok())
            {
                return;
            }
        }
        eprintln!("manual ban projection startup repair unavailable");
    });
}

fn reconcile(app: &App) -> Result<()> {
    let mut db = open(app)?;
    let profiles: bool = db.query_row(PROFILES, [], |r| r.get(0))?;
    {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(BAN_SCHEMA)?;
        tx.commit()?;
    }
    let mut after = 0_i64;
    loop {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows = {
            let mut statement=tx.prepare("SELECT aid,MIN(at) FROM (
                SELECT aid,last_confirmed_at at FROM bans_db.banned_accounts WHERE source='admin_manual' AND aid>?1
                UNION ALL SELECT aid,created_at FROM players_db.excluded_players WHERE reason='admin_manual' AND aid>?1
                UNION ALL SELECT aid,created_at FROM progression_db.excluded_players WHERE reason='admin_manual' AND aid>?1
                ) GROUP BY aid ORDER BY aid LIMIT 100")?;
            statement
                .query_map([after], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let empty = rows.is_empty();
        for (aid, at) in rows {
            projection(&tx, aid, at, profiles)?;
            after = aid;
        }
        tx.commit()?;
        if empty {
            return Ok(());
        }
    }
}
async fn route(app: Arc<App>, req: Request, restore: bool) -> Response {
    let invalid = if restore {
        "Invalid restore confirmation"
    } else {
        "Invalid ban confirmation"
    };
    let body = match authorized_json(&app, req).await {
        Ok(Some(value)) => value,
        Ok(None) => return error(StatusCode::BAD_REQUEST, invalid),
        Err(response) => return *response,
    };
    let Some(aid) = body["aid"]
        .as_f64()
        .filter(|n| {
            (1. ..=9_007_199_254_740_991.).contains(n)
                && n.fract() == 0.
                && body["confirmAid"].as_f64() == Some(*n)
        })
        .map(|n| n as i64)
    else {
        return error(StatusCode::BAD_REQUEST, invalid);
    };
    let reason = if restore {
        None
    } else {
        let Some(reason) = body["reason"]
            .as_str()
            .map(config::trim)
            .filter(|s| !s.is_empty())
        else {
            return error(StatusCode::BAD_REQUEST, invalid);
        };
        if reason.encode_utf16().count() > 500 {
            return error(StatusCode::BAD_REQUEST, "text is too long");
        }
        Some(reason.to_owned())
    };
    let generic = || {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            if restore {
                "Restore failed"
            } else {
                "Ban failed"
            },
        )
    };
    let Ok(permit) = app.gate.clone().try_acquire_owned() else {
        return generic();
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        apply(
            &app,
            aid,
            reason.as_deref().map_or(Action::Restore, Action::Ban),
        )
    })
    .await
    {
        Ok(Ok(dto)) => private(StatusCode::OK, dto),
        Ok(Err(Failure::NotFound)) => error(StatusCode::NOT_FOUND, "ban not found"),
        Ok(Err(Failure::Conflict(text))) => error(StatusCode::CONFLICT, text),
        _ => generic(),
    }
}
pub(super) async fn confirm(State(app): State<Arc<App>>, req: Request) -> Response {
    route(app, req, false).await
}
pub(super) async fn restore(State(app): State<Arc<App>>, req: Request) -> Response {
    route(app, req, true).await
}
pub(super) async fn options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    res.headers_mut()
        .insert("allow", HeaderValue::from_static("OPTIONS, POST"));
    res
}
