//! Same per-mode neutral TSR displayed by the Arena preview in Next.
use serde_json::Value;
use std::sync::OnceLock;

const METRICS: [&str; 4] = [
    "kd_ratio",
    "kills_per_match",
    "damage_per_match",
    "win_rate",
];
const WEIGHTS: [f64; 4] = [0.35, 0.25, 0.20, 0.20];
const PRIOR: f64 = 30.;
const MAX_COUNT: f64 = 9_007_199_254_740_991.;
static BASE: OnceLock<Value> = OnceLock::new();
fn reference() -> &'static Value {
    BASE.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../shared/arena_tsr_baselines.json"))
            .expect("valid checked-in Arena TSR reference")
    })
}
pub(super) fn rate(numbers: [Option<f64>; 10], mode: &str) -> (Option<f64>, String) {
    let bad = |reason: &str| (None, format!("arena.tsr.reason.{reason}"));
    let [matches, wins, losses, kills, deaths, _, _, damage, _, _] = numbers;
    if matches == Some(0.) {
        return bad(if numbers.into_iter().flatten().any(|n| n != 0.) {
            "inconsistent_results"
        } else {
            "no_matches"
        });
    }
    let count = |v: Option<f64>| v.filter(|n| (0. ..=MAX_COUNT).contains(n) && n.fract() == 0.);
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
    let denom = matches + PRIOR;
    let adjusted = [
        adjusted_kills / (deaths + PRIOR * base_kill / base_kd),
        adjusted_kills / denom,
        (damage + PRIOR * base_damage) / denom,
        (100. * wins + PRIOR * base_win) / denom,
    ];
    if adjusted.iter().any(|n| !n.is_finite() || *n < 0.) {
        return bad("missing_counters");
    }
    let score = adjusted
        .into_iter()
        .zip(baseline)
        .zip(WEIGHTS)
        .map(|((v, b), w)| 0.5 * w * (v / b).clamp(0.25, 4.).log2())
        .sum::<f64>();
    (
        Some((1. + score).clamp(0., 2.)),
        if matches < 50. {
            "arena.tsr.provisional"
        } else {
            "leaderboard.preview.ratingBaseline"
        }
        .into(),
    )
}
