//! Native candidate and comparator projection from selected source rows.
//! The existing score kernel remains the only performance formula implementation.
use super::full_writer::{Member, Order, Record};
use super::rank::score::{Formula, count, metric};
use serde::Deserialize;
use serde_json::json;
use std::io::{self, BufRead, Read, Write};

const MAX_LINE: u64 = 128 * 1024;
pub(super) const METRIC_VERSION: i64 = 7;
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum Primary {
    Performance,
    Arp,
    KillsPerMatch,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Config {
    pub(super) primary_metric: Primary,
    pub(super) minimum_sample: f64,
    pub(super) activity_cutoff_ms: i64,
    pub(super) arp_source_confirmed: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredFormula {
    kills_weight: f64,
    kd_weight: f64,
    kills_per_match_weight: f64,
    smoothing: f64,
    reference_total_kills: f64,
    reference_kills_per_match: f64,
    reference_deaths_per_match: f64,
}
impl StoredFormula {
    fn weights(&self) -> [f64; 7] {
        [
            self.kills_weight,
            self.kd_weight,
            self.kills_per_match_weight,
            self.smoothing,
            self.reference_total_kills,
            self.reference_kills_per_match,
            self.reference_deaths_per_match,
        ]
    }
}
#[derive(Deserialize)]
struct Header {
    config: Config,
    formula: Option<StoredFormula>,
}
#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Source {
    pub(super) aid: i64,
    pub(super) nickname: String,
    pub(super) source_updated_at: i64,
    pub(super) source_revision: Option<i64>,
    pub(super) parser_version: i64,
    pub(super) activity_at: Option<i64>,
    pub(super) activity_source: Option<String>,
    pub(super) matches: Option<f64>,
    pub(super) kills: Option<f64>,
    pub(super) deaths: Option<f64>,
    pub(super) hours: Option<f64>,
    pub(super) current_arp: Option<f64>,
    pub(super) best_arp: Option<f64>,
    pub(super) prestige: Option<f64>,
}
impl Source {
    fn fingerprint(&self) -> String {
        let number = |value: Option<f64>| {
            value.map_or_else(String::new, |v| {
                ryu_js::Buffer::new().format_finite(v).to_owned()
            })
        };
        [
            self.nickname.clone(),
            self.source_updated_at.to_string(),
            self.parser_version.to_string(),
            self.activity_at.map(|v| v.to_string()).unwrap_or_default(),
            self.activity_source.clone().unwrap_or_default(),
            number(self.matches),
            number(self.kills),
            number(self.deaths),
            number(self.hours),
            number(self.current_arp),
            number(self.best_arp),
            number(self.prestige),
        ]
        .join("|")
    }
    fn kd(&self) -> (Option<f64>, bool, u8) {
        if let (Some(k), Some(d)) = (
            self.kills.filter(|v| count(*v)),
            self.deaths.filter(|v| count(*v)),
        ) {
            if d == 0.0 {
                (Some(k), true, if k > 0.0 { 2 } else { 0 })
            } else {
                (Some(k / d), false, 1)
            }
        } else {
            (None, false, 0)
        }
    }
    fn valid(&self) -> bool {
        (1..=9_007_199_254_740_991).contains(&self.aid)
            && self.nickname.len() <= 512
            && self.source_updated_at >= 0
            && self.parser_version >= 0
            && self.source_revision.is_none_or(|v| v >= 0)
    }
}
fn order(sort: &str, aid: i64, fields: &[Option<f64>]) -> Order {
    let b = |i| fields.get(i).copied().flatten().unwrap_or(-1.0);
    Order {
        sort: sort.into(),
        aid,
        key: (b(0), b(1), b(2), b(3), b(4), -aid),
        ordinal: None,
    }
}
pub(super) fn candidate(
    s: Source,
    c: &Config,
    formula: Option<&Formula>,
    formula_present: bool,
) -> Option<Record> {
    if !s.valid() {
        return None;
    }
    let active = s.activity_at.is_some_and(|at| at >= c.activity_cutoff_ms);
    let sample = s.matches.is_some_and(|v| count(v) && v >= c.minimum_sample);
    let (kd, deathless, kd_class) = s.kd();
    let kills_match = s
        .kills
        .filter(|v| count(*v))
        .zip(s.matches.filter(|v| count(*v) && *v > 0.0))
        .map(|(k, m)| k / m);
    let performance =
        if active && sample && s.kills.is_some_and(count) && s.deaths.is_some_and(count) {
            formula
                .map(|f| {
                    f.score(
                        s.matches.unwrap_or_default(),
                        s.kills.unwrap_or_default(),
                        s.deaths.unwrap_or_default(),
                        s.hours.unwrap_or(f64::NAN),
                    )
                })
                .filter(|score| metric(*score))
        } else {
            None
        };
    let arp = s.current_arp.or(s.best_arp);
    let status = if !active {
        "inactive"
    } else if c.primary_metric == Primary::Arp {
        if !c.arp_source_confirmed {
            "season_unverified"
        } else if arp.is_none() {
            "missing_metrics"
        } else {
            "ranked"
        }
    } else if !s.matches.is_some_and(count)
        || !s.kills.is_some_and(count)
        || (c.primary_metric == Primary::Performance
            && (!s.deaths.is_some_and(count) || !s.hours.is_some_and(metric)))
    {
        "missing_metrics"
    } else if !sample {
        "insufficient_sample"
    } else if c.primary_metric == Primary::Performance && !formula_present {
        "reference_unavailable"
    } else {
        "ranked"
    };
    let score = (status == "ranked")
        .then_some(match c.primary_metric {
            Primary::Arp => arp,
            Primary::KillsPerMatch => kills_match,
            Primary::Performance => performance,
        })
        .flatten();
    let status = if status == "ranked" && score.is_none() {
        "missing_metrics"
    } else {
        status
    };
    let mut orders = Vec::with_capacity(6);
    if active {
        if let Some(hours) = s.hours.filter(|v| metric(*v)) {
            orders.push(order("hours", s.aid, &[Some(hours)]));
        }
        if sample {
            if let Some(kills_match) = kills_match {
                orders.push(order("killsPerMatch", s.aid, &[Some(kills_match)]));
            }
            if let Some(kills) = s.kills.filter(|v| count(*v)) {
                orders.push(order("kills", s.aid, &[Some(kills)]));
            }
            if kd_class > 0 {
                orders.push(order("kd", s.aid, &[kd.or(s.kills)]));
            }
        }
    }
    if let Some(performance) = performance {
        orders.push(order("score", s.aid, &[Some(performance)]));
    }
    if let Some(score) = score {
        orders.push(if c.primary_metric == Primary::Arp {
            order(
                "primary",
                s.aid,
                &[
                    Some(score),
                    s.matches,
                    Some(f64::from(kd_class)),
                    Some(kd.unwrap_or(0.0)),
                    kills_match,
                ],
            )
        } else {
            order("primary", s.aid, &[Some(score)])
        });
    }
    let arp_source = if s.current_arp.is_some() {
        Some("current")
    } else {
        s.best_arp.is_some().then_some("best")
    };
    let source_fingerprint = s.fingerprint();
    Some(Record::Candidate {
        member: Member {
            aid: s.aid,
            nickname: if s.nickname.is_empty() {
                "Unknown".into()
            } else {
                s.nickname
            },
            source_updated_at: s.source_updated_at,
            source_revision: s.source_revision.unwrap_or_default(),
            parser_version: s.parser_version,
            metric_version: METRIC_VERSION,
            source_fingerprint,
            status: status.into(),
            score,
            stats: json!({"raidsOrMatches":s.matches,"kills":s.kills,"deaths":s.deaths,"kd":kd,
            "performanceScore":performance,"deathless":deathless,"killsPerMatch":kills_match,"hours":s.hours,"prestige":s.prestige,
            "arp":arp,"currentArp":s.current_arp,"bestArp":s.best_arp,"arpSource":arp_source}),
        },
        orders,
    })
}

fn next<R: BufRead, V: serde::de::DeserializeOwned>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> io::Result<Option<V>> {
    buf.clear();
    let read = reader.take(MAX_LINE + 1).read_until(b'\n', buf)?;
    if read == 0 {
        return Ok(None);
    }
    if read as u64 > MAX_LINE || !buf.ends_with(b"\n") {
        return Err(io::Error::other("invalid leaderboard candidate frame"));
    }
    serde_json::from_slice(buf)
        .map(Some)
        .map_err(io::Error::other)
}
fn produce(input: &mut impl BufRead, output: &mut impl Write) -> io::Result<()> {
    let mut buf = Vec::new();
    let header = next::<_, Header>(input, &mut buf)?
        .ok_or_else(|| io::Error::other("missing leaderboard candidate header"))?;
    if !count(header.config.minimum_sample) {
        return Err(io::Error::other("invalid leaderboard candidate thresholds"));
    }
    let f = header
        .formula
        .as_ref()
        .and_then(|v| Formula::new(&v.weights()));
    while let Some(row) = next(input, &mut buf)? {
        let frame = candidate(row, &header.config, f.as_ref(), header.formula.is_some())
            .ok_or_else(|| io::Error::other("invalid leaderboard source row"))?;
        serde_json::to_writer(&mut *output, &frame)?;
        output.write_all(b"\n")?;
    }
    output.flush()
}
pub(crate) fn run() -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    match produce(&mut stdin.lock(), &mut io::BufWriter::new(stdout.lock())) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("leaderboard candidates not exported: {error}");
            1
        }
    }
}
