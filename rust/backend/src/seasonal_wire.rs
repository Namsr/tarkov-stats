pub(crate) const PARSER_VERSION: i64 = 1;
use crate::{
    config,
    tarkov_profile_parser::{self, Level},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io::Read, sync::LazyLock};

const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
pub(crate) const PRESTIGE: [&str; 6] = [
    "676091c0f457869a94017a23",
    "676094451fec2f7426093be6",
    "6842c25bd02bc07d70054019",
    "6842c27a38482d35ac0bd847",
    "68d3fe84757f8967ec09099b",
    "68d3ff840531ed76e808866c",
];
static LEVELS: LazyLock<Vec<Level>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../shared/player-levels-2026-07-22.json"))
        .expect("validated embedded Seasonal XP reference")
});
type Validation<T> = Result<T, (&'static str, String)>;
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Contract {
    GameMode,
    ProfileSection,
    DirectProfile,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Options {
    enabled: bool,
    confirmed_contract: Option<Contract>,
    cycle_id: String,
    season_starts_at: i64,
    season_ends_at: Option<i64>,
    #[serde(default, deserialize_with = "supplied_number")]
    lifetime_pvp_hours: Option<Option<f64>>,
}
impl Options {
    pub(crate) fn collector(
        cycle_id: String,
        season_starts_at: i64,
        season_ends_at: Option<i64>,
        contract: Contract,
    ) -> Self {
        Self {
            enabled: true,
            confirmed_contract: Some(contract),
            cycle_id,
            season_starts_at,
            season_ends_at,
            lifetime_pvp_hours: None,
        }
    }
    pub(crate) fn bounds(&self) -> (i64, Option<i64>) {
        (self.season_starts_at, self.season_ends_at)
    }
}
fn supplied_number<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<f64>>, D::Error> {
    Option::<f64>::deserialize(d).map(Some)
}
type Object = serde_json::Map<String, Value>;
fn invalid(message: impl Into<String>) -> (&'static str, String) {
    ("invalid_payload", message.into())
}
fn record<'a>(v: &'a Value, field: &str) -> Validation<&'a Object> {
    v.as_object()
        .ok_or_else(|| invalid(format!("{field} must be an object")))
}
fn field<'a>(v: &'a Object, key: &str) -> &'a Value {
    v.get(key).unwrap_or(&Value::Null)
}
fn required<'a>(v: &'a Value, field: &str) -> Validation<&'a str> {
    v.as_str()
        .filter(|s| !config::trim(s).is_empty())
        .ok_or_else(|| invalid(format!("{field} must be a non-empty string")))
}
fn finite(v: &Value, field: &str) -> Validation<f64> {
    v.as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| invalid(format!("{field} must be a finite number")))
}
fn integer(v: &Value, field: &str) -> Validation<i64> {
    let n = finite(v, field)?;
    if (0.0..=MAX_SAFE).contains(&n) && n.fract() == 0.0 {
        Ok(n as i64)
    } else {
        Err(invalid(format!(
            "{field} must be a non-negative safe integer"
        )))
    }
}
fn timestamp(v: &Value, field: &str) -> Validation<i64> {
    let n = finite(v, field)?;
    if !(1_000_000_000.0..10_000_000_000_000.0).contains(&n) {
        return Err(invalid(format!("{field} is not a Unix timestamp")));
    }
    Ok(if n < 10_000_000_000.0 { n * 1000.0 } else { n } as i64)
}
fn stats<'a>(profile: &'a Object, mode: &str) -> Validation<&'a Object> {
    let label = format!("profile.{mode}");
    record(
        field(record(field(profile, mode), &label)?, "eft"),
        &format!("{label}.eft"),
    )
}
fn items<'a>(eft: &'a Object, mode: &str) -> Validation<Vec<&'a Object>> {
    let label = format!("profile.{mode}.eft.overAllCounters");
    field(record(field(eft, "overAllCounters"), &label)?, "Items")
        .as_array()
        .ok_or_else(|| invalid(format!("{label}.Items must be an array")))?
        .iter()
        .enumerate()
        .map(|(i, v)| record(v, &format!("{label}.Items[{i}]")))
        .collect()
}
fn counter(items: &[&Object], keys: &[&str]) -> Validation<Option<i64>> {
    let found = items.iter().find(|entry| {
        field(entry, "Key").as_array().is_some_and(|values| {
            values.len() == keys.len()
                && values
                    .iter()
                    .zip(keys)
                    .all(|(value, key)| value.as_str() == Some(key))
        })
    });
    found
        .map(|entry| {
            integer(
                field(entry, "Value"),
                &format!("counter {}", keys.join("/")),
            )
        })
        .transpose()
}
fn side_hours(efts: [&Object; 2]) -> Validation<Option<f64>> {
    for (eft, mode) in efts.into_iter().zip(["pmcStats", "scavStats"]) {
        let value = field(eft, "totalInGameTime");
        if value.is_null() {
            continue;
        }
        let label = format!("profile.{mode}.eft.totalInGameTime");
        let seconds = finite(value, &label)?;
        if seconds < 0.0 {
            return Err(invalid(format!("{label} must be non-negative")));
        }
        return Ok(Some((seconds / 3600.0 * 10.0).round() / 10.0));
    }
    Ok(None)
}
fn achievements(profile: &Object) -> Validation<Option<Vec<(&str, i64)>>> {
    let Some(raw) = profile.get("achievements") else {
        return Ok(None);
    };
    if raw.as_array().is_some_and(Vec::is_empty) {
        return Ok(Some(vec![]));
    }
    let mut names = record(raw, "profile.achievements")?
        .iter()
        .map(|(id, v)| {
            timestamp(v, &format!("profile.achievements.{id}")).map(|at| (id.as_str(), at))
        })
        .collect::<Validation<Vec<_>>>()?;
    // Achievement IDs are upstream hexadecimal identifiers. Keep human-readable legacy
    // fixture IDs in a stable, case-insensitive order as well.
    names.sort_by_cached_key(|(id, _)| (id.to_ascii_lowercase(), *id));
    Ok(Some(names))
}
#[derive(Default)]
struct Activity {
    access: Option<i64>,
    leaderboard: Option<i64>,
    common: Option<Vec<Value>>,
    mastery: Option<Vec<Value>>,
}
fn activities(profile: &Object) -> Validation<Activity> {
    let Some(value) = profile.get("skills") else {
        return Ok(Activity::default());
    };
    let skills = record(value, "profile.skills")?;
    let common = field(skills, "Common")
        .as_array()
        .ok_or_else(|| invalid("profile.skills.Common must be an array"))?;
    let mut result = Activity::default();
    for (index, v) in common.iter().enumerate() {
        let prefix = format!("profile.skills.Common[{index}]");
        let s = record(v, &prefix)?;
        let date = field(s, "LastAccess");
        if date.is_null() {
            continue;
        }
        let label = format!("{prefix}.LastAccess");
        let at = finite(date, &label)?;
        let progress = field(s, "Progress");
        let progress = if progress.is_null() {
            0.0
        } else {
            finite(progress, &format!("{prefix}.Progress"))?
        };
        if at > 0.0 {
            let millis = timestamp(date, &label)?;
            result.access = result.access.max(Some(millis));
            if progress > 0.0 {
                result.leaderboard = result.leaderboard.max(Some(millis));
            }
        }
    }
    result.common = Some(common.clone());
    if let Some(raw) = skills.get("Mastering") {
        if !raw.is_array() {
            return Err(invalid("profile.skills.Mastering must be an array"));
        }
        result.mastery = Some(tarkov_profile_parser::mastery(raw));
    }
    Ok(result)
}
fn sides(one: Option<i64>, two: Option<i64>, secondary_raids: i64) -> Option<i64> {
    one.and_then(|v| two.or((secondary_raids == 0).then_some(0)).map(|w| v + w))
}
fn runner(items: &[&Object], mode: &str, raids: i64) -> Validation<Option<i64>> {
    if let some @ Some(_) = counter(items, &["ExitStatus", "Runner", mode])? {
        return Ok(some);
    }
    let survived = counter(items, &["ExitStatus", "Survived", mode])?;
    let killed = counter(items, &["ExitStatus", "Killed", mode])?;
    Ok(matches!((survived,killed),(Some(a),Some(b)) if a+b==raids).then_some(0))
}
fn rate(num: Option<i64>, divisor: i64, scale: f64) -> Option<f64> {
    num.filter(|_| divisor > 0)
        .map(|n| scale * n as f64 / divisor as f64)
}
fn ratio(num: Option<i64>, divisor: Option<i64>) -> Option<f64> {
    num.zip(divisor).map(|(n, d)| n as f64 / d.max(1) as f64)
}
fn in_cycle(opt: &Options, last_access: i64, updated: i64) -> bool {
    // Direct profiles carry no cycle ID. Protect manual refreshes on a web
    // service which still has an open-ended Kord Breach configuration.
    let latest = last_access.max(updated);
    let earliest = last_access.min(updated);
    earliest >= opt.season_starts_at
        && (opt.cycle_id != "untar-control-s2" || earliest >= crate::seasonal_probe::UNTAR_START)
        && opt.season_ends_at.is_none_or(|end| latest <= end)
        && (opt.cycle_id != "kord-breach-s1" || latest < crate::seasonal_probe::UNTAR_START)
}

#[test]
fn seasonal_open_ended_kord_rejects_untar() {
    let start = crate::seasonal_probe::UNTAR_START;
    let old = Options::collector("kord-breach-s1".into(), 1, None, Contract::DirectProfile);
    assert!(in_cycle(&old, start - 1, start - 1));
    assert!(!in_cycle(&old, start, start - 1));
    assert!(!in_cycle(&old, start - 1, start));
    let new = Options::collector(
        "untar-control-s2".into(),
        start,
        None,
        Contract::DirectProfile,
    );
    assert!(in_cycle(&new, start, start));
    assert!(!in_cycle(&new, start - 1, start));
    let early_config = Options {
        season_starts_at: 1_791_204_695_000,
        ..new
    };
    assert!(!in_cycle(&early_config, start, start - 1));
    assert!(!in_cycle(&early_config, start - 1, start));
    assert!(in_cycle(&early_config, start, start));
}

pub(crate) fn parse(raw: &Value, opt: &Options) -> Validation<Value> {
    parse_inner(raw, opt, None)
}

/// The public profile endpoint must establish identity before interpreting
/// a valid but out-of-season document as missing.
pub(crate) fn parse_for_account(raw: &Value, opt: &Options, aid: i64) -> Validation<Value> {
    parse_inner(raw, opt, Some(aid))
}

fn parse_inner(raw: &Value, opt: &Options, expected_aid: Option<i64>) -> Validation<Value> {
    if !opt.enabled {
        return Err((
            "feature_disabled",
            "Seasonal upstream is disabled".to_owned(),
        ));
    }
    let contract = opt.confirmed_contract.as_ref().ok_or((
        "contract_unconfirmed",
        "Seasonal upstream contract has not been confirmed by a fixture".to_owned(),
    ))?;
    let root = record(raw, "payload")?;
    let (section, profile, cycle_key) = match contract {
        Contract::GameMode => {
            if field(root, "gameMode") != "seasonal" {
                return Err((
                    "contract_mismatch",
                    "Expected the confirmed seasonal gameMode contract".to_owned(),
                ));
            }
            (Some(root), field(root, "profile"), "cycleId")
        }
        Contract::ProfileSection => {
            let season = field(root, "seasonal").as_object().ok_or((
                "contract_mismatch",
                "Expected the confirmed Seasonal profile section contract".to_owned(),
            ))?;
            (Some(season), field(season, "profile"), "seasonal.cycleId")
        }
        Contract::DirectProfile => (None, raw, "cycleId"),
    };
    let aid = integer(field(root, "aid"), "aid")?;
    if aid == 0 {
        return Err(invalid("aid must be a positive safe integer"));
    }
    if expected_aid.is_some_and(|expected| aid != expected) {
        return Err((
            "account_mismatch",
            "Seasonal profile account mismatch".to_owned(),
        ));
    }
    let cycle = section
        .map(|s| required(field(s, "cycleId"), cycle_key))
        .transpose()?
        .unwrap_or(&opt.cycle_id);
    let profile = record(
        profile,
        if matches!(contract, Contract::ProfileSection) {
            "seasonal.profile"
        } else {
            "profile"
        },
    )?;
    if cycle != opt.cycle_id {
        return Err((
            "cycle_mismatch",
            format!("Expected cycle {}, received {cycle}", opt.cycle_id),
        ));
    }
    let info = record(field(profile, "info"), "profile.info")?;
    let efts = [stats(profile, "pmcStats")?, stats(profile, "scavStats")?];
    let pmc = items(efts[0], "pmcStats")?;
    let scav = items(efts[1], "scavStats")?;
    let pmc_raids = counter(&pmc, &["Sessions", "Pmc"])?;
    let pmc_deaths = counter(&pmc, &["Deaths"])?;
    let pmc_killed = counter(&pmc, &["KilledPmc"])?;
    let pmc_survived = counter(&pmc, &["ExitStatus", "Survived", "Pmc"])?;
    let pmc_kills = counter(&pmc, &["Kills"])?;
    let experience = integer(field(info, "experience"), "profile.info.experience")?;
    let scav_raids = counter(&scav, &["Sessions", "Scav"])?.unwrap_or_default();
    let version = u8::from(pmc_raids.is_some() && pmc_deaths.is_some() && pmc_killed.is_some());
    let pmc_raids = pmc_raids.unwrap_or_default();
    let ach = achievements(profile)?;
    let activity = activities(profile)?;
    let ids = ach.iter().flatten().map(|(id, _)| *id).collect::<Vec<_>>();
    let prestige = PRESTIGE
        .iter()
        .rposition(|id| ids.contains(id))
        .map(|i| (i + 1) as i64)
        .max(
            info.get("prestigeLevel")
                .map(|v| integer(v, "profile.info.prestigeLevel"))
                .transpose()?,
        );
    let longest = counter(&pmc, &["LongestWinStreak", "Pmc"])?;
    let killed_pmc = pmc_killed.unwrap_or(0);
    let survived = pmc_survived.unwrap_or(0);
    let kills = pmc_kills.unwrap_or(0);
    let total_raids = pmc_raids + scav_raids;
    let total_kills = sides(pmc_kills, counter(&scav, &["Kills"])?, scav_raids);
    let deaths = sides(pmc_deaths, counter(&scav, &["Deaths"])?, scav_raids);
    let survived_raids = sides(
        pmc_survived,
        counter(&scav, &["ExitStatus", "Survived", "Scav"])?,
        scav_raids,
    );
    let run = sides(
        runner(&pmc, "Pmc", pmc_raids)?,
        runner(&scav, "Scav", scav_raids)?,
        scav_raids,
    );
    if survived > pmc_raids {
        return Err(invalid(
            "profile PMC survived count cannot exceed PMC raids",
        ));
    }
    if killed_pmc > kills {
        return Err(invalid(
            "profile killed-PMC count cannot exceed all PMC kills",
        ));
    }
    let updated = timestamp(field(profile, "updated"), "profile.updated")?;
    let last_access = activity
        .access
        .max(ach.iter().flatten().map(|(_, at)| *at).max())
        .unwrap_or(updated);
    let profile_details = || {
        let nickname = required(field(info, "nickname"), "profile.info.nickname")?;
        let hours = match opt.lifetime_pvp_hours {
            Some(hours) => hours,
            None => side_hours(efts)?,
        };
        if hours.is_some_and(|n| !n.is_finite() || n < 0.0) {
            return Err(invalid(
                "lifetimePvpHours must be null or a non-negative finite number",
            ));
        }
        Ok((nickname, hours))
    };
    if !in_cycle(opt, last_access, updated) {
        // Only HTTP needs a well-formed document to report absence. The
        // collector must retire stale feed entries even with broken details.
        if expected_aid.is_some() {
            profile_details()?;
        }
        return Err((
            "outside_season",
            "Latest Seasonal activity is outside the configured cycle".to_owned(),
        ));
    }
    let (nickname, hours) = profile_details()?;
    let mut result = json!({
      "ok":true,
      "profile":{
       "mode":"seasonal","cycleId":opt.cycle_id,"aid":aid,"nickname":nickname,"profileUpdatedAt":updated,
       "lastAccessAt":last_access,"lifetimePvpHours":hours,"pvpStatsVersion":version,
       "counters":{"experience":experience,"pmcRaids":pmc_raids,"scavRaids":scav_raids,"pmcSurvived":survived,
         "pmcDeaths":pmc_deaths.unwrap_or_default(),"pmcKills":kills,"killedPmc":killed_pmc,"pmcKilledPmc":pmc_killed},
       "staticSignals":{"prestige":prestige.unwrap_or_default(),"longestWinStreak":longest.unwrap_or_default(),"achievementIds":ids},
       "leaderboardActivityAt":activity.leaderboard,"pvpStatsParserVersion":PARSER_VERSION,
       "seasonalStats":{"totalRaids":total_raids,"survivedRaids":survived_raids,"totalKills":total_kills,
        "deaths":deaths,"runThrough":run,"survivalRate":rate(survived_raids,total_raids,100.0),
        "kdRatio":ratio(total_kills,deaths),"pmcKdRatio":ratio(pmc_killed,pmc_deaths),
        "killsPerRaid":rate(total_kills,total_raids,1.0),"pmcSurvivalRate":rate(pmc_survived,pmc_raids,100.0),
        "level":tarkov_profile_parser::level(&json!(experience),&LEVELS),"prestige":prestige,
        "longestWinStreak":longest,"achievementsCount":ach.as_ref().map(Vec::len)},
       "seasonalAchievements":ach.map(|items|items.into_iter().map(|(id,at)|json!({"id":id,"unlockedAt":at})).collect::<Vec<_>>()),
       "commonSkills":activity.common,"weaponMastery":activity.mastery,
       "pvpEnrichment":{"lifetimeHours":hours,"achievementIds":[],"achievementCount":null,"profileUpdatedAt":null}
      }
    });
    if let Some(ids) = perk_ids(field(profile, "selectedSeasonalPerkIds")) {
        result["profile"]["selectedSeasonalPerkIds"] = json!(ids);
    }
    if let Some(side) = field(info, "side")
        .as_str()
        .map(config::trim)
        .filter(|s| !s.is_empty())
    {
        result["profile"]["side"] = json!(side);
    }
    Ok(result)
}
pub(crate) fn valid_perk_id(id: &str) -> bool {
    id.len() == 24
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
pub(crate) fn perk_ids(value: &Value) -> Option<Vec<&str>> {
    let list = value.as_array()?;
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<_> = list
        .iter()
        .filter_map(Value::as_str)
        .filter(|id| valid_perk_id(id) && seen.insert(*id))
        .collect();
    (list.is_empty() || !ids.is_empty()).then_some(ids)
}
#[derive(Deserialize)]
struct Input {
    profile: Value,
    options: Options,
}
pub(crate) fn run() -> i32 {
    let result = (|| -> Result<Value, Box<dyn std::error::Error>> {
        let mut data = Vec::new();
        std::io::stdin()
            .lock()
            .take(MAX_BYTES + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 > MAX_BYTES {
            return Err("Seasonal profile exceeds input limit".into());
        }
        let Input { profile, options } = serde_json::from_slice(&data)?;
        Ok(parse(&profile, &options)
            .unwrap_or_else(|(code, message)| json!({"ok":false,"code":code,"message":message})))
    })();
    match result {
        Ok(value) => {
            crate::log_json(&value);
            0
        }
        Err(e) => {
            eprintln!("Seasonal profile envelope failed: {e}");
            2
        }
    }
}
