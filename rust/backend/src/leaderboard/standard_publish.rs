//! One explicit full recalibration of a saved Regular or PvE scope.
use super::{
    candidate::{self, Config, Primary, Source},
    full_writer::{self, Failure, Header, Metadata, SourceCursor},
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
fn publish(
    mode: Mode,
    source: &Path,
    target: &Path,
    cutoff: i64,
    min: i64,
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
    let weights = calibrate(&tx, mode, cutoff)?;
    let formula = weights.as_ref().and_then(|values| Formula::new(values));
    let formula_json = weights.map(|[k, kd, kpm, s, t0, k0, d0]| {
        json!({"killsWeight":k,
        "kdWeight":kd,"killsPerMatchWeight":kpm,"smoothing":s,"referenceTotalKills":t0,
        "referenceKillsPerMatch":k0,"referenceDeathsPerMatch":d0})
    });
    let config = Config {
        primary_metric: Primary::Performance,
        minimum_sample: min as f64,
        activity_cutoff_ms: cutoff,
        arp_source_confirmed: false,
    };
    let header = Header {
        scope: scope.into(),
        metadata: Metadata {
            formula_version: 3,
            params: json!({"scope":scope,"mode":scope,"arenaMode":null,"cycleId":null,"primaryMetric":"performance",
                "minimumSample":min,"activityCutoffMs":cutoff,"arpSeasonId":null,"arpSourceConfirmed":false,
                "formula":formula_json,"metricVersion":candidate::METRIC_VERSION,"exclusionFingerprint":fingerprint,
                "backend":"rust","nativeScoreVersion":1}),
            meta: json!({"arenaTabs":null}),
        },
        started_at,
        generated_at: now()?,
        expected_current,
        source_cursor,
    };
    full_writer::publish(&mut dest, header, true, |emit| {
        standard_source::each(&tx, mode, None, |row| {
            emit(
                candidate::candidate(row, &config, formula.as_ref(), weights.is_some())
                    .ok_or("invalid leaderboard candidate source")?,
            )
        })
    })
}
pub(crate) fn run() -> i32 {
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
        eprintln!(
            "publish-leaderboard-standard MODE SOURCE_SQLITE PUBLICATION_SQLITE ACTIVITY_CUTOFF_MS MINIMUM_SAMPLE"
        );
        return 2;
    };
    match publish(mode, Path::new(&source), Path::new(&target), cutoff, min) {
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
