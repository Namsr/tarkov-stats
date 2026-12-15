//! Arena refresh; all ten scopes and the common cursor commit together.
use super::{
    ARENA_PVE_SCAN_CUTOFF_MS,
    candidate::{self, Config, Primary},
    full_writer::{self, Failure, Header, Metadata, Record, SourceCursor},
    profile_journal,
    rank::score::Formula,
    source::arena_source,
    standard_publish::{
        FORMULA_VERSION, calibrate_rows, formula_json, full_reason, now, number, parse_formula,
        same_file,
    },
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

struct ArenaSettings<'a> {
    activity_cutoff: i64,
    min: i64,
    last_hero_min: i64,
    season: &'a str,
    season_confirmed: bool,
}
fn source_cursor(db: &Connection) -> Result<Option<i64>, Failure> {
    let exists=db.query_row("SELECT EXISTS(SELECT 1 FROM players_db.sqlite_schema WHERE type='table' AND name='leaderboard_profile_changes')",
        [],|row|row.get::<_,bool>(0))?;
    if exists {
        Ok(Some(db.query_row(
            "SELECT COALESCE(MAX(change_id),0) FROM players_db.leaderboard_profile_changes",
            [],
            |row| row.get(0),
        )?))
    } else {
        Ok(None)
    }
}
fn exclusions(db: &Connection) -> Result<String, Failure> {
    let mut statement = db.prepare("SELECT aid FROM players_db.excluded_players ORDER BY aid")?;
    let mut ids = statement.query([])?;
    let mut hash = Sha256::new();
    while let Some(row) = ids.next()? {
        hash.update(format!("{}\n", row.get::<_, i64>(0)?));
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn publish(
    players: &Path,
    publication: &Path,
    settings: ArenaSettings<'_>,
    refresh: bool,
) -> Result<Value, Failure> {
    if !players.is_file() || !publication.is_file() || same_file(players, publication)? {
        return Err(
            "Arena publisher requires distinct existing players and publication databases".into(),
        );
    }
    let started_at = now()?;
    let mut destination = Connection::open_with_flags(
        publication,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    destination.busy_timeout(std::time::Duration::from_secs(5))?;
    let out = destination.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut source = arena_source::open(players)?;
    let tx = source.transaction()?;
    let digest = exclusions(&tx)?;
    let revision = refresh
        .then(|| profile_journal::checked_arena_revision(&tx))
        .transpose()?;
    let cursor = source_cursor(&tx)?;
    let before = arena_source::tabs(&tx, "before-pve", ARENA_PVE_SCAN_CUTOFF_MS)?;
    let after = arena_source::tabs(&tx, "after-pve", ARENA_PVE_SCAN_CUTOFF_MS)?;
    let has_cursor=out.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='leaderboard_source_cursor')",
        [],|row|row.get::<_,bool>(0))?;
    let previous = if has_cursor {
        out.query_row(
            "SELECT change_id FROM leaderboard_source_cursor WHERE mode='arena'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    } else {
        None
    };
    if previous.is_some_and(|previous| cursor.is_none_or(|current| current < previous)) {
        return Err("Arena source journal is missing or precedes the published cursor".into());
    }
    let window = previous.zip(cursor);
    let any_change = if refresh {
        window
            .map(|(after, until)| {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM players_db.leaderboard_profile_changes
            WHERE mode='arena' AND change_id>?1 AND change_id<=?2)",
                    rusqlite::params![after, until],
                    |row| row.get::<_, bool>(0),
                )
            })
            .transpose()?
            .unwrap_or(false)
    } else {
        false
    };
    let initialized=out.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='leaderboard_current')",
        [],|row|row.get::<_,bool>(0))?;
    let mut results = Vec::new();
    for mode in arena_source::MODES {
        let (primary, metric, min) = match mode {
            "blastGang" => (Primary::Arp, "arp", settings.min),
            "lastHero" => (
                Primary::KillsPerMatch,
                "killsPerMatch",
                settings.last_hero_min,
            ),
            _ => (Primary::Performance, "performance", settings.min),
        };
        let season = (mode == "blastGang").then_some(settings.season);
        let confirmed = season.is_some() && settings.season_confirmed;
        for (period, tabs) in [("before-pve", &before), ("after-pve", &after)] {
            let at = now()?;
            let scope = match (season, period) {
                (Some(s), "before-pve") => format!("arena:{mode}:{s}"),
                (Some(s), _) => format!("arena:{mode}:{s}:after-pve"),
                (None, "before-pve") => format!("arena:{mode}"),
                (None, _) => format!("arena:{mode}:after-pve"),
            };
            let config = Config {
                primary_metric: primary,
                minimum_sample: min as f64,
                activity_cutoff_ms: settings.activity_cutoff,
                arp_source_confirmed: confirmed,
            };
            let expected_current = if initialized {
                full_writer::token(&out, &scope)?
            } else {
                None
            };
            let mut params = json!({"scope":scope,"mode":"arena","arenaMode":mode,
                "arenaPeriod":period,"arenaScanCutoffMs":ARENA_PVE_SCAN_CUTOFF_MS,"cycleId":null,"primaryMetric":metric,
                "minimumSample":min,"activityCutoffMs":settings.activity_cutoff,"arpSeasonId":season,
                "arpSourceConfirmed":confirmed,"metricVersion":candidate::METRIC_VERSION,"exclusionFingerprint":digest,
                "backend":"rust","nativeScoreVersion":1});
            if let Some(rev) = revision {
                params["nativeJournalRevision"] = json!(rev);
            }
            let prior = if refresh {
                expected_current.map(|token|
                    out.query_row("SELECT formula_version,params_json FROM leaderboard_generations WHERE scope=?1 AND generation=?2",
                        rusqlite::params![scope,token.generation()],|row|Ok((row.get::<_,i64>(0)?,row.get::<_,String>(1)?))))
                    .transpose()?.map(|(version,value)|(version,serde_json::from_str::<Value>(&value).unwrap_or(Value::Null)))
            } else {
                None
            };
            let mut full = full_reason(refresh, prior.as_ref(), window.is_some(), &params)?;
            if season.is_some()
                && full.is_none()
                && prior
                    .as_ref()
                    .and_then(|(_, saved)| saved["nativeArenaSourceCursor"].as_i64())
                    != previous
            {
                // An inactive BlastGang season can miss changes consumed by another season.
                // The selected BlastGang scopes must cover the shared cursor before any delta.
                full = Some("scope_cursor_drift");
            }
            // This changes on each publication; don't compare it as part of stable policy.
            if let (Some(_), Some(change_id)) = (season, cursor) {
                params["nativeArenaSourceCursor"] = json!(change_id);
            }
            let previous_formula = prior
                .as_ref()
                .map_or(Value::Null, |(_, v)| v["formula"].clone());
            let mut value = if full.is_none() {
                previous_formula
            } else {
                Value::Null
            };
            let mut formula = parse_formula(&value);
            if full.is_some() || formula.is_none() && any_change {
                let weights = calibrate_rows(settings.activity_cutoff, |visit| {
                    arena_source::each(&tx, mode, period, ARENA_PVE_SCAN_CUTOFF_MS, None, visit)
                })?;
                if full.is_none() && weights.is_some() {
                    full = Some("reference_available");
                }
                formula = weights.as_ref().and_then(|values| Formula::new(values));
                value = formula_json(weights);
            }
            let formula_present = !value.is_null();
            params["formula"] = value;
            let source_cursor = (results.len() == 2 * arena_source::MODES.len() - 1)
                .then_some(cursor)
                .flatten()
                .map(|change_id| SourceCursor {
                    mode: "arena".into(),
                    change_id,
                });
            let header = Header {
                scope: scope.clone(),
                expected_current,
                source_cursor,
                started_at: at,
                generated_at: now()?,
                metadata: Metadata {
                    formula_version: FORMULA_VERSION,
                    params,
                    meta: json!({"arenaTabs":tabs}),
                },
            };
            let mut result = if full.is_some() {
                full_writer::stage(&out, header, true, |emit| {
                    arena_source::each(&tx, mode, period, ARENA_PVE_SCAN_CUTOFF_MS, None, |row| {
                        emit(
                            candidate::candidate(row, &config, formula.as_ref(), formula_present)
                                .ok_or("Arena leaderboard candidate is invalid")?,
                        )
                    })
                })
            } else {
                full_writer::incremental::stage(&out, header, true, |emit| {
                    arena_source::changed(
                        &tx,
                        mode,
                        period,
                        ARENA_PVE_SCAN_CUTOFF_MS,
                        window.ok_or("Arena journal window missing")?,
                        |aid, row| match row {
                            Some(row) => match candidate::candidate(
                                row,
                                &config,
                                formula.as_ref(),
                                formula_present,
                            ) {
                                Some(Record::Candidate { member, orders }) => {
                                    emit(aid, Some(member), orders)
                                }
                                _ => Err("invalid Arena leaderboard delta".into()),
                            },
                            None => emit(aid, None, Vec::new()),
                        },
                    )
                })
            }?;
            if refresh {
                result["kind"] = json!(if full.is_some() {
                    "full"
                } else {
                    "incremental"
                });
                result["fullReason"] = json!(full);
            }
            result["scope"] = json!(scope);
            results.push(result);
        }
    }
    let duration = (now()? - started_at).max(0);
    out.commit()?;
    Ok(json!({"durationMs":duration,"kind":if refresh{"refresh"}else{"full"},"scopes":results}))
}
pub(crate) fn run(refresh: bool) -> i32 {
    let mut args = std::env::args_os().skip(2);
    let source = args.next();
    let target = args.next();
    let cutoff = number(args.next());
    let min = number(args.next());
    let last_hero = number(args.next());
    let season = args.next().and_then(|v| {
        let id = v.to_str()?;
        crate::config::cycle(id).filter(|s| s == id)
    });
    let confirmed = args.next().and_then(|v| match v.to_str()? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    });
    let (
        Some(source),
        Some(target),
        Some(activity_cutoff),
        Some(min),
        Some(last_hero_min),
        Some(season),
        Some(confirmed),
        None,
    ) = (
        source,
        target,
        cutoff,
        min,
        last_hero,
        season,
        confirmed,
        args.next(),
    )
    else {
        eprintln!(
            "publish-leaderboard-arena PLAYERS_SQLITE PUBLICATION_SQLITE ACTIVITY_CUTOFF_MS MINIMUM_SAMPLE LAST_HERO_MIN ARP_SEASON_ID ARP_CONFIRMED"
        );
        return 2;
    };
    let settings = ArenaSettings {
        activity_cutoff,
        min,
        last_hero_min,
        season: &season,
        season_confirmed: season == "initial" || confirmed,
    };
    match publish(Path::new(&source), Path::new(&target), settings, refresh) {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("Arena leaderboard not published: {e}");
            1
        }
    }
}
