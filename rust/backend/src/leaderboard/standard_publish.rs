//! One explicit full recalibration of a saved Regular or PvE scope.
use super::{
    candidate::{self, Config, Primary, Source},
    full_writer::{self, Failure, Header, Metadata, Record, SourceCursor},
    profile_journal,
    rank::score::{Formula, count},
    standard_source::{self, Mode},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const FORMULA_VERSION: i64 = 3;
const LIMIT: usize = 4_000_000;
const MAX_SAFE: i64 = 9_007_199_254_740_991;
fn median(mut values: Vec<f64>) -> Option<f64> {
    let n = values.len();
    if n == 0 {
        return None;
    }
    let (_, mid, _) = values.select_nth_unstable_by(n / 2, f64::total_cmp);
    let mid = *mid;
    if n % 2 == 1 {
        return Some(mid);
    }
    let lower = values[..n / 2].iter().copied().max_by(f64::total_cmp)?;
    Some((lower + mid) / 2.0)
}
fn calibrate(db: &Connection, mode: Mode, cutoff: i64) -> Result<Option<[f64; 7]>, Failure> {
    let (mut total, mut kills, mut deaths) = (Vec::new(), Vec::new(), Vec::new());
    standard_source::each(db, mode, None, |row: Source| -> Result<(), Failure> {
        if row.activity_at.is_some_and(|at| at >= cutoff)
            && let Some(n) = row.matches.filter(|v| count(*v) && *v >= 20.0)
            && let Some(k) = row.kills.filter(|v| count(*v))
            && let Some(d) = row.deaths.filter(|v| count(*v))
        {
            if total.len() >= LIMIT {
                return Err("leaderboard calibration outgrew its row limit".into());
            }
            total.push(k);
            kills.push(k / n);
            deaths.push(d / n);
        }
        Ok(())
    })?;
    Ok(median(total)
        .zip(median(kills))
        .zip(median(deaths))
        .and_then(|((t, k), d)| {
            (t > 0.0 && k > 0.0 && d > 0.0).then_some([0.4, 0.3, 0.3, 20.0, t, k, d])
        }))
}
fn exists(db: &Connection, table: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [table],
        |r| r.get(0),
    )
}
fn exclusions(db: &Connection) -> Result<String, Failure> {
    let mut statement = db.prepare("SELECT aid FROM excluded_players ORDER BY aid")?;
    let mut rows = statement.query([])?;
    let mut hash = Sha256::new();
    while let Some(row) = rows.next()? {
        hash.update(format!("{}\n", row.get::<_, i64>(0)?));
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn now() -> Result<i64, Failure> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}
fn same_file(source: &Path, target: &Path) -> Result<bool, Failure> {
    if source.canonicalize()? == target.canonicalize()? {
        return Ok(true);
    }
    #[cfg(unix)]
    {
        use std::{fs, os::unix::fs::MetadataExt};
        let (a, b) = (fs::metadata(source)?, fs::metadata(target)?);
        if a.dev() == b.dev() && a.ino() == b.ino() {
            return Ok(true);
        }
    }
    Ok(false)
}
fn formula_json(weights: Option<[f64; 7]>) -> Value {
    weights.map_or(Value::Null, |[k, kd, kpm, s, t0, k0, d0]| {
        json!({"killsWeight":k,"kdWeight":kd,"killsPerMatchWeight":kpm,"smoothing":s,
            "referenceTotalKills":t0,"referenceKillsPerMatch":k0,"referenceDeathsPerMatch":d0})
    })
}
fn parse_formula(value: &Value) -> Option<Formula> {
    let keys = [
        "killsWeight",
        "kdWeight",
        "killsPerMatchWeight",
        "smoothing",
        "referenceTotalKills",
        "referenceKillsPerMatch",
        "referenceDeathsPerMatch",
    ];
    Formula::new(&keys.map(|key| value[key].as_f64().unwrap_or(f64::NAN)))
}
fn publish(
    mode: Mode,
    source: &Path,
    target: &Path,
    cutoff: i64,
    min: i64,
    refresh: bool,
) -> Result<Value, Failure> {
    if !source.is_file() || !target.is_file() || same_file(source, target)? {
        return Err(
            "leaderboard publisher requires distinct existing source and publication files".into(),
        );
    }
    let common = OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut source =
        Connection::open_with_flags(source, common | OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.busy_timeout(Duration::from_secs(5))?;
    let mut dest = Connection::open_with_flags(target, common | OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    dest.busy_timeout(Duration::from_secs(5))?;
    let scope = mode.name();
    let started_at = now()?;
    let expected_current = if exists(&dest, "leaderboard_current")? {
        full_writer::token(&dest, scope)?
    } else {
        None
    };
    let previous_cursor = if exists(&dest, "leaderboard_source_cursor")? {
        dest.query_row(
            "SELECT change_id FROM leaderboard_source_cursor WHERE mode=?1",
            [scope],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    } else {
        None
    };
    // These reads and candidate projection are pinned to one source view.
    let tx = source.transaction()?;
    let fingerprint = exclusions(&tx)?;
    let journal_revision = refresh
        .then(|| profile_journal::checked_revision(&tx, profile_journal::Journal::Standard))
        .transpose()?;
    let source_cursor = if exists(&tx, "leaderboard_profile_changes")? {
        let change_id = tx.query_row(
            "SELECT COALESCE(MAX(change_id),0) FROM leaderboard_profile_changes",
            [],
            |r| r.get::<_, i64>(0),
        )?;
        if previous_cursor.is_some_and(|previous| change_id < previous) {
            return Err("leaderboard source journal precedes the published cursor".into());
        }
        Some(SourceCursor {
            mode: scope.into(),
            change_id,
        })
    } else if previous_cursor.is_none() {
        None
    } else {
        return Err("previously published leaderboard source journal is missing".into());
    };
    let mut params = json!({"scope":scope,"mode":scope,"arenaMode":null,"cycleId":null,"primaryMetric":"performance",
        "minimumSample":min,"activityCutoffMs":cutoff,"arpSeasonId":null,"arpSourceConfirmed":false,
        "metricVersion":candidate::METRIC_VERSION,"exclusionFingerprint":fingerprint,
        "backend":"rust","nativeScoreVersion":1});
    if let Some(rev) = journal_revision {
        params["nativeJournalRevision"] = json!(rev);
    }
    let window = previous_cursor.zip(source_cursor.as_ref().map(|cursor| cursor.change_id));
    let prior = if refresh {
        expected_current.map(|token| {
            dest.query_row("SELECT formula_version,params_json FROM leaderboard_generations WHERE scope=?1 AND generation=?2",
                rusqlite::params![scope, token.generation()], |row| Ok((row.get::<_,i64>(0)?,row.get::<_,String>(1)?)))
        }).transpose()?.map(|(version,json)| (version,serde_json::from_str::<Value>(&json).unwrap_or(Value::Null)))
    } else {
        None
    };
    let mut full_reason = if !refresh {
        Some("requested")
    } else if let Some((version, previous)) = prior.as_ref() {
        if window.is_none() {
            Some("journal_initialized")
        } else if *version != FORMULA_VERSION {
            Some("formula_version")
        } else if previous["nativeJournalRevision"] != params["nativeJournalRevision"] {
            Some("journal_revision")
        } else if previous["exclusionFingerprint"] != params["exclusionFingerprint"] {
            Some("exclusions")
        } else if params
            .as_object()
            .ok_or("invalid native leaderboard configuration")?
            .iter()
            .any(|(key, value)| previous.get(key) != Some(value))
        {
            Some("config")
        } else if previous.get("formula").is_none()
            || (!previous["formula"].is_null() && parse_formula(&previous["formula"]).is_none())
        {
            Some("formula_invalid")
        } else {
            None
        }
    } else {
        Some("initial")
    };
    let (mut value, mut formula) = if full_reason.is_none() {
        let value = prior
            .as_ref()
            .ok_or("missing prior native leaderboard configuration")?
            .1["formula"]
            .clone();
        let formula = parse_formula(&value);
        (value, formula)
    } else {
        (Value::Null, None)
    };
    if full_reason.is_some() {
        let weights = calibrate(&tx, mode, cutoff)?;
        formula = weights.as_ref().and_then(|values| Formula::new(values));
        value = formula_json(weights);
    } else if formula.is_none() {
        let (after, until) = window.ok_or("missing leaderboard source window")?;
        let any_change = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM leaderboard_profile_changes
            WHERE mode=?1 AND change_id>?2 AND change_id<=?3)",
            rusqlite::params![scope, after, until],
            |r| r.get::<_, bool>(0),
        )?;
        if any_change && let Some(weights) = calibrate(&tx, mode, cutoff)? {
            formula = Formula::new(&weights);
            value = formula_json(Some(weights));
            full_reason = Some("reference_available");
        }
    }
    let formula_present = !value.is_null();
    params["formula"] = value;
    let config = Config {
        primary_metric: Primary::Performance,
        minimum_sample: min as f64,
        activity_cutoff_ms: cutoff,
        arp_source_confirmed: false,
    };
    let header = Header {
        scope: scope.into(),
        metadata: Metadata {
            formula_version: FORMULA_VERSION,
            params,
            meta: json!({"arenaTabs":null}),
        },
        started_at,
        generated_at: now()?,
        expected_current,
        source_cursor,
    };
    let mut result = if full_reason.is_some() {
        full_writer::publish(&mut dest, header, true, |emit| {
            standard_source::each(&tx, mode, None, |row| {
                emit(
                    candidate::candidate(row, &config, formula.as_ref(), formula_present)
                        .ok_or("invalid leaderboard candidate source")?,
                )
            })
        })
    } else {
        let (after, until) = window.ok_or("missing leaderboard source window")?;
        full_writer::incremental::publish(&mut dest, header, true, |emit| {
            standard_source::each_change(&tx, mode, after, until, |aid, row| match row {
                Some(r) => {
                    match candidate::candidate(r, &config, formula.as_ref(), formula_present) {
                        Some(Record::Candidate { member, orders }) => {
                            emit(aid, Some(member), orders)
                        }
                        _ => Err("invalid leaderboard delta candidate source".into()),
                    }
                }
                None => emit(aid, None, Vec::new()),
            })
        })
    }?;
    if refresh {
        result["kind"] = json!(if full_reason.is_some() {
            "full"
        } else {
            "incremental"
        });
        result["fullReason"] = json!(full_reason);
    }
    Ok(result)
}
pub(crate) fn run(refresh: bool) -> i32 {
    let mut args = std::env::args_os().skip(2);
    let mode = args.next().and_then(|v| Mode::parse(v.to_str()?));
    let source = args.next();
    let target = args.next();
    let number = |input: Option<std::ffi::OsString>| {
        input?
            .to_str()?
            .parse::<i64>()
            .ok()
            .filter(|v| (0..=MAX_SAFE).contains(v))
    };
    let cutoff = number(args.next());
    let min = number(args.next());
    let (Some(mode), Some(source), Some(target), Some(cutoff), Some(min), None) =
        (mode, source, target, cutoff, min, args.next())
    else {
        let command = if refresh {
            "refresh-leaderboard-standard"
        } else {
            "publish-leaderboard-standard"
        };
        eprintln!(
            "{command} MODE SOURCE_SQLITE PUBLICATION_SQLITE ACTIVITY_CUTOFF_MS MINIMUM_SAMPLE"
        );
        return 2;
    };
    match publish(
        mode,
        Path::new(&source),
        Path::new(&target),
        cutoff,
        min,
        refresh,
    ) {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("leaderboard standard scope not published: {e}");
            1
        }
    }
}
