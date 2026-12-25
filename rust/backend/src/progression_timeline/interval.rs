//! Interval arithmetic shared by timeline rates and progression risk.
use super::series::{coerced, number};
use super::storage::Row;

const DAY_MS: f64 = 86_400_000.0;
const KEYS: [&str; 7] = [
    "experience",
    "pmc_raids",
    "scav_raids",
    "pmc_survived",
    "pmc_deaths",
    "pmc_kills",
    "killed_pmc",
];

#[derive(Clone, Copy, Default)]
pub struct Counters {
    pub experience: f64,
    pub raids: f64,
    scav_raids: f64,
    survived: f64,
    deaths: f64,
    kills: f64,
    killed_pmc: f64,
    exact: Option<f64>,
}

impl Counters {
    pub fn read(row: &Row, prefix: &str) -> Option<Self> {
        let [
            experience,
            raids,
            scav_raids,
            survived,
            deaths,
            kills,
            killed_pmc,
        ] = KEYS.map(|key| coerced(row.get(format!("{prefix}{key}").as_str())));
        let exact = match row.get(format!("{prefix}pmc_killed_pmc").as_str()) {
            None | Some(serde_json::Value::Null) => None,
            value => Some(coerced(value)?).filter(|n| *n >= 0.0),
        };
        let counters = Self {
            experience: experience?,
            raids: raids?,
            scav_raids: scav_raids?,
            survived: survived?,
            deaths: deaths?,
            kills: kills?,
            killed_pmc: killed_pmc?,
            exact,
        };
        [
            counters.experience,
            counters.raids,
            counters.scav_raids,
            counters.survived,
            counters.deaths,
            counters.kills,
            counters.killed_pmc,
        ]
        .iter()
        .all(|n| *n >= 0.0)
        .then_some(counters)
    }

    // Sum the best known value per interval. Missing exact history continues
    // to use the established legacy counter, never an invented exact zero.
    pub fn add_interval(&mut self, other: Self) {
        self.experience += other.experience;
        self.raids += other.raids;
        self.scav_raids += other.scav_raids;
        self.survived += other.survived;
        self.deaths += other.deaths;
        self.kills += other.kills;
        self.killed_pmc += other.exact.unwrap_or(other.killed_pmc);
    }

    pub fn metrics(self, days: f64, exact: bool) -> Option<Metrics> {
        // Both callers use a synthetic elapsed-millisecond interval.
        let elapsed_ms = days * DAY_MS;
        if !elapsed_ms.is_finite() || elapsed_ms <= 0.0 {
            return None;
        }
        let days = elapsed_ms / DAY_MS;
        let pvp = self.exact.filter(|_| exact).unwrap_or(self.killed_pmc);
        let other = (self.kills - pvp).max(0.0);
        let kd = |kills| {
            if self.deaths == 0.0 {
                kills
            } else {
                kills / self.deaths
            }
        };
        let per_raid = |value| (self.raids > 0.0).then(|| value / self.raids);
        Some(Metrics {
            xp_day: self.experience / days,
            raids_day: self.raids / days,
            pvp_day: pvp / days,
            other_day: other / days,
            pvp_raid: per_raid(pvp),
            other_raid: per_raid(other),
            survival: per_raid(self.survived),
            pvp_kd: kd(pvp),
            ai_kd: kd(other),
            overall_kd: kd(self.kills),
            xp_raid: per_raid(self.experience),
            all_kills_raid: per_raid(self.kills),
        })
    }
}

pub struct Metrics {
    pub xp_day: f64,
    pub raids_day: f64,
    pub pvp_day: f64,
    pub other_day: f64,
    pub pvp_raid: Option<f64>,
    pub other_raid: Option<f64>,
    pub survival: Option<f64>,
    pub pvp_kd: f64,
    pub ai_kd: f64,
    pub overall_kd: f64,
    pub xp_raid: Option<f64>,
    pub all_kills_raid: Option<f64>,
}

pub fn chart(row: &Row) -> Option<Metrics> {
    if row.get("status").and_then(serde_json::Value::as_str) != Some("valid") {
        return None;
    }
    Counters::read(row, "delta_")?.metrics(number(row, "elapsed_days")?, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_and_legacy_interval_totals_keep_their_own_observations() {
        let exact = Counters {
            raids: 10.0,
            deaths: 5.0,
            kills: 20.0,
            killed_pmc: 12.0,
            exact: Some(8.0),
            ..Counters::default()
        };
        let legacy = Counters {
            raids: 10.0,
            deaths: 5.0,
            kills: 20.0,
            killed_pmc: 4.0,
            ..Counters::default()
        };
        let mut totals = Counters::default();
        totals.add_interval(exact);
        totals.add_interval(legacy);
        let result = totals.metrics(2.0, false).unwrap();
        assert_eq!(result.pvp_day, 6.0);
        assert_eq!(result.pvp_raid, Some(0.6));
        assert_eq!(result.other_day, 14.0);
        assert_eq!(result.pvp_kd, 1.2);
    }
}
