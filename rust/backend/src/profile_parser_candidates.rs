//! Workflow for stored profiles that still need a newer parser.
mod capture;
mod refresh;
pub(crate) use capture::run as run_capture;
pub(crate) use refresh::run as run_refresh;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap, env, error::Error, fs::File, io::Read, path::Path, time::Duration,
};
type Failure = Box<dyn Error>;
const MAX_AID: i64 = 9_007_199_254_740_991;
const PAGE: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Regular,
    Pve,
    Arena,
    Seasonal,
}
impl Mode {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "regular" => Some(Self::Regular),
            "pve" => Some(Self::Pve),
            "arena" => Some(Self::Arena),
            "pvp-season" => Some(Self::Seasonal),
            _ => None,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Pve => "pve",
            Self::Arena => "arena",
            Self::Seasonal => "pvp-season",
        }
    }
    fn parser(self) -> i64 {
        match self {
            Self::Regular | Self::Pve => i64::from(crate::tarkov_profile_parser::PARSER),
            Self::Arena => crate::arena_wire::PARSER_VERSION,
            Self::Seasonal => crate::seasonal_wire::PARSER_VERSION,
        }
    }
    fn selectors(self) -> (&'static str, &'static str) {
        match self{
            Self::Regular=>(
                "SELECT aid FROM players WHERE :cycle IS NULL",
                "SELECT p.profile_updated_at FROM players p WHERE p.aid=:aid AND :cycle IS NULL AND p.profile_updated_at>0
                    AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)
                    AND COALESCE((SELECT CASE WHEN s.profile_updated_at>=p.profile_updated_at AND json_valid(s.stats_json)
                           THEN json_extract(s.stats_json,'$.pvpStatsParserVersion') ELSE 0 END
                        FROM progression_scan.progression_snapshots s
                        WHERE s.mode='regular' AND s.cycle_id='persistent' AND s.aid=p.aid
                        ORDER BY s.profile_updated_at DESC,s.id DESC LIMIT 1),0)<:parser"),
            Self::Pve=>(
                "SELECT aid FROM mode_players WHERE mode='pve' AND :cycle IS NULL",
                "SELECT COALESCE(p.profile_updated_at,0) FROM mode_players p WHERE p.aid=:aid AND :cycle IS NULL AND p.mode='pve'
                    AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)
                    AND CASE WHEN json_valid(p.stats_json) THEN
                        COALESCE(json_extract(p.stats_json,'$.pvpStatsParserVersion'),0) ELSE 0 END<:parser"),
            Self::Arena=>(
                "SELECT aid FROM mode_players WHERE mode='arena' AND profile_updated_at>0 AND :cycle IS NULL",
                "SELECT MAX(p.profile_updated_at,COALESCE(s.upstream_version,0)) FROM mode_players p
                    LEFT JOIN(SELECT aid,MAX(upstream_version) upstream_version,COUNT(DISTINCT arena_mode) mode_count,
                        MIN(parser_version) parser_version FROM arena_mode_stats WHERE aid=:aid GROUP BY aid) s ON s.aid=p.aid
                    WHERE p.aid=:aid AND :cycle IS NULL AND p.mode='arena' AND p.profile_updated_at>0
                    AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)
                    AND (s.aid IS NULL OR s.mode_count<6 OR s.parser_version<:parser)"),
            Self::Seasonal=>(
                "SELECT aid FROM progression_scan.player_profiles WHERE mode='seasonal' AND cycle_id=:cycle AND profile_updated_at>0",
                "SELECT p.profile_updated_at FROM progression_scan.player_profiles p
                    WHERE p.aid=:aid AND p.mode='seasonal' AND p.cycle_id=:cycle AND p.profile_updated_at>0
                    AND COALESCE(p.pvp_stats_parser_version,0)<:parser AND p.confirmed_banned=0
                    AND NOT EXISTS(SELECT 1 FROM progression_scan.excluded_players e WHERE e.aid=p.aid)
                    AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)"),
        }
    }
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Options {
    checkpoint: Value,
    pve_versions: HashMap<i64, i64>,
    cursor: Option<Cursor>,
}

#[derive(Clone, Copy, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Cursor {
    pivot: i64,
    after: i64,
    wrapped: bool,
}
impl Cursor {
    fn initial(checkpoint: &Value, mode: Mode) -> Self {
        let state = &checkpoint["modes"][mode.name()];
        let number = |value: &Value| value.as_i64().or_else(|| value.as_str()?.parse().ok());
        let pivot = number(
            state
                .get("scanAid")
                .filter(|v| !v.is_null())
                .unwrap_or(&state["lastAid"]),
        )
        .filter(|v| (0..=MAX_AID).contains(v))
        .unwrap_or(0);
        Self {
            pivot,
            after: pivot,
            wrapped: false,
        }
    }
    fn valid(self) -> bool {
        (0..=MAX_AID).contains(&self.pivot)
            && if self.wrapped {
                (0..=self.pivot).contains(&self.after)
            } else {
                (self.pivot..=MAX_AID).contains(&self.after)
            }
    }
    fn advance_range(&mut self) -> bool {
        if self.wrapped || self.pivot == 0 {
            return false;
        }
        self.wrapped = true;
        self.after = 0;
        true
    }
}
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
fn cycle_id(value: &str) -> bool {
    value.len() <= 64
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}
fn connect(players: &Path, progression: &Path) -> Result<Connection, Failure> {
    if !players.is_file()
        || !progression.is_file()
        || players.canonicalize()? == progression.canonicalize()?
    {
        return Err("distinct existing players and progression databases are required".into());
    }
    let db = Connection::open_with_flags(
        players,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_secs(2))?;
    let mut uri = url::Url::from_file_path(std::path::absolute(progression)?)
        .map_err(|_| "invalid progression database path")?;
    uri.query_pairs_mut().append_pair("mode", "ro");
    db.execute("ATTACH DATABASE ? AS progression_scan", [uri.as_str()])?;
    db.pragma_update(None, "query_only", true)?;
    Ok(db)
}
fn scan(
    db: &Connection,
    mode: Mode,
    cycle: Option<&str>,
    opts: &Options,
    limit: usize,
    scan_limit: usize,
) -> Result<Value, Failure> {
    let (identities, selector) = mode.selectors();
    let mut cursor = opts
        .cursor
        .unwrap_or_else(|| Cursor::initial(&opts.checkpoint, mode));
    if !cursor.valid() {
        return Err("invalid bounded scan cursor".into());
    }
    let mut candidates = Vec::new();
    let mut scanned = 0;
    let mut needs_feed = false;
    let mut page = db.prepare(&format!(
        "{identities} AND aid>:after AND aid<=:last ORDER BY aid LIMIT :limit"
    ))?;
    let mut select = db.prepare(selector)?;
    let complete = loop {
        if scanned >= scan_limit || candidates.len() >= limit {
            break false;
        }
        let upper = if cursor.wrapped {
            cursor.pivot
        } else {
            MAX_AID
        };
        let page_size = PAGE.min(scan_limit - scanned) as i64;
        let mut rows=page.query(rusqlite::named_params!{":cycle":cycle,":after":cursor.after,":last":upper,":limit":page_size})?;
        let mut seen = false;
        while let Some(row) = rows.next()? {
            let aid = row.get::<_, i64>(0)?;
            seen = true;
            cursor.after = aid;
            scanned += 1;
            let source_version = select
                .query_row(
                    rusqlite::named_params! {":aid":aid,":cycle":cycle,":parser":mode.parser()},
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            let Some(mut version) = source_version else {
                continue;
            };
            if mode == Mode::Pve && version == 0 {
                version = opts.pve_versions.get(&aid).copied().unwrap_or(0);
                needs_feed |= version == 0;
            }
            if !(1..=MAX_AID).contains(&version) {
                continue;
            }
            let key = format!(
                "{}:{}:{aid}:{version}:parser-{}",
                mode.name(),
                cycle.unwrap_or("persistent"),
                mode.parser()
            );
            if truthy(&opts.checkpoint["skipped"][key]) {
                continue;
            }
            let mut selected = json!({"mode":mode.name(),"aid":aid,"sourceVersion":version});
            if let Some(cycle) = cycle {
                selected["cycleId"] = json!(cycle);
            }
            candidates.push(selected);
            if candidates.len() >= limit {
                break;
            }
        }
        if !seen && !cursor.advance_range() {
            break true;
        }
    };
    Ok(
        json!({"mode":mode.name(),"candidates":candidates,"scanned":scanned,"completeScan":complete,
        "needsPveVersions":needs_feed,"nextCursor":if complete{None}else{Some(cursor)}}),
    )
}

pub(crate) fn run() -> i32 {
    let args: Vec<_> = env::args_os().skip(2).collect();
    let [players, progression, mode, cycle, input, limit, scan_limit] = args.as_slice() else {
        eprintln!(
            "usage: tarkov-backend scan-profile-parser-debt PLAYERS PROGRESSION MODE CYCLE_OR_DASH OPTIONS_OR_DASH LIMIT SCAN_LIMIT"
        );
        return 2;
    };
    let run = (|| -> Result<Value, Failure> {
        let mode = mode
            .to_str()
            .and_then(Mode::parse)
            .ok_or("unsupported parser scan mode")?;
        let cycle = match cycle.to_str() {
            Some("-") if mode != Mode::Seasonal => None,
            Some(id) if mode == Mode::Seasonal && cycle_id(id) => Some(id),
            _ => return Err("invalid parser scan cycle".into()),
        };
        let limit = limit
            .to_str()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| (1..=1_000).contains(v))
            .ok_or("invalid candidate limit")?;
        let scan_limit = scan_limit
            .to_str()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| (1..=100_000).contains(v))
            .ok_or("invalid scan limit")?;
        let opts = if input == "-" {
            Options::default()
        } else {
            let mut raw = Vec::new();
            File::open(input)?
                .take(16 * 1024 * 1024 + 1)
                .read_to_end(&mut raw)?;
            if raw.len() > 16 * 1024 * 1024 {
                return Err("parser scan options exceed 16 MiB".into());
            }
            serde_json::from_slice(&raw)?
        };
        let db = connect(Path::new(players), Path::new(progression))?;
        let view = db.unchecked_transaction()?;
        scan(&view, mode, cycle, &opts, limit, scan_limit)
    })();
    match run {
        Ok(report) => {
            crate::log_json(&report);
            0
        }
        Err(error) => {
            eprintln!("profile parser scan failed: {error}");
            1
        }
    }
}
