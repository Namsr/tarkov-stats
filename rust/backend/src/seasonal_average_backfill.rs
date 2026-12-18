use crate::{config, now_ms};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{env, error::Error, path::Path, time::Duration};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const ENDPOINT: &str = "/api/operator/seasonal/profile-sync";
const MAX_ACHIEVEMENTS: usize = 8 * 1024 * 1024;

struct Profile {
    aid: i64,
    version: i64,
}

fn select(db: &Connection, cycle: &str, limit: i64) -> rusqlite::Result<Vec<Profile>> {
    let mut statement = db.prepare(
        "SELECT aid,profile_updated_at FROM player_profiles
         WHERE mode='seasonal' AND cycle_id=?1 AND confirmed_banned=0 ORDER BY aid LIMIT ?2",
    )?;
    statement
        .query_map(params![cycle, limit], |row| {
            Ok(Profile {
                aid: row.get(0)?,
                version: row.get(1)?,
            })
        })?
        .collect()
}

// Backfill intentionally resets terminal task errors. Keep the ordinary
// scanner UPSERT separate and unchanged (SQLite UPDATE-OF triggers distinguish it).
fn enqueue(
    db: &Connection,
    cycle: &str,
    profile: &Profile,
    kind: &str,
    at: i64,
) -> rusqlite::Result<()> {
    let (priority, previous) = if kind == "profile" {
        (1, Some(profile.version))
    } else {
        (2, None)
    };
    db.execute("INSERT INTO scan_tasks(mode,cycle_id,aid,kind,priority,state,previous_profile_updated_at,
        available_at,created_at,updated_at) VALUES('seasonal',?1,?2,?3,?4,'queued',?5,?6,?6,?6)
        ON CONFLICT(mode,cycle_id,aid,kind) DO UPDATE SET
          priority=MIN(scan_tasks.priority,excluded.priority),
          previous_profile_updated_at=COALESCE(excluded.previous_profile_updated_at,scan_tasks.previous_profile_updated_at),
          available_at=MIN(scan_tasks.available_at,excluded.available_at),
          state=CASE WHEN scan_tasks.state IN ('queued','leased') THEN scan_tasks.state ELSE 'queued' END,
          lease_owner=CASE WHEN scan_tasks.state='leased' THEN scan_tasks.lease_owner ELSE NULL END,
          leased_until=CASE WHEN scan_tasks.state='leased' THEN scan_tasks.leased_until ELSE NULL END,
          consecutive_errors=CASE WHEN scan_tasks.state IN ('queued','leased') THEN scan_tasks.consecutive_errors ELSE 0 END,
          updated_at=excluded.updated_at",
        params![cycle,profile.aid,kind,priority,previous,at])?;
    Ok(())
}

fn run_batch(
    db: &mut Connection,
    players: Option<&Connection>,
    cycle: &str,
    limit: i64,
    at: i64,
) -> Result<(Vec<Profile>, usize)> {
    // One writer epoch: select the eligible rows, queue both tasks, and enrich
    // stored records from a read-only Regular source. No candidate/panel writes.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let profiles = select(&tx, cycle, limit)?;
    if profiles.is_empty() {
        tx.commit()?;
        return Ok((profiles, 0));
    }
    let mut existing = players
        .map(|db| {
            db.prepare("SELECT hours,achievements,profile_updated_at FROM players WHERE aid=?1")
        })
        .transpose()?;
    let mut enrich = tx.prepare(
        "UPDATE player_profiles SET
          lifetime_pvp_hours=CASE WHEN linked_pvp_profile_updated_at IS NULL OR linked_pvp_profile_updated_at<=?6
            THEN ?3 ELSE lifetime_pvp_hours END,
          linked_pvp_achievements=CASE WHEN linked_pvp_profile_updated_at IS NULL OR linked_pvp_profile_updated_at<=?6
            THEN ?4 ELSE linked_pvp_achievements END,
          linked_pvp_achievement_count=CASE WHEN linked_pvp_profile_updated_at IS NULL OR linked_pvp_profile_updated_at<=?6
            THEN ?5 ELSE linked_pvp_achievement_count END,
          linked_pvp_profile_updated_at=CASE WHEN linked_pvp_profile_updated_at IS NULL OR linked_pvp_profile_updated_at<=?6
            THEN ?6 ELSE linked_pvp_profile_updated_at END
         WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2 AND confirmed_banned=0",
    )?;
    let mut enriched = 0;
    for p in &profiles {
        enqueue(&tx, cycle, p, "profile", at)?;
        enqueue(&tx, cycle, p, "linked_pvp", at)?;
        let Some(existing) = existing.as_mut() else {
            continue;
        };
        let row = existing
            .query_row([p.aid], |r| {
                Ok((
                    r.get::<_, Option<f64>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            })
            .optional()?;
        let Some((Some(hours), ach, Some(version))) = row else {
            continue;
        };
        if !hours.is_finite() || hours < 0.0 || version <= 0 {
            continue;
        }
        let ach = ach.as_deref().unwrap_or("[]");
        if ach.len() > MAX_ACHIEVEMENTS {
            return Err("stored Regular achievements exceed backfill size limit".into());
        }
        // Keep the legacy malformed/filtered JSON and duplicate-ID behavior.
        let ids = serde_json::from_str::<Vec<Value>>(ach).unwrap_or_default();
        let ids = ids.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        let count = i64::try_from(ids.len())?;
        enrich.execute(params![
            cycle,
            p.aid,
            hours,
            serde_json::to_string(&ids)?,
            count,
            version
        ])?;
        // The old report counts valid source rows, even a CAS no-op.
        enriched += 1;
    }
    drop(enrich);
    tx.commit()?;
    Ok((profiles, enriched))
}

fn path(var: &str, fallback: &str) -> std::path::PathBuf {
    env::var_os(var)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| fallback.into())
        .into()
}

fn settings() -> Result<(String, i64)> {
    let cycle = config::cycle(&env::var("SEASONAL_CYCLE_ID")?).ok_or("invalid Seasonal cycle")?;
    let start = config::timestamp(&env::var("SEASONAL_STARTS_AT")?)
        .filter(|value| *value > 0)
        .ok_or("invalid Seasonal start")?;
    let end = env::var("SEASONAL_ENDS_AT").unwrap_or_default();
    if !end.is_empty() && config::timestamp(&end).is_none_or(|value| value <= start) {
        return Err("invalid Seasonal end".into());
    }
    if !matches!(
        env::var("SEASONAL_UPSTREAM_CONTRACT").as_deref(),
        Ok("game_mode" | "profile_section" | "direct_profile")
    ) {
        return Err("Seasonal upstream contract is required".into());
    }
    let source = env::var("SEASONAL_COLLECTION_SOURCE").unwrap_or_default();
    if !source.trim().is_empty() && !matches!(source.as_str(), "operator" | "json_feed") {
        return Err("invalid Seasonal collection source".into());
    }
    let limit = env::var("SEASONAL_BACKFILL_LIMIT").unwrap_or_default();
    let limit = if limit.trim().is_empty() {
        -1
    } else {
        let n = limit
            .trim()
            .parse::<i64>()
            .map_err(|_| "invalid backfill limit")?;
        if n > 0 { n } else { -1 }
    };
    Ok((cycle, limit))
}

fn open(path: &Path, mode: OpenFlags) -> Result<Connection> {
    let db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_secs(30))?;
    Ok(db)
}

struct Fetch {
    endpoint: url::Url,
    secret: String,
}

fn fetch_settings() -> Result<Option<Fetch>> {
    if env::var("SEASONAL_BACKFILL_FETCH").as_deref() != Ok("true") {
        return Ok(None);
    }
    let base = env::var("SEASONAL_PROFILE_SYNC_BASE_URL")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            env::var("REGULAR_PROFILE_SYNC_BASE_URL")
                .ok()
                .filter(|v| !v.is_empty())
        });
    let secret = env::var("PROFILE_REFRESH_SECRET").unwrap_or_default();
    let Some(base) = base.filter(|_| secret.encode_utf16().count() >= 32) else {
        return Ok(None);
    };
    let base = url::Url::parse(&base).map_err(|_| "invalid Seasonal operator URL")?;
    let internal = matches!(
        base.host_str(),
        Some("web" | "localhost" | "127.0.0.1" | "[::1]")
    );
    if !(base.scheme() == "https" || base.scheme() == "http" && internal)
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
    {
        return Err("unsupported Seasonal operator origin".into());
    }
    let endpoint = base
        .join(ENDPOINT)
        .map_err(|_| "invalid Seasonal operator URL")?;
    Ok(Some(Fetch { endpoint, secret }))
}

async fn fetch_selected(fetch: Fetch, cycle: &str, profiles: &[Profile]) -> Result<Value> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .user_agent("tarkovstats.ru")
        .build()
        .map_err(|_| "Seasonal operator client unavailable")?;
    let mut completed = 0;
    for p in profiles {
        let body = serde_json::to_string(&json!({
            "aid":p.aid, "cycleId":cycle, "expectedUpdatedAt":p.version
        }))?;
        let response = client
            .post(fetch.endpoint.clone())
            .bearer_auth(&fetch.secret)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| "Seasonal operator request failed after queue committed")?;
        if response.status().is_success() || response.status().as_u16() == 409 {
            completed += 1;
        }
    }
    Ok(json!({"attempted":profiles.len(),"completed":completed,"skipped":0}))
}

fn job() -> Result<Value> {
    if env::args_os().nth(2).is_some() {
        return Err(
            "usage: tarkov-backend backfill-seasonal-average (configured by environment)".into(),
        );
    }
    let (cycle, limit) = settings()?;
    let fetch = fetch_settings()?;
    let progression = path(
        "PROGRESSION_SQLITE_PATH",
        &env::var("PROGRESSION_DB_PATH")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/data/progression.db".into()),
    );
    let players = path("SQLITE_PATH", "/data/players.db");
    let regular = if players != progression && players.try_exists()? {
        Some(open(&players, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
    } else {
        None
    };
    let mut db = open(&progression, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // Supported native packaging requires an existing initialized store.
    let (profiles, enriched) = run_batch(&mut db, regular.as_ref(), &cycle, limit, now_ms())?;
    drop(db);
    drop(regular);
    let count = profiles.len();
    let report = if let Some(fetch) = fetch {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(fetch_selected(fetch, &cycle, &profiles))?
    } else {
        json!({"attempted":0,"completed":0,"skipped":count})
    };
    Ok(
        json!({"cycleId":cycle,"selected":count,"profileTasks":count,"linkedTasks":count,
              "enriched":enriched,"fetch":report,"idempotent":true}),
    )
}

pub(crate) fn run() -> i32 {
    match job() {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(error) => {
            eprintln!("Seasonal average backfill failed: {error}");
            1
        }
    }
}
