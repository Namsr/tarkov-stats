#[path = "../../shared/leaderboard_score.rs"]
mod leaderboard_score;
use leaderboard_score::{Formula, count, metric};

#[unsafe(no_mangle)]
pub extern "C" fn leaderboard_score_v1(
    kill_weight: f64,
    kd_weight: f64,
    rate_weight: f64,
    smoothing: f64,
    total_ref: f64,
    kill_ref: f64,
    death_ref: f64,
    minimum_sample: f64,
    matches: f64,
    kills: f64,
    deaths: f64,
    hours: f64,
) -> f64 {
    if !count(minimum_sample)
        || !count(matches)
        || matches < minimum_sample
        || !count(kills)
        || !count(deaths)
        || !metric(hours)
    {
        return f64::NAN;
    }
    Formula::new(&[
        kill_weight,
        kd_weight,
        rate_weight,
        smoothing,
        total_ref,
        kill_ref,
        death_ref,
    ])
    .map_or(f64::NAN, |f| f.score(matches, kills, deaths, hours))
}
