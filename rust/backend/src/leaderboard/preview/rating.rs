//! Native Arena TSR for both the leaderboard card and the full profile.
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

const METRICS: [&str; 4] = [
    "kd_ratio",
    "kills_per_match",
    "damage_per_match",
    "win_rate",
];
const WEIGHTS: [f64; 4] = [0.35, 0.25, 0.20, 0.20];
const COUNTERS: [&str; 10] = [
    "matches",
    "wins",
    "losses",
    "kills",
    "deaths",
    "assists",
    "headshots",
    "damage",
    "round_mvp",
    "match_mvp",
];
const PRIOR: f64 = 30.;
const MAX_COUNT: f64 = 9_007_199_254_740_991.;
static BASE: OnceLock<Value> = OnceLock::new();
fn reference() -> &'static Value {
    BASE.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../shared/arena_tsr_baselines.json"))
            .expect("valid checked-in Arena TSR reference")
    })
}
fn count(v: Option<f64>) -> Option<f64> {
    v.filter(|n| (0. ..=MAX_COUNT).contains(n) && n.fract() == 0.)
}
#[derive(Clone, Copy)]
struct ModeRating {
    matches: Option<f64>,
    answer: Result<(f64, [f64; 4]), &'static str>,
}
impl ModeRating {
    fn payload(self) -> Value {
        match self.answer {
            Err(reason) => {
                json!({"rating":null,"matches":self.matches,"displayReady":false,"provisional":true,
                "reason":reason,"contributions":null})
            }
            Ok((rating, parts)) => {
                json!({"rating":rating,"matches":self.matches,"displayReady":true,
                "provisional":self.matches.is_some_and(|matches|matches<50.),"reason":null,
                "contributions":METRICS.into_iter().zip(parts).map(|(key,value)|(key.into(),json!(value))).collect::<Map<_,_>>()})
            }
        }
    }
    fn missing(matches: Option<f64>, reason: &'static str) -> Self {
        Self {
            matches,
            answer: Err(reason),
        }
    }
}
fn evaluate(numbers: [Option<f64>; 10], mode: &str) -> ModeRating {
    let [matches, wins, losses, kills, deaths, _, _, damage, _, _] = numbers;
    let bad = |reason| ModeRating::missing(count(matches), reason);
    if matches == Some(0.) {
        return bad(if numbers.into_iter().flatten().any(|n| n != 0.) {
            "inconsistent_results"
        } else {
            "no_matches"
        });
    }
    let (Some(matches), Some(wins), Some(kills), Some(deaths), Some(damage)) = (
        count(matches),
        count(wins),
        count(kills),
        count(deaths),
        damage.filter(|n| n.is_finite() && *n >= 0.),
    ) else {
        return bad("missing_counters");
    };
    if wins > matches
        || losses.is_some_and(|losses| count(Some(losses)).is_none() || wins + losses > matches)
    {
        return bad("inconsistent_results");
    }
    let mut baseline = [0.; 4];
    for (i, key) in METRICS.iter().enumerate() {
        let v = &reference()["modes"][mode][key];
        let (Some(value), Some(count)) = (
            v[0].as_f64().filter(|n| *n > 0.),
            v[1].as_u64().filter(|n| *n >= 200),
        ) else {
            return bad("insufficient_reference");
        };
        if !value.is_finite() || count as f64 > MAX_COUNT || *key == "win_rate" && value > 100. {
            return bad("insufficient_reference");
        }
        baseline[i] = value;
    }
    let [base_kd, base_kill, base_damage, base_win] = baseline;
    let adjusted_kills = kills + PRIOR * base_kill;
    let denominator = matches + PRIOR;
    let adjusted = [
        adjusted_kills / (deaths + PRIOR * base_kill / base_kd),
        adjusted_kills / denominator,
        (damage + PRIOR * base_damage) / denominator,
        (100. * wins + PRIOR * base_win) / denominator,
    ];
    if adjusted.iter().any(|n| !n.is_finite() || *n < 0.) {
        return bad("missing_counters");
    }
    let parts = std::array::from_fn(|i| {
        0.5 * WEIGHTS[i] * (adjusted[i] / baseline[i]).clamp(0.25, 4.).log2()
    });
    ModeRating {
        matches: Some(matches),
        answer: Ok(((1. + parts.iter().sum::<f64>()).clamp(0., 2.), parts)),
    }
}
pub(super) fn rate(numbers: [Option<f64>; 10], mode: &str) -> (Option<f64>, String) {
    let info = evaluate(numbers, mode);
    match info.answer {
        Err(reason) => (None, format!("arena.tsr.reason.{reason}")),
        Ok((rating, _)) => (
            Some(rating),
            if info.matches.is_some_and(|n| n < 50.) {
                "arena.tsr.provisional"
            } else {
                "leaderboard.preview.ratingBaseline"
            }
            .into(),
        ),
    }
}
pub(crate) fn full_profile(profile: &Value) -> Value {
    let mut modes = Map::new();
    let mut complete = true;
    let mut observed = 0.;
    let mut rated = 0.;
    let mut sum = 0.;
    let mut contributions = [0.; 4];
    for mode in crate::arena::MODES {
        let values = COUNTERS.map(|name| profile["modes"][mode]["counters"][name].as_f64());
        let evaluation = evaluate(values, mode);
        let matches = evaluation.matches.unwrap_or_default();
        observed += matches;
        if let Ok((rating, parts)) = evaluation.answer {
            rated += matches;
            sum += matches * rating;
            for (i, part) in parts.into_iter().enumerate() {
                contributions[i] += matches * part;
            }
        } else if evaluation.answer != Err("no_matches") {
            complete = false;
        }
        modes.insert(mode.into(), evaluation.payload());
    }
    let total = count(profile["overall"]["counters"]["matches"].as_f64());
    complete &= total == Some(observed) && observed == rated;
    let overall = if complete && rated > 0. {
        ModeRating {
            matches: total,
            answer: Ok((sum / rated, contributions.map(|part| part / rated))),
        }
    } else {
        ModeRating::missing(
            total,
            if complete && total == Some(0.) {
                "no_matches"
            } else {
                "incomplete_coverage"
            },
        )
    };
    let mut data = overall.payload();
    if complete && rated > 0. {
        data["provisional"] = json!(rated < 50.);
    }
    data["complete"] = json!(complete);
    data["ratedMatches"] = json!(rated);
    json!({"version":"0.1","referenceVersion":reference()["version"],"overall":data,"modes":modes})
}
