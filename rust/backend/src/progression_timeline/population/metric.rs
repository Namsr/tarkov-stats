use super::super::{
    interval,
    series::{cumulative, number, rate, snapshot_pvp_kills},
    static_risk::BANDS,
    storage::Row,
};
use serde_json::{Value, json};
use std::collections::HashMap;

const STEP: f64 = 10.0;
const WIDTH: f64 = 400.0;
const MIN_SAMPLE: usize = 100;
const TARGET_SAMPLE: usize = 200;
const PRELIMINARY_SAMPLE: usize = 30;

pub fn hours_band(hours: f64) -> Option<usize> {
    (hours >= 0.0).then(|| BANDS.partition_point(|min| *min <= hours) - 1)
}

pub fn band(index: usize) -> (f64, Option<f64>) {
    (BANDS[index], BANDS.get(index + 1).copied())
}

pub fn interpolated(sorted: &[f64], probability: f64) -> f64 {
    let position = (sorted.len() - 1) as f64 * probability;
    let lower = position.floor() as usize;
    let left = sorted[lower];
    let gap = sorted.get(lower + 1).map_or(0.0, |right| right - left);
    left + gap * (position - lower as f64)
}

#[derive(Clone)]
pub struct Member {
    aid: u64,
    date: String,
    observed: f64,
    freshness: f64,
    bucket: f64,
    value: f64,
    level: Option<f64>,
    hours: Option<f64>,
    confidence: f64,
}

impl Member {
    fn timeline(row: &Row, value: f64, confidence: f64) -> Option<Self> {
        let raids = number(row, "pmc_raids").filter(|raids| *raids > 0.0)?;
        number(row, "point_id")?;
        number(row, "series_id")?;
        let observed = number(row, "observed_at")?;
        Self::read(
            row,
            value,
            observed,
            (raids / STEP).ceil() * STEP,
            confidence,
        )
    }

    pub fn snapshot(row: &Row, metric: &str) -> Option<Self> {
        let pvp_kills = matches!(metric, "pvp_kd" | "ai_kd")
            .then(|| snapshot_pvp_kills(row))
            .flatten();
        Self::timeline(row, cumulative(row, metric, pvp_kills)?, 1.0)
    }

    pub fn interval(row: &Row, metric: &str) -> Option<Self> {
        Self::timeline(row, number(row, metric)?, interval_confidence(row)?)
    }

    pub fn average(row: &Row) -> Option<Self> {
        Self::read(
            row,
            row.get("value")?.as_f64()?,
            number(row, "freshness_at")?,
            number(row, "raid_bucket")?,
            number(row, "confidence")?,
        )
    }

    fn read(row: &Row, value: f64, freshness: f64, bucket: f64, confidence: f64) -> Option<Self> {
        if !value.is_finite() || bucket <= 0.0 {
            return None;
        }
        let aid = number(row, "aid")?;
        Some(Self {
            aid: if aid == 0.0 { 0 } else { aid.to_bits() },
            date: row
                .get("local_date")
                .and_then(Value::as_str)
                .unwrap_or("")
                .into(),
            observed: number(row, "observed_at").unwrap_or(freshness),
            freshness,
            bucket,
            value,
            level: number(row, "level"),
            hours: number(row, "lifetime_hours"),
            confidence,
        })
    }
}

fn interval_confidence(row: &Row) -> Option<f64> {
    Some(1.0 / number(row, "elapsed_days")?.max(1.0))
}

pub fn interval_rates(row: &Row, metrics: &[&str]) -> Option<Vec<Option<f64>>> {
    let values = interval::chart(row)?;
    Some(metrics.iter().map(|metric| rate(&values, metric)).collect())
}

#[derive(Default)]
struct Window {
    start: f64,
    end: f64,
    indices: HashMap<u64, usize>,
    members: Vec<Member>,
    points: Vec<Value>,
}

impl Window {
    fn flush(&mut self, prefix: &str, scored: bool) {
        let n = self.members.len();
        if n >= MIN_SAMPLE {
            let end = if n >= TARGET_SAMPLE {
                self.end
            } else {
                self.start + WIDTH - STEP
            };
            let min = self.start - STEP + 1.0;
            let mut latest = &self.members[0];
            let mut values = Vec::with_capacity(n);
            let mut levels = Vec::new();
            let mut confidence = 0.0;
            for member in &self.members {
                if member.freshness > latest.freshness {
                    latest = member;
                }
                values.push(member.value);
                levels.extend(member.level);
                confidence += member.confidence;
            }
            values.sort_unstable_by(f64::total_cmp);
            levels.sort_unstable_by(f64::total_cmp);
            let scale = if scored {
                PRELIMINARY_SAMPLE
            } else {
                TARGET_SAMPLE
            };
            let mut point = json!({
                "pointId": format!("{prefix}:{}-{}",
                    ryu_js::Buffer::new().format_finite(min), ryu_js::Buffer::new().format_finite(end)),
                "date": latest.date,
                "observedAt": latest.observed,
                "pmcRaids": end,
                "raidMin": min,
                "raidMax": end,
                "value": interpolated(&values, 0.5),
                "seriesId": null,
                "p25": interpolated(&values, 0.25),
                "p75": interpolated(&values, 0.75),
                "n": n,
                "sampleN": scored.then_some(n),
                "preliminary": scored && n < PRELIMINARY_SAMPLE,
                "confidence": confidence / n as f64 * (n as f64 / scale as f64).min(1.0),
            });
            if !levels.is_empty() {
                let level = interpolated(&levels, 0.5).floor();
                if level.is_finite() {
                    point["level"] = json!(level.max(0.0));
                }
            }
            self.points.push(point);
        }
        self.indices.clear();
        self.members.clear();
        self.start = 0.0;
    }

    fn add(&mut self, row: Member, prefix: &str, scored: bool) {
        if self.start > 0.0
            && row.bucket > self.end
            && (self.members.len() >= TARGET_SAMPLE || row.bucket >= self.start + WIDTH)
        {
            self.flush(prefix, scored);
        }
        if self.start == 0.0 {
            self.start = row.bucket;
        }
        self.end = row.bucket;
        if let Some(&index) = self.indices.get(&row.aid) {
            if row.freshness > self.members[index].freshness {
                self.members[index] = row;
            }
        } else {
            self.indices.insert(row.aid, self.members.len());
            self.members.push(row);
        }
    }
}

pub struct Metric {
    prefix: String,
    scored: bool,
    previous_bucket: f64,
    freshness: Option<f64>,
    overall: Window,
    by_hours: Vec<Window>,
}

impl Metric {
    pub fn new(name: &str, scored: bool, by_hours: bool) -> Self {
        Self {
            prefix: format!("{name}:overall"),
            scored,
            previous_bucket: 0.0,
            freshness: None,
            overall: Window::default(),
            by_hours: (0..if by_hours { BANDS.len() } else { 0 })
                .map(|_| Window::default())
                .collect(),
        }
    }

    pub fn add(&mut self, row: Member) -> Result<(), &'static str> {
        if row.bucket < self.previous_bucket {
            return Err("Population rows must be ordered by raid bucket");
        }
        self.previous_bucket = row.bucket;
        self.freshness = Some(
            self.freshness
                .map_or(row.freshness, |old| old.max(row.freshness)),
        );
        if let Some(window) = row
            .hours
            .and_then(hours_band)
            .and_then(|band| self.by_hours.get_mut(band))
        {
            window.add(row.clone(), &self.prefix, self.scored);
        }
        self.overall.add(row, &self.prefix, self.scored);
        Ok(())
    }

    pub fn finish(mut self, kind: Option<&str>) -> Value {
        self.overall.flush(&self.prefix, self.scored);
        let overall = self.overall.points;
        if let Some(kind) = kind {
            return json!({"kind": kind, "n": point_n(&overall), "confidence": confidence(&overall),
                "overall": overall, "freshnessAt": self.freshness});
        }
        let by_hours = self
            .by_hours
            .into_iter()
            .enumerate()
            .map(|(index, mut window)| {
                window.flush(&self.prefix, self.scored);
                let (min, max) = band(index);
                let label = match max {
                    Some(max) => format!("{min}–{max}"),
                    None => format!("{min}+"),
                };
                json!({"min": min, "max": max, "label": label, "n": point_n(&window.points),
                "confidence": confidence(&window.points), "points": window.points})
            })
            .collect::<Vec<_>>();
        json!({"overall": overall, "byHours": by_hours, "freshnessAt": self.freshness})
    }
}

fn point_n(points: &[Value]) -> u64 {
    points
        .last()
        .and_then(|point| point["n"].as_u64())
        .unwrap_or(0)
}

fn confidence(points: &[Value]) -> f64 {
    points
        .last()
        .and_then(|point| point["confidence"].as_f64())
        .unwrap_or(0.0)
}
