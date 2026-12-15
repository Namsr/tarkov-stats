//! Compatibility series for what the old Seasonal three-kind endpoint actually
//! reports. Unlike the new timeline, nearby means an expanding lifetime-hours
//! tolerance, and tempo/form use stored interval scores, not new chart ratios.
mod service;
use super::{
    population::metric::{self, Member, Metric},
    series::number,
    storage::{self, Row},
};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
pub(crate) use service::router;
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

const STEP: i64 = 10;
const MIN_SCORE_POINTS: usize = 30;
const MAX_ROWS: usize = 700_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Cumulative,
    Tempo,
    Form,
}
impl Kind {
    pub fn parse(input: &str) -> Option<Self> {
        match input {
            "cumulative" => Some(Self::Cumulative),
            "tempo" => Some(Self::Tempo),
            "form" => Some(Self::Form),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Cumulative => "cumulative",
            Self::Tempo => "tempo",
            Self::Form => "form",
        }
    }
    fn scored(self) -> bool {
        self != Self::Cumulative
    }
    fn sql(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Cumulative => include_str!("legacy/cumulative.sql").into(),
            Self::Tempo => include_str!("legacy/scored.sql")
                .replace("__SCORE__", "tempo_score")
                .into(),
            Self::Form => include_str!("legacy/scored.sql")
                .replace("__SCORE__", "form_score")
                .into(),
        }
    }
}

struct Sample {
    aid: i64,
    id: i64,
    raid: i64,
    bucket: i64,
    series: i64,
    date: String,
    at: i64,
    fresh: i64,
    value: f64,
    confidence: f64,
    hours: Option<f64>,
    level: Option<f64>,
    sample_n: Option<i64>,
    start: Option<i64>,
    days: Option<f64>,
    delta_xp: Option<i64>,
    delta_raids: Option<i64>,
}
impl Sample {
    fn read(row: &Row) -> Option<Self> {
        let int = |column: &str| row.get(column).and_then(Value::as_i64);
        Some(Self {
            aid: int("aid")?,
            id: int("point_id")?,
            raid: int("pmc_raids")?,
            bucket: int("raid_bucket")?,
            series: int("series_id")?,
            date: row.get("local_date")?.as_str()?.into(),
            at: int("observed_at").or_else(|| int("freshness_at"))?,
            fresh: int("freshness_at")?,
            value: row.get("value")?.as_f64()?,
            confidence: number(row, "confidence").unwrap_or(0.0),
            hours: number(row, "lifetime_hours"),
            level: number(row, "level"),
            sample_n: int("score_sample_n"),
            start: int("period_start_at"),
            days: number(row, "elapsed_days"),
            delta_xp: int("delta_experience"),
            delta_raids: int("delta_pmc_raids"),
        })
    }
    fn player(&self, kind: Kind) -> Value {
        let scored = kind.scored();
        let sample_n = self.sample_n.filter(|_| scored);
        let mut value = json!({"pointId":format!("{}:player:{}",kind.name(),self.id),"date":self.date,"observedAt":self.at,
            "pmcRaids":self.raid,"value":self.value,"seriesId":self.series,"p25":null,"p75":null,"n":1,"sampleN":sample_n,
            "preliminary":sample_n.is_some_and(|n|n<MIN_SCORE_POINTS as i64),
            "confidence":self.confidence*sample_n.map_or(1.0,|n|(n.max(0) as f64/MIN_SCORE_POINTS as f64).min(1.0))});
        if let Some(level) = self.level {
            value["level"] = json!(level.floor().max(0.0));
        }
        if scored {
            value["periodStartAt"] = json!(self.start);
            value["elapsedDays"] = json!(self.days);
            value["deltaExperience"] = json!(self.delta_xp);
            value["deltaPmcRaids"] = json!(self.delta_raids);
        }
        value
    }
}
#[derive(Default)]
struct ByAid {
    key: HashMap<i64, usize>,
    rows: Vec<Sample>,
}
impl ByAid {
    fn insert(&mut self, row: Sample) {
        if let Some(index) = self.key.get(&row.aid).copied() {
            if row.fresh > self.rows[index].fresh {
                self.rows[index] = row;
            }
        } else {
            self.key.insert(row.aid, self.rows.len());
            self.rows.push(row);
        }
    }
}
fn nearby(pop: &ByAid, center: f64, kind: Kind) -> Option<(Value, usize, f64)> {
    let mut selected = Vec::new();
    for min in [30, 1] {
        for tolerance in [0.1, 0.15, 0.2, 0.25, 0.3] {
            let radius = center.abs() * tolerance;
            selected = pop
                .rows
                .iter()
                .filter(|row| {
                    row.hours
                        .is_some_and(|v| v >= center - radius && v <= center + radius)
                })
                .collect();
            if selected.len() >= min {
                break;
            }
        }
        if selected.len() >= min {
            break;
        }
    }
    let n = selected.len();
    let mut latest = *selected.first()?;
    let mut values = Vec::with_capacity(n);
    let mut levels = Vec::new();
    let mut source_confidence = 0.0;
    for row in selected {
        if row.fresh > latest.fresh {
            latest = row;
        }
        values.push(row.value);
        levels.extend(row.level);
        source_confidence += row.confidence;
    }
    values.sort_unstable_by(f64::total_cmp);
    levels.sort_unstable_by(f64::total_cmp);
    let trim = (n as f64 * 0.05).floor() as usize;
    let kept = &values[trim..n - trim];
    let mean = kept.iter().sum::<f64>() / kept.len() as f64;
    let confidence = source_confidence / n as f64 * (n as f64 / MIN_SCORE_POINTS as f64).min(1.0);
    let min = latest.bucket - STEP + 1;
    let mut point = json!({"pointId":format!("{}:nearby:{min}-{}",kind.name(),latest.bucket),"date":latest.date,"observedAt":latest.at,
        "pmcRaids":latest.bucket,"raidMin":min,"raidMax":latest.bucket,"value":mean,"seriesId":null,
        "p25":metric::interpolated(&values,0.25),"p75":metric::interpolated(&values,0.75),"n":n,
        "sampleN":kind.scored().then_some(n),"preliminary":kind.scored()&&n<MIN_SCORE_POINTS,"confidence":confidence});
    if !levels.is_empty() {
        point["level"] = json!(metric::interpolated(&levels, 0.5).floor().max(0.0));
    }
    Some((point, n, confidence))
}
pub(super) fn series(
    db: &Connection,
    cycle: &str,
    aid: i64,
    kind: Kind,
) -> rusqlite::Result<Value> {
    // Bound comparison memory to raid buckets and lifetime hours which can
    // actually enter this player's nearby view. The streaming overall still
    // sees every eligible population row.
    use rusqlite::OptionalExtension;
    let hours=db.query_row("SELECT lifetime_pvp_hours FROM player_profiles WHERE mode='seasonal' AND cycle_id=?1 AND aid=?2",
        params![cycle,aid],|r|r.get::<_,Option<f64>>(0)).optional()?.flatten().filter(|v|v.is_finite());
    let keys = if hours.is_some() {
        let sql=match kind{
            Kind::Cumulative=>"SELECT DISTINCT ((s.pmc_raids-1)/10+1)*10 FROM progression_snapshots s
                WHERE s.mode='seasonal' AND s.cycle_id=?1 AND s.aid=?2 AND s.pmc_raids>0",
            Kind::Tempo=>"SELECT DISTINCT ((s.pmc_raids-1)/10+1)*10 FROM progression_intervals i
                JOIN progression_snapshots s ON s.id=i.to_snapshot_id JOIN progression_snapshots f ON f.id=i.from_snapshot_id
                WHERE i.mode='seasonal' AND i.cycle_id=?1 AND i.aid=?2 AND i.status='valid'
                    AND i.tempo_score IS NOT NULL AND i.pmc_raids>0 AND s.pmc_raids>0",
            Kind::Form=>"SELECT DISTINCT ((s.pmc_raids-1)/10+1)*10 FROM progression_intervals i
                JOIN progression_snapshots s ON s.id=i.to_snapshot_id JOIN progression_snapshots f ON f.id=i.from_snapshot_id
                WHERE i.mode='seasonal' AND i.cycle_id=?1 AND i.aid=?2 AND i.status='valid'
                    AND i.form_score IS NOT NULL AND i.pmc_raids>0 AND s.pmc_raids>0",
        };
        db.prepare(sql)?
            .query_map(params![cycle, aid], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?
    } else {
        std::collections::BTreeSet::new()
    };
    let sql = kind.sql();
    let mut statement = db.prepare(&sql)?;
    let mut cursor = statement.query(params!["seasonal", cycle, "seasonal", cycle, aid])?;
    let mut overall = Metric::new(kind.name(), kind.scored(), false);
    let mut player = Vec::<Sample>::new();
    let mut coords = HashMap::<(i64, i64), usize>::new();
    let mut by_bucket = BTreeMap::<i64, ByAid>::new();
    let mut freshness = None::<i64>;
    let mut seen = 0usize;
    while let Some(row) = cursor.next()? {
        seen += 1;
        if seen > MAX_ROWS {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_INTERRUPT),
                None,
            ));
        }
        let row = storage::row(row)?;
        let Some(sample) = Sample::read(&row) else {
            continue;
        };
        freshness = Some(freshness.map_or(sample.fresh, |old| old.max(sample.fresh)));
        let allowed = row["confirmed_banned"].as_i64().unwrap_or(0) == 0;
        if allowed && let Some(member) = Member::average(&row) {
            overall
                .add(member)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
        }
        if sample.aid == aid {
            let key = (sample.series, sample.raid);
            if let Some(index) = coords.get(&key).copied() {
                let old = &player[index];
                if (sample.fresh, sample.id) > (old.fresh, old.id) {
                    player[index] = sample;
                }
            } else {
                coords.insert(key, player.len());
                player.push(sample);
            }
        } else if keys.contains(&sample.bucket)
            && hours.zip(sample.hours).is_some_and(|(center, value)| {
                value >= center - center.abs() * 0.3 && value <= center + center.abs() * 0.3
            })
        {
            by_bucket.entry(sample.bucket).or_default().insert(sample);
        }
    }
    player.sort_by_key(|row| (row.series, row.fresh));
    let hours = player.iter().find_map(|r| r.hours);
    let buckets = player
        .iter()
        .map(|r| r.bucket)
        .collect::<std::collections::BTreeSet<_>>();
    let mut n = 0;
    let mut confidence = 0.0;
    let mut compare = Vec::new();
    if let Some(center) = hours {
        for bucket in buckets {
            if let Some((point, count, precision)) =
                by_bucket.get(&bucket).and_then(|b| nearby(b, center, kind))
            {
                n = count;
                confidence = precision;
                compare.push(point);
            }
        }
    }
    let first = player.iter().map(|r| r.fresh).min();
    let last = player.iter().map(|r| r.fresh).max();
    Ok(
        json!({"identity":{"mode":"seasonal","cycleId":cycle,"aid":aid},"kind":kind.name(),"axis":"pmc_raids",
        "player":player.iter().map(|r|r.player(kind)).collect::<Vec<_>>(),"nearby":compare,"overall":overall.finish(None)["overall"],
        "n":n,"confidence":confidence,"freshnessAt":freshness,
        "history":{"snapshotCount":0,"allIntervalCount":0,"changedIntervalCount":0,"raidIntervalCount":0,
            "tempoPointCount":0,"formPointCount":0,"intervalCount":0,"ready":false,"firstObservedAt":first,"lastObservedAt":last}}),
    )
}
pub(crate) fn run() -> i32 {
    let mut args = std::env::args().skip(2);
    let input = args
        .next()
        .and_then(|cycle| crate::config::cycle(&cycle))
        .zip(args.next().and_then(|s| s.parse::<i64>().ok()))
        .zip(args.next().as_deref().and_then(Kind::parse));
    let Some(((cycle, aid), kind)) = input.filter(|((cycle, aid), _)| {
        cycle != "persistent" && (1..=9_007_199_254_740_991).contains(aid)
    }) else {
        eprintln!("read-legacy-seasonal-series CYCLE AID KIND");
        return 2;
    };
    let path = crate::tracked_pve_http::configured_path(
        &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
        "/data/progression.db",
    );
    let result = (|| {
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_millis(250))?;
        series(&db, &cycle, aid, kind)
    })();
    match result {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(_) => {
            eprintln!("legacy Seasonal series unavailable");
            1
        }
    }
}
