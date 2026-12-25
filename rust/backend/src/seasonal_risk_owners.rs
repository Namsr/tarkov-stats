//! Prepare the trusted, current-cycle owner reference once, then remove the
//! target in constant space and logarithmic percentile lookup.
use crate::{config, search, seasonal_reader, tracked_pve_http::configured_path};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, types::ValueRef};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::Duration,
};

const MAX_SAFE: i64 = 9_007_199_254_740_991;
const DAY: f64 = 86_400_000.0;
const MAX_CAPTURE_BYTES: usize = 256 * 1024;
const MAX_PROFILES: usize = 500_000;
const MAX_MEMBERSHIPS: usize = 2_000_000;

#[derive(Clone, Copy)]
struct Contribution {
    hours: Option<f64>,
    day: Option<f64>,
}
struct Sample {
    sorted: Vec<f64>,
    mean: f64,
    deviations: f64,
}
struct Without {
    n: usize,
    mean: f64,
    std: f64,
    early: Option<f64>,
    unlock: Option<f64>,
}
impl Sample {
    fn new(mut sorted: Vec<f64>) -> Self {
        let mean = if sorted.is_empty() {
            0.0
        } else {
            sorted.iter().fold(0.0, |sum, n| sum + n) / sorted.len() as f64
        };
        sorted.sort_by(f64::total_cmp);
        let deviations = sorted.iter().fold(0.0, |sum, n| {
            let d = n - mean;
            sum + d * d
        });
        Self {
            sorted,
            mean,
            deviations,
        }
    }
    fn without(&self, removed: Option<f64>) -> Without {
        let size = self.sorted.len();
        let removed_index = removed.map_or(size, |n| self.sorted.partition_point(|v| *v < n));
        let n = size - usize::from(removed.is_some());
        let index = |i: usize| {
            if n > 0 {
                self.sorted
                    .get(i + usize::from(removed_index <= i))
                    .copied()
            } else {
                None
            }
        };
        let mean = if n == 0 {
            0.0
        } else {
            removed.map_or(self.mean, |v| (self.mean * size as f64 - v) / n as f64)
        };
        let dev = removed.map_or(self.deviations, |v| {
            self.deviations - (v - self.mean) * (v - mean)
        });
        Without {
            n,
            mean,
            std: if n == 0 {
                0.0
            } else {
                (dev / n as f64).max(0.0).sqrt()
            },
            early: index(n.saturating_sub(1) / 5),
            unlock: index(
                n.div_ceil(if n >= 500 { 100 } else { 20 })
                    .saturating_sub(1),
            ),
        }
    }
}
struct Group {
    owners: HashMap<i64, Contribution>,
    hours: Sample,
    days: Sample,
}
pub(crate) struct Population {
    eligible: HashSet<i64>,
    groups: HashMap<String, Group>,
    season_starts: Option<f64>,
}
impl Population {
    pub(crate) fn excluding(&self, aid: Option<i64>) -> Result<Value, String> {
        let eligible_n =
            self.eligible.len() - usize::from(aid.is_some_and(|id| self.eligible.contains(&id)));
        let collator = search::collator()?;
        let mut rows=self.groups.iter().filter_map(|(id,group)|{
            let target=aid.and_then(|number|group.owners.get(&number));
            let owners=group.owners.len()-usize::from(target.is_some());
            if owners==0 {return None;}
            let hours=group.hours.without(target.and_then(|t|t.hours));
            let days=group.days.without(target.and_then(|t|t.day));
            Some((owners,id,json!({"ach_id":id,"owners":owners,"eligibleN":eligible_n,
                "prevalencePct":if eligible_n>0{owners as f64/eligible_n as f64*100.0}else{0.0},
                "meanHours":hours.mean,"stdHours":hours.std,"earlyHours":hours.early.unwrap_or(hours.mean),
                "unlockHours":hours.unlock.unwrap_or(hours.mean),"unlockDayP20":days.early,"timestampOwners":days.n})))
        }).collect::<Vec<_>>();
        rows.sort_by(|(a, id_a, _), (b, id_b, _)| {
            a.cmp(b).then_with(|| collator.compare(id_a, id_b))
        });
        Ok(
            json!({"total":eligible_n,"eligibleN":eligible_n,"seasonStartsAt":self.season_starts,
            "achievements":rows.into_iter().map(|(_,_,row)|row).collect::<Vec<_>>()}),
        )
    }
}
fn number(value: ValueRef<'_>) -> Option<f64> {
    Some(match value {
        ValueRef::Null => return None,
        ValueRef::Real(v) => v,
        ValueRef::Integer(v) => v as f64,
        ValueRef::Text(s) => crate::arena::number(std::str::from_utf8(s).ok()?)?,
        _ => return None,
    })
    .filter(|n| n.is_finite())
}

pub(crate) fn load(db: &Connection, cycle: &str) -> rusqlite::Result<Option<Population>> {
    let starts = db
        .query_row(
            "SELECT starts_at FROM season_cycles WHERE mode='seasonal' AND cycle_id=?1",
            [cycle],
            |r| r.get_ref(0).map(number),
        )
        .optional()?;
    let Some(starts) = starts else {
        return Ok(None);
    };
    let mut statement=db.prepare_cached("SELECT p.aid,p.lifetime_pvp_hours,
        CASE WHEN length(CAST(latest.achievements AS BLOB))<=262144 THEN latest.achievements END
        FROM player_profiles p JOIN progression_snapshots latest ON latest.id=(
            SELECT current.id FROM progression_snapshots current WHERE current.mode=p.mode AND current.cycle_id=p.cycle_id
            AND current.aid=p.aid ORDER BY current.profile_updated_at DESC,current.id DESC LIMIT 1)
        WHERE p.mode='seasonal' AND p.cycle_id=?1 AND p.confirmed_banned=0
        AND NOT EXISTS(SELECT 1 FROM excluded_players e WHERE e.aid=p.aid)
        AND latest.pmc_raids>=1 AND latest.achievements IS NOT NULL AND json_valid(latest.achievements)
        ORDER BY p.aid")?;
    let mut rows = statement.query(params![cycle])?;
    let mut eligible = HashSet::new();
    let mut groups = HashMap::<String, HashMap<i64, Contribution>>::new();
    let mut size = 0usize;
    let mut count = 0usize;
    while let Some(row) = rows.next()? {
        count += 1;
        if count > MAX_PROFILES {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let raw = row
            .get_ref(2)?
            .as_str()
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if raw.len() > MAX_CAPTURE_BYTES {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let Some(unlocks) = seasonal_reader::unlocks(&json!(raw)) else {
            continue;
        };
        let aid = row.get::<_, i64>(0)?;
        let hours = number(row.get_ref(1)?).filter(|n| *n >= 0.0);
        eligible.insert(aid);
        size += unlocks.len();
        if size > MAX_MEMBERSHIPS {
            return Err(rusqlite::Error::InvalidQuery);
        }
        for (id, at) in unlocks {
            let day = at
                .zip(starts)
                .map(|(at, start)| (at as f64 - start) / DAY)
                .filter(|n| n.is_finite() && *n >= 0.0);
            groups
                .entry(id)
                .or_default()
                .insert(aid, Contribution { hours, day });
        }
    }
    let groups = groups
        .into_iter()
        .map(|(id, owners)| {
            // The source is in AID order; calculate moments in that same order.
            let mut ordered = owners.iter().collect::<Vec<_>>();
            ordered.sort_by_key(|(aid, _)| **aid);
            let hours = Sample::new(ordered.iter().filter_map(|(_, v)| v.hours).collect());
            let days = Sample::new(ordered.iter().filter_map(|(_, v)| v.day).collect());
            (
                id,
                Group {
                    owners,
                    hours,
                    days,
                },
            )
        })
        .collect();
    Ok(Some(Population {
        eligible,
        groups,
        season_starts: starts,
    }))
}

fn execute(
    path: &Path,
    cycle: &str,
    excluded: Option<i64>,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let read = db.transaction()?;
    let current = load(&read, cycle)?;
    read.commit()?;
    current
        .map(|p| p.excluding(excluded))
        .transpose()
        .map(|result| result.unwrap_or_default())
        .map_err(|error| error.into())
}
pub(crate) fn run() -> i32 {
    let args = std::env::args_os().skip(2).collect::<Vec<_>>();
    let cycle = args
        .first()
        .and_then(|v| v.to_str())
        .and_then(config::cycle)
        .filter(|v| v != "persistent");
    let aid = if args.len() == 2 {
        args[1]
            .to_str()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|n| (1..=MAX_SAFE).contains(n))
    } else {
        None
    };
    let Some(cycle) = cycle.filter(|_| args.len() == 1 || (args.len() == 2 && aid.is_some()))
    else {
        eprintln!("usage: tarkov-backend seasonal-risk-owners CYCLE [EXCLUDE_AID]");
        return 2;
    };
    let path = configured_path(
        &["PROGRESSION_SQLITE_PATH", "PROGRESSION_DB_PATH"],
        "/data/progression.db",
    );
    match execute(&path, &cycle, aid) {
        Ok(value) => {
            crate::log_json(&value);
            0
        }
        Err(error) => {
            eprintln!("Seasonal risk owner population unavailable: {error}");
            1
        }
    }
}
