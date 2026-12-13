//! Native Regular PvP statistical model. It calculates evidence; it does not
//! issue bans, read user data, or write moderation records.
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
};

const MIN: usize = 30;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
const PRIOR_RAIDS: f64 = 20.0;
const DEFS: [(&str, &str, f64); 7] = [
    ("pmc_survival_rate", "survival", 30.0),
    ("longest_win_streak", "survival", 30.0),
    ("pmc_kd_ratio", "combat", 35.0),
    ("killed_pmc_per_raid", "combat", 35.0),
    ("pmc_all_kd_ratio", "combat", 20.0),
    ("pmc_kills_per_raid", "combat", 20.0),
    ("prestige", "progression", 35.0),
];

#[derive(Default, Clone, Copy)]
pub(crate) struct Counters {
    raids: Option<f64>,
    deaths: Option<f64>,
    survived: Option<f64>,
    kills: Option<f64>,
    killed_pmc: Option<f64>,
    streak: Option<f64>,
    prestige: Option<f64>,
}

#[derive(Default, Clone, Copy)]
struct Prior {
    survival: f64,
    deaths: f64,
    kills: f64,
    killed_pmc: f64,
}
impl Prior {
    fn from_value(raw: &Value) -> Self {
        if raw.is_null() {
            return Self::default();
        }
        let float = |key| number(&raw[key]).unwrap_or(f64::NAN);
        Self {
            survival: float("survival"),
            deaths: float("deaths"),
            kills: float("kills"),
            killed_pmc: float("killedPmc"),
        }
    }

    fn json(self) -> Value {
        json!({"survival":self.survival,"deaths":self.deaths,"kills":self.kills,"killedPmc":self.killed_pmc})
    }
}
fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}
fn count(value: &Value) -> Option<f64> {
    number(value).filter(|n| (0.0..=MAX_SAFE).contains(n) && n.fract() == 0.0)
}
impl Counters {
    fn new(raw: &Value) -> Self {
        Self {
            raids: count(&raw["raids"]),
            deaths: count(&raw["deaths"]),
            survived: count(&raw["survived"]),
            kills: count(&raw["kills"]),
            killed_pmc: count(&raw["killedPmc"]),
            streak: count(&raw["streak"]),
            prestige: count(&raw["prestige"]),
        }
        .validated()
    }

    pub(crate) fn stored_columns(stats: &Value) -> [Option<f64>; 7] {
        let raw = Self::stored(stats);
        [
            raw.raids,
            raw.deaths,
            raw.survived,
            raw.kills,
            raw.killed_pmc,
            raw.streak,
            raw.prestige,
        ]
    }
    fn stored(stats: &Value) -> Self {
        if let Some(raw) = stats.get("regularRiskInputs") {
            return Self::new(raw);
        }
        let exact =
            number(&stats["pvpStatsVersion"]) == Some(1.0) && stats["pvpStatsKnown"] != false;
        let positive = |key: &str| count(&stats[key]).filter(|n| *n > 0.0);
        let combat = |key: &str| {
            if exact {
                count(&stats[key])
            } else {
                positive(key)
            }
        };
        Self {
            raids: combat("pmcRaids"),
            deaths: combat("pmcDeaths"),
            survived: positive("pmcSurvived"),
            kills: positive("pmcKills"),
            killed_pmc: if stats["pvpStatsKnown"] == false {
                None
            } else {
                combat("pmcKilledPmc")
            },
            streak: positive("longestWinStreak"),
            prestige: positive("prestige"),
        }
        .validated()
    }

    fn validated(mut self) -> Self {
        let Some(raids) = self.raids else {
            return Self {
                prestige: self.prestige,
                ..Self::default()
            };
        };
        self.deaths = self.deaths.filter(|n| *n <= raids);
        self.survived = self.survived.filter(|n| *n <= raids);
        self.streak = self.streak.filter(|n| *n <= raids);
        if self
            .deaths
            .zip(self.survived)
            .is_some_and(|(a, b)| a + b > raids)
        {
            self.deaths = None;
            self.survived = None;
        }
        let valid_kills = |n: &f64| *n < 2_000_000_000.0 && (raids > 0.0 || *n == 0.0);
        self.kills = self.kills.filter(valid_kills);
        self.killed_pmc = self
            .killed_pmc
            .filter(valid_kills)
            .filter(|pmc| self.kills.is_none_or(|kills| *pmc <= kills));
        self
    }

    fn values(self, prior: Prior) -> [Option<f64>; 7] {
        let raids = self.raids.filter(|n| *n > 0.0);
        let rate = |n: Option<f64>, anchor| {
            n.zip(raids)
                .map(|(n, raids)| (n + PRIOR_RAIDS * anchor) / (raids + PRIOR_RAIDS))
        };
        let kd = |n: Option<f64>, anchor| {
            n.zip(raids).zip(self.deaths).map(|((n, _), deaths)| {
                let d = deaths + PRIOR_RAIDS * prior.deaths;
                (n + PRIOR_RAIDS * anchor) / if d.is_nan() { d } else { d.max(1.0) }
            })
        };
        [
            rate(self.survived, prior.survival).map(|p| p * 100.0),
            self.streak,
            kd(self.killed_pmc, prior.killed_pmc),
            rate(self.killed_pmc, prior.killed_pmc),
            kd(self.kills, prior.kills),
            rate(self.kills, prior.kills),
            self.prestige,
        ]
    }
}

fn trimmed_mean(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    let trim = n / 10;
    sorted[trim..n - trim]
        .iter()
        .fold(0.0, |sum, value| sum + value)
        / (n - 2 * trim) as f64
}
fn sorted(values: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut list = values.collect::<Vec<_>>();
    list.sort_by(f64::total_cmp);
    list
}
fn representative(list: &[Counters]) -> Prior {
    let mean = |extract: fn(&Counters) -> Option<f64>| {
        let rates = sorted(list.iter().filter_map(|row| {
            extract(row)
                .zip(row.raids.filter(|n| *n > 0.0))
                .map(|(n, d)| n / d)
        }));
        if rates.len() < MIN {
            0.0
        } else {
            trimmed_mean(&rates)
        }
    };
    Prior {
        survival: mean(|r| r.survived),
        deaths: mean(|r| r.deaths),
        kills: mean(|r| r.kills),
        killed_pmc: mean(|r| r.killed_pmc),
    }
}
pub(crate) fn baseline(peers: &[Value], center: &Value, excluded: &Value) -> Value {
    let (Some(hours), Some(raids)) = (number(&center["hours"]), number(&center["pmcRaids"])) else {
        return json!({"n":0,"metrics":{},"strategy":"matched","percent":10});
    };
    let mut metrics = Map::<String, Value>::new();
    let mut largest_n = 0;
    let mut largest_percent = 10;
    let excluded = number(excluded);
    for percent in [10, 15, 20, 30] {
        let span = f64::from(percent) / 100.0;
        let rows = peers
            .iter()
            .filter_map(|peer| {
                let h = number(&peer["hours"])?;
                let raw = &peer["raw"];
                let r = number(&raw["raids"])?;
                (number(&peer["aid"]) != excluded
                    && h > 0.0
                    && (h - hours).abs() <= hours * span
                    && (r - raids).abs() <= raids * span)
                    .then(|| Counters::new(raw))
            })
            .collect::<Vec<_>>();
        largest_n = largest_n.max(rows.len());
        let prior = representative(&rows);
        let values = rows
            .into_iter()
            .map(|row| row.values(prior))
            .collect::<Vec<_>>();
        for (index, (key, _, _)) in DEFS.iter().enumerate() {
            if metrics
                .get(*key)
                .and_then(|v| v["n"].as_u64())
                .is_some_and(|n| n >= MIN as u64)
            {
                continue;
            }
            let ordered = sorted(values.iter().filter_map(|r| r[index]));
            let n = ordered.len();
            let mean = if n == 0 { 0.0 } else { trimmed_mean(&ordered) };
            let std = if n == 0 {
                0.0
            } else {
                (ordered
                    .iter()
                    .map(|v| {
                        let delta = v - mean;
                        delta * delta
                    })
                    .fold(0.0, |sum, value| sum + value)
                    / n as f64)
                    .sqrt()
            };
            let quantile = |p: f64| {
                if n == 0 {
                    0.0
                } else {
                    ordered[(n as f64 * p).ceil() as usize - 1]
                }
            };
            metrics.insert((*key).into(),json!({"n":n,"mean":mean,"std":std,"p90":quantile(0.9),"p99":quantile(0.99),"percent":percent,"prior":prior.json()}));
            if n >= MIN {
                largest_percent = largest_percent.max(percent);
            }
        }
    }
    json!({"n":largest_n,"metrics":metrics,"strategy":"matched","percent":largest_percent})
}

const KAPPA: &[&str] = &["664f1f8768508d74604bf556", "6a60f75f1a1222ee000baf0d"];
const ULTRA: &str = "6514143d59647d2cb3213c93";
pub(crate) const EVENTS: &[&str] = &[
    "660fe21454670811e304c045", // Maslenitsa
    "668bf47c781d446fdc083711", // High Competition
    "6634cae870af846d2868dada", // Local Strong Man
    "6634ca69ee506a5c3e61be56", // Involved in Peace
    "6634c8886e083a141f4aa3f4", // Cardinal Richelieu
    "66742c003a67b164a300fcbf", // A Key to Salvation
    "66e2a7e5919bad697104f4b3", // Highway to the Danger Zone
    "670feb95a4e71050310cc14b", // Complete Remission
    "670febed5ee0fc738a0965a4", // Fatal Outcome
    "675998a894008342eb04e47f", // Khorovod
    "67a0e57117e34930e50075f3", // In Search of an Exit
    "67a0e57b972c11a3f50773b2", // Dungeon Master
    "685d3d6b81d993fda109cdb8", // One Last Ride
    "685d6539127e4806240f3bcd", // Through to the End
    "68936a7a672ffe94a509446b", // Targrad Tales
    "693a83434cb1cf587c0a63f9", // Whiteout
    "6984ab58ee0ae2c0d5075f33", // Duck Hunt
    "69de1be5d378f8aef8008409", // Habet, hoc habet!
    "69de1c2be33584b09a098e93", // Morituri te salutant
    "6a04f93d7a6a2b325906bb5c", // Awaiting Departure
];

fn evidence(factor: &Value) -> f64 {
    factor["evidencePoints"].as_f64().unwrap_or(0.0)
}
fn points(factor: &Value) -> f64 {
    factor["points"].as_f64().unwrap_or(0.0)
}

pub(crate) fn score(stats: &Value, baseline: &Value, achievements: &Value) -> Value {
    let hours = number(&stats["hoursPlayed"]).filter(|n| *n > 0.0);
    let multiplier = 1.0 + 2.0 * (1.0 - hours.unwrap_or(1000.0) / 1000.0).max(0.0);
    let raw = Counters::stored(stats);
    let baseline = if baseline["strategy"] == "matched" {
        &baseline["metrics"]
    } else {
        &Value::Null
    };
    let mut factors=DEFS.iter().enumerate().map(|(index,(key,group,weight))|{
        let b=&baseline[key];
        let value=raw.values(Prior::from_value(&b["prior"]))[index];
        let mean=number(&b["mean"]);
        let p90=number(&b["p90"]);
        let p99=number(&b["p99"]);
        let available=hours.is_some() && value.is_some_and(f64::is_finite)
            && count(&b["n"]).is_some_and(|n|n>=MIN as f64)
            && mean.is_some_and(|n|n>=0.0)
            && p90.zip(p99).is_some_and(|(a,b)|a>=0.0 && b>=a);
        let strength=if available && value>p90 {
            let mean=mean.unwrap();let lo=p90.unwrap();let hi=p99.unwrap();
            (value.unwrap()-lo)/(hi-lo).max(mean.abs()*0.5).max(1.0)
        } else {0.0};
        let ratio=if available && mean.unwrap()>0.0 {Some(value.unwrap()/mean.unwrap())}else{None};
        let mut f=json!({"key":key,"group":group,"value":value.unwrap_or(0.0),"z":null,"available":available,
            "cohortMean":b["mean"],"cohortN":b.get("n").filter(|v|!v.is_null()).cloned().unwrap_or(json!(0)),
            "p90":b["p90"],"p99":b["p99"],"ratio":ratio,
            "hoursMultiplier":multiplier,"evidencePoints":if available {(weight*strength*multiplier).min(100.0)}else{0.0},"points":0});
        if let Some(percent)=b.get("percent") {f["cohortPercent"]=percent.clone();}
        if hours.is_none() || value.is_none() {f["reason"]=json!("missing_metric");}
        else if !available {f["reason"]=json!("insufficient_cohort");}
        f
    }).collect::<Vec<_>>();
    let owned = achievements["ownedIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<HashSet<_>>();
    let mut family = Vec::<Value>::new();
    let mut positions = HashMap::<&str, usize>::new();
    for a in achievements["stats"].as_array().into_iter().flatten() {
        let Some(id) = a["id"]
            .as_str()
            .filter(|id| owned.contains(id) && !EVENTS.contains(id))
        else {
            continue;
        };
        let ka = KAPPA.contains(&id);
        let name = if ka { "kappa" } else { id };
        let critical = ka || id == ULTRA;
        let early_hours = number(&a["earlyHours"]);
        let mean = number(&a["meanHours"]);
        let sample = number(&a["samplePct"]);
        let reliable = hours.is_some()
            && count(&a["hoursOwners"]).is_some_and(|n| n >= MIN as f64)
            && early_hours
                .zip(mean)
                .is_some_and(|(a, b)| a > 0.0 && b >= a)
            && (critical || sample.is_some_and(|n| (0.0..=100.0).contains(&n)));
        let ratio = reliable.then(|| hours.unwrap() / early_hours.unwrap());
        let early = ratio.map_or(0.0, |n| (1.0 - n).clamp(0.0, 1.0));
        let rarity = sample.map_or(0.0, |n| (1.0 - n / 100.0).clamp(0.0, 1.0));
        let value = (35.0 * multiplier * early * if critical { 1.0 } else { rarity })
            .min(if critical { 85.0 } else { 35.0 });
        let mut f = json!({"key":"ach_early","achievementId":id,"group":"progression","value":stats["hoursPlayed"],
            "z":null,"available":reliable,"cohortN":a.get("hoursOwners").filter(|v|!v.is_null()).cloned().unwrap_or(json!(0)),
            "p90":null,"p99":null,"ownerHoursP20":reliable.then_some(early_hours).flatten(),
            "ratio":ratio,"hoursMultiplier":multiplier,"evidencePoints":value,"points":0});
        if let Some(mean) = a.get("meanHours") {
            f["cohortMean"] = mean.clone();
        }
        if !reliable {
            f["reason"] = json!("insufficient_owners");
        }
        if let Some(index) = positions.get(name).copied() {
            if value > evidence(&family[index]) {
                family[index] = f;
            }
        } else {
            positions.insert(name, family.len());
            family.push(f);
        }
    }
    factors.extend(family);
    let best = |group| {
        let mut chosen: Option<usize> = None;
        for (i, f) in factors.iter().enumerate() {
            if f["group"] == group
                && f["available"] == true
                && chosen.is_none_or(|previous| evidence(f) > evidence(&factors[previous]))
            {
                chosen = Some(i);
            }
        }
        chosen
    };
    let survival = best("survival");
    let combat = best("combat");
    let progression = best("progression");
    let combat_side = match (survival, combat) {
        (Some(s), Some(c)) if evidence(&factors[c]) > evidence(&factors[s]) => Some(c),
        (s, c) => s.or(c),
    };
    let mut winners = [combat_side, progression]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    winners.sort_by(|a, b| evidence(&factors[*b]).total_cmp(&evidence(&factors[*a])));
    let primary = winners.first().copied();
    if let Some(i) = primary {
        factors[i]["points"] = json!(evidence(&factors[i]).min(100.0));
    }
    let corroboration = primary.map_or(0.0, |i| {
        winners
            .iter()
            .skip(1)
            .map(|j| evidence(&factors[*j]) * 0.2)
            .fold(0.0, |sum, value| sum + value)
            .min(15.0)
            .min(100.0 - points(&factors[i]))
    });
    let available = factors.iter().filter(|f| f["available"] == true).count();
    let confidence = available as f64 / factors.len().max(1) as f64;
    let availability = if available == 0 {
        "unavailable"
    } else if available < factors.len() {
        "partial"
    } else {
        "available"
    };
    factors.push(json!({"key":"compound_anomaly","group":"corroboration","value":corroboration,"z":null,
        "available":primary.is_some(),"evidencePoints":corroboration,"points":corroboration,"hoursMultiplier":multiplier}));
    let total = factors
        .iter()
        .map(points)
        .fold(0.0, |sum, value| sum + value);
    let score = total.round().min(100.0) as u8;
    if let Some(i) = primary {
        factors[i]["points"] = json!(points(&factors[i]) + (f64::from(score) - total));
    }
    let sample_n = factors
        .iter()
        .filter(|f| f["available"] == true)
        .filter_map(|f| number(&f["cohortN"]))
        .fold(0.0, f64::max);
    factors.sort_by(|a, b| points(b).total_cmp(&points(a)));
    let tier = match score {
        0..=19 => "low",
        20..=44 => "medium",
        45..=69 => "high",
        _ => "severe",
    };
    json!({"score":score,"tier":tier,"factors":factors,"sampleN":sample_n,"basedOnSample":available>0,
        "availability":availability,"confidence":confidence,"hoursMultiplier":multiplier})
}

pub(crate) fn run() -> i32 {
    const LIMIT: u64 = 3 * 1024 * 1024;
    let mut bytes = Vec::new();
    let input = std::io::stdin()
        .lock()
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()
        .filter(|len| *len as u64 <= LIMIT)
        .and_then(|_| serde_json::from_slice::<Value>(&bytes).ok());
    let Some(input) = input.filter(|value| value["stats"].is_object()) else {
        eprintln!("invalid Regular risk model input");
        return 2;
    };
    let baseline = if let Some(peers) = input["peers"].as_array() {
        if peers.len() > 2000 || count(&input["excludeAid"]).is_none() {
            eprintln!("invalid Regular risk cohort");
            return 2;
        }
        baseline(peers, &input["center"], &input["excludeAid"])
    } else {
        input["baseline"].clone()
    };
    crate::log_json(
        &json!({"baseline":baseline,"risk":score(&input["stats"],&baseline,&input["achievements"])}),
    );
    0
}
